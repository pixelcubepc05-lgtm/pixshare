//! The app's state and the owner's side: who is asking, who is watching, and the owner's answers.
//!
//! The window calls the methods here (same names as the Python version's `api.*`). The HTTP side (`server.rs`)
//! asks the owner through `ask` and registers viewers. One lock guards all state; it is never held across an
//! `.await`.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};
use webrtc::peer_connection::PeerConnection;

use crate::discovery;
use crate::settings;
use crate::video::{Quality, Video};

pub const APP_PORT: u16 = 47800;
/// A request nobody answers is declined.
pub const ASK_SECONDS: Duration = Duration::from_secs(30);
/// After a Deny or no answer, that address waits this long before asking again.
pub const COOLDOWN: Duration = Duration::from_secs(30);
/// Requests on screen at once: a flood of them can't bury the owner.
pub const MAX_WAITING: usize = 5;

#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    pub host: IpAddr,
    pub name: Option<String>,
    /// Announce this PC and look for others. Off in development and tests (they stay on loopback).
    pub discover: bool,
    pub test_pattern: bool,
    pub ask_timeout: Duration,
    pub cooldown: Duration,
    /// Tests only: answer every request with Allow. Only builds with the `test-hooks` feature can set it.
    pub auto_allow: bool,
    /// Where review pictures go. None: Pictures\PixShare Reviews. Tests use a folder of their own.
    pub reviews_dir: Option<PathBuf>,
}

impl Config {
    pub fn new(port: u16, host: IpAddr) -> Self {
        Self {
            port,
            host,
            name: None,
            discover: !host.is_loopback(),
            test_pattern: false,
            ask_timeout: ASK_SECONDS,
            cooldown: COOLDOWN,
            auto_allow: false,
            reviews_dir: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    View,
    Control,
}

struct Request {
    name: String,
    ip: IpAddr,
    at: Instant,
    kind: Kind,
    answer: Option<oneshot::Sender<bool>>,
}

pub struct Viewer {
    pub name: String,
    pub ip: IpAddr,
    pub since: Instant,
    pub pc: Arc<dyn PeerConnection>,
    pub quality: watch::Sender<Quality>,
    pub marks: Marks,
    /// their "Request control" box is up
    pub asking_control: bool,
}

/// What a viewer has drawn on this screen.
#[derive(Default)]
pub struct Marks {
    pub layer: Option<Arc<crate::marks::Layer>>,
    /// numbered notes: `{"n": 1, "text": "..."}`
    pub comments: Vec<Value>,
    /// the owner turned this viewer's marks off
    pub hidden: bool,
}

/// A finished picture: this screen at full resolution with a viewer's marks, saved as a PNG.
struct Review {
    fid: String,
    name: String,
    ip: IpAddr,
    at: Instant,
    comments: Vec<Value>,
    path: PathBuf,
    /// the owner saved it (Save picture), rather than the viewer sending it
    mine: bool,
}

struct Peer {
    name: String,
    ip: IpAddr,
    port: u16,
    seen: Instant,
}

#[derive(Default)]
struct State {
    name: String,
    peers: HashMap<String, Peer>,
    requests: HashMap<String, Request>,
    viewers: HashMap<String, Viewer>,
    cooldown: HashMap<IpAddr, Instant>,
    error: Option<String>,
    reviews: Vec<Review>,
    /// vid of the one viewer allowed to use this PC's mouse and keyboard
    controller: Option<String>,
}

pub(crate) struct Inner {
    pub config: Config,
    /// Tells our own beacons apart from other PCs' (two copies can share an address).
    pub id: String,
    pub video: Video,
    pub sound: crate::sound::Sound,
    state: Mutex<State>,
    on_request: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// the marks layer window has been made (so hiding the last marks must reach it)
    overlay_used: AtomicBool,
    port: Mutex<u16>,
    runtime: Mutex<Option<tokio::runtime::Handle>>,
    injector: Mutex<crate::control::Injector>,
    /// "Ctrl+Alt+Shift+H" once that shortcut is ours
    hotkey: Mutex<&'static str>,
    /// tests: input that would have been sent (never real input on the test PC)
    test_inputs: Mutex<Vec<crate::control::Input>>,
}

/// Cheap to clone; every clone is the same app.
#[derive(Clone)]
pub struct Backend(pub(crate) Arc<Inner>);

/// Why a view request was refused, as the viewer page expects it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Too soon after a No, already asking, or too many requests waiting.
    Wait,
    Denied,
    Timeout,
}

impl Refusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Refusal::Wait => "wait",
            Refusal::Denied => "denied",
            Refusal::Timeout => "timeout",
        }
    }
}

/// May this address put a request in front of the owner now? One per address at a time, a pause after No, and a
/// cap: so nobody can flood the owner with boxes until one gets Allowed by accident.
fn may_ask(now: Instant, ip: IpAddr, cooldown: &HashMap<IpAddr, Instant>, waiting: &[IpAddr]) -> bool {
    cooldown.get(&ip).is_none_or(|until| *until <= now) && waiting.len() < MAX_WAITING && !waiting.contains(&ip)
}

/// Takes a request off the owner's screen when the asker gives up (closes the page) or the answer arrives.
struct Pending {
    backend: Backend,
    rid: String,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.backend.lock().requests.remove(&self.rid);
    }
}

/// While a viewer's "Request control" box is up.
struct Asking<'a> {
    backend: &'a Backend,
    vid: &'a str,
}

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        if let Some(v) = self.backend.lock().viewers.get_mut(self.vid) {
            v.asking_control = false;
        }
    }
}

pub fn random_hex(bytes: usize) -> String {
    (0..bytes).map(|_| format!("{:02x}", rand::random::<u8>())).collect()
}

impl Backend {
    pub fn new(config: Config) -> anyhow::Result<Self> {
        let name = config
            .name
            .as_deref()
            .map(settings::clean_name)
            .filter(|n| !n.is_empty());
        let video = Video::start(config.test_pattern)?;
        let test_tone = config.test_pattern; // tests: a steady tone instead of the speakers
        let port = config.port;
        Ok(Self(Arc::new(Inner {
            config,
            id: random_hex(4),
            video,
            sound: crate::sound::Sound::new(test_tone),
            state: Mutex::new(State {
                name: name.unwrap_or_else(settings::load_name),
                ..Default::default()
            }),
            on_request: Mutex::default(),
            overlay_used: AtomicBool::new(false),
            port: Mutex::new(port),
            runtime: Mutex::default(),
            injector: Mutex::default(),
            hotkey: Mutex::new(""),
            test_inputs: Mutex::default(),
        })))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn video(&self) -> &Video {
        &self.0.video
    }

    pub fn sound(&self) -> &crate::sound::Sound {
        &self.0.sound
    }

    pub fn config(&self) -> &Config {
        &self.0.config
    }

    pub fn id(&self) -> &str {
        &self.0.id
    }

    pub fn name(&self) -> String {
        self.lock().name.clone()
    }

    /// The port actually listened on (differs from the config when it asked for port 0, as tests do).
    pub fn port(&self) -> u16 {
        *self.0.port.lock().unwrap()
    }

    pub(crate) fn set_port(&self, port: u16) {
        *self.0.port.lock().unwrap() = port;
    }

    pub(crate) fn set_runtime(&self, handle: tokio::runtime::Handle) {
        *self.0.runtime.lock().unwrap() = Some(handle);
    }

    pub(crate) fn set_error(&self, error: String) {
        self.lock().error = Some(error);
    }

    /// The window sets this to pop itself to the front when someone asks.
    pub fn on_request(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.0.on_request.lock().unwrap() = Some(Arc::new(f));
    }

    /// Brings the owner's window to the front.
    pub fn notify_owner(&self) {
        self.notify();
    }

    fn notify(&self) {
        let f = self.0.on_request.lock().unwrap().clone();
        if let Some(f) = f {
            f();
        }
    }

    pub(crate) fn saw_peer(&self, peer: discovery::Seen, ip: IpAddr) {
        self.lock().peers.insert(
            peer.id,
            Peer {
                name: peer.name,
                ip,
                port: peer.port,
                seen: Instant::now(),
            },
        );
    }

    /// Shows the owner an Allow / Deny box and waits for the answer.
    pub async fn ask(&self, name: &str, ip: IpAddr, kind: Kind) -> Result<(), Refusal> {
        #[cfg(feature = "test-hooks")]
        if self.0.config.auto_allow {
            return Ok(());
        }
        let rid = random_hex(4);
        let (tx, rx) = oneshot::channel();
        {
            let mut s = self.lock();
            let waiting: Vec<IpAddr> = s.requests.values().map(|r| r.ip).collect();
            if !may_ask(Instant::now(), ip, &s.cooldown, &waiting) {
                return Err(Refusal::Wait);
            }
            let req = Request {
                name: name.into(),
                ip,
                at: Instant::now(),
                kind,
                answer: Some(tx),
            };
            s.requests.insert(rid.clone(), req);
        }
        // dropped when this future is: an asker who gives up takes the box off the owner's screen (no cooldown)
        let pending = Pending {
            backend: self.clone(),
            rid,
        };
        self.notify();
        let result = match tokio::time::timeout(self.0.config.ask_timeout, rx).await {
            Ok(Ok(true)) => Ok(()),
            Ok(_) => Err(Refusal::Denied),
            Err(_) => Err(Refusal::Timeout),
        };
        drop(pending);
        if result.is_err() {
            self.lock().cooldown.insert(ip, Instant::now() + self.0.config.cooldown);
        }
        result
    }

    pub(crate) fn add_viewer(&self, vid: String, viewer: Viewer) {
        self.lock().viewers.insert(vid, viewer);
    }

    pub fn is_viewing(&self, vid: &str) -> bool {
        self.lock().viewers.contains_key(vid)
    }

    /// Changes a viewer's quality. False if they aren't watching.
    pub(crate) fn set_quality(&self, vid: &str, q: Quality) -> bool {
        match self.lock().viewers.get(vid) {
            Some(v) => {
                v.quality.send_replace(q);
                true
            }
            None => false,
        }
    }

    /// Ends one viewer's session (they left, said bye, or the owner pressed Stop).
    pub async fn drop_viewer(&self, vid: &str) {
        self.end_control(Some(vid)); // before they're gone, so the strip and held keys go too
        let v = self.lock().viewers.remove(vid);
        if let Some(v) = v {
            tracing::info!("{} stopped viewing", v.name);
            if v.marks.layer.is_some() {
                self.show_marks(); // their marks leave with them
            }
            let _ = v.pc.close().await;
        }
    }

    /// A viewer's new marks. `None` if they aren't watching, else whether the owner has hidden their marks
    /// and whether the marks show inside the video (old Windows can't keep the layer out of capture).
    pub fn set_marks(
        &self,
        vid: &str,
        layer: Option<crate::marks::Layer>,
        comments: Vec<Value>,
    ) -> Option<(bool, bool)> {
        let hidden = {
            let mut s = self.lock();
            let v = s.viewers.get_mut(vid)?;
            v.marks.layer = layer.map(Arc::new);
            v.marks.comments = comments;
            v.marks.hidden
        };
        Some((hidden, self.show_marks()))
    }

    /// The see-through layer on this screen shows every visible viewer's marks. Returns whether it is in the video.
    fn show_marks(&self) -> bool {
        if self.0.config.test_pattern {
            return false; // tests: never draw on the real screen
        }
        let layers: Vec<_> = self
            .lock()
            .viewers
            .values()
            .filter(|v| !v.marks.hidden)
            .filter_map(|v| v.marks.layer.clone())
            .collect();
        if layers.is_empty() && !self.0.overlay_used.load(Ordering::Relaxed) {
            return false; // nothing to show and nothing shown yet: no layer window needed
        }
        self.0.overlay_used.store(true, Ordering::Relaxed);
        let refs: Vec<&crate::marks::Layer> = layers.iter().map(|l| l.as_ref()).collect();
        #[cfg(windows)]
        return !crate::win::overlay::show(crate::marks::stack(&refs));
        #[cfg(not(windows))]
        {
            let _ = refs;
            false
        }
    }

    /// This screen at full resolution with viewer `vid`'s marks, saved as a PNG (and their notes as a .txt).
    /// Returns the picture's id. `mine`: the owner saved it.
    pub fn make_review(&self, vid: &str, mine: bool) -> anyhow::Result<String> {
        let (name, ip, layer, comments) = {
            let s = self.lock();
            let v = s.viewers.get(vid).ok_or_else(|| anyhow::anyhow!("not viewing"))?;
            (v.name.clone(), v.ip, v.marks.layer.clone(), v.marks.comments.clone())
        };
        let screen = self
            .0
            .video
            .snapshot()
            .ok_or_else(|| anyhow::anyhow!("no picture yet"))?;
        let png = crate::marks::review_png(&screen, layer.as_deref())?;
        let dir = self.reviews_dir()?;
        std::fs::create_dir_all(&dir)?;
        let fid = random_hex(4);
        // never the viewer's name in the file name: they typed it
        let stamp = chrono::Local::now().format("%Y-%m-%d %H-%M-%S");
        let path = dir.join(format!("Review {stamp} {fid}.png"));
        std::fs::write(&path, png)?;
        if !comments.is_empty() {
            let notes: String = comments
                .iter()
                .map(|c| format!("{}. {}\n", c["n"], c["text"].as_str().unwrap_or("")))
                .collect();
            std::fs::write(path.with_extension("txt"), format!("From: {name} ({ip})\n\n{notes}"))?;
        }
        self.lock().reviews.push(Review {
            fid: fid.clone(),
            name,
            ip,
            at: Instant::now(),
            comments,
            path,
            mine,
        });
        Ok(fid)
    }

    fn reviews_dir(&self) -> anyhow::Result<PathBuf> {
        if let Some(d) = &self.0.config.reviews_dir {
            return Ok(d.clone());
        }
        let pictures = dirs::picture_dir()
            .or_else(dirs::home_dir)
            .ok_or_else(|| anyhow::anyhow!("no Pictures folder"))?;
        Ok(pictures.join("PixShare Reviews"))
    }

    /// A saved picture's file, if it is still there.
    pub fn review_path(&self, fid: &str) -> Option<PathBuf> {
        let s = self.lock();
        s.reviews
            .iter()
            .find(|r| r.fid == fid)
            .map(|r| r.path.clone())
            .filter(|p| p.exists())
    }

    /// The folder saved pictures go to.
    pub fn review_folder(&self) -> Option<PathBuf> {
        self.reviews_dir().ok()
    }

    /// The owner turns one viewer's marks off (or on again).
    pub fn hide_marks(&self, vid: &str, hidden: bool) {
        if let Some(v) = self.lock().viewers.get_mut(vid) {
            v.marks.hidden = hidden;
        }
        self.show_marks();
    }

    // ---------- called from the window (any thread) ----------

    /// The owner's answer to a request.
    pub fn answer(&self, rid: &str, allow: bool) {
        if allow && self.lock().controller.is_some() {
            return; // the controller can click this window too: no new Allows until control ends
        }
        let tx = self.lock().requests.get_mut(rid).and_then(|r| r.answer.take());
        if let Some(tx) = tx {
            let _ = tx.send(allow);
        }
    }

    pub fn stop_viewer(&self, vid: &str) {
        let (b, vid) = (self.clone(), vid.to_owned());
        if let Some(rt) = self.0.runtime.lock().unwrap().clone() {
            rt.spawn(async move { b.drop_viewer(&vid).await });
        }
    }

    pub fn rename(&self, name: &str) -> String {
        let name = settings::clean_name(name);
        let mut s = self.lock();
        if !name.is_empty() {
            s.name = name;
            if let Err(e) = settings::save_name(&s.name) {
                tracing::warn!("couldn't save the name: {e}");
            }
        }
        s.name.clone()
    }

    /// Hide my screen: viewers get a blur (and, once sound is built, silence), never the real picture.
    pub fn set_hidden(&self, hidden: bool) -> bool {
        self.0.video.set_hidden(hidden); // also blocks input at once (see control_input)
        self.0.sound.set_hidden(hidden); // a hidden screen is silent too
        if hidden {
            self.stop_control();
        }
        hidden
    }

    /// The Ctrl+Alt+Shift+H shortcut hides and shows the screen (and so takes control back).
    pub fn listen_hotkey(&self) {
        #[cfg(windows)]
        {
            let me = self.clone();
            if crate::win::listen_hotkey(move || {
                let hidden = me.set_hidden(!me.video().hidden());
                crate::win::beep(hidden);
                me.notify();
            }) {
                *self.0.hotkey.lock().unwrap() = "Ctrl+Alt+Shift+H";
            }
        }
    }

    // ---------- remote control ----------

    /// A viewer asks to use this PC's mouse and keyboard; the owner gets an Allow box.
    /// Err: "unsupported", "busy", "hidden", "asking", "wait", "denied" or "timeout".
    pub async fn ask_control(&self, vid: &str) -> Result<(), &'static str> {
        if !cfg!(windows) {
            return Err("unsupported");
        }
        let (name, ip) = {
            let mut s = self.lock();
            let busy = s.controller.is_some();
            if busy && s.controller.as_deref() == Some(vid) {
                return Ok(());
            }
            let hidden = self.0.video.hidden();
            let v = s.viewers.get_mut(vid).ok_or("not viewing")?;
            if busy || hidden || v.asking_control {
                return Err(if busy {
                    "busy"
                } else if hidden {
                    "hidden"
                } else {
                    "asking"
                });
            }
            v.asking_control = true;
            (v.name.clone(), v.ip)
        };
        // also when the page gives up waiting (this future is dropped), or they could never ask again
        let asking = Asking { backend: self, vid };
        let answer = self.ask(&name, ip, Kind::Control).await;
        drop(asking);
        let mut s = self.lock();
        answer.map_err(|r| r.as_str())?;
        // they may have left, someone else got control, or the owner hid the screen while the box was up
        if !s.viewers.contains_key(vid) || s.controller.is_some() || self.0.video.hidden() {
            return Err("busy");
        }
        s.controller = Some(vid.to_owned());
        drop(s);
        tracing::info!("{name} is controlling this PC");
        self.show_banner();
        self.notify();
        Ok(())
    }

    /// A message from a viewer's control channel: input only while the owner has given THEM control.
    pub fn control_input(&self, vid: &str, msg: &str) {
        // held from the check until the input is sent: end_control waits for it, so no key is pressed after its release
        let mut injector = self.0.injector.lock().unwrap();
        if self.lock().controller.as_deref() != Some(vid) || self.0.video.hidden() {
            return;
        }
        let inputs = injector.handle(msg);
        self.send_input(&inputs);
    }

    /// "Control" for this viewer's page: on, asking or off.
    pub fn control_state(&self, vid: &str) -> &'static str {
        let s = self.lock();
        match s.viewers.get(vid) {
            _ if s.controller.as_deref() == Some(vid) => "on",
            Some(v) if v.asking_control => "asking",
            _ => "off",
        }
    }

    /// Takes control back (if `vid` is given, only from that viewer). Lets go of any key or button they held.
    pub fn end_control(&self, vid: Option<&str>) {
        {
            let mut s = self.lock();
            if s.controller.is_none() || vid.is_some_and(|v| s.controller.as_deref() != Some(v)) {
                return;
            }
            s.controller = None;
        }
        {
            let mut injector = self.0.injector.lock().unwrap();
            let ups = injector.release_all();
            self.send_input(&ups);
        }
        self.show_banner();
        self.notify();
    }

    /// The window's "Stop control" button.
    pub fn stop_control(&self) {
        self.end_control(None);
    }

    fn send_input(&self, inputs: &[crate::control::Input]) {
        if self.0.config.test_pattern {
            // tests: never real input on the PC running them
            self.0.test_inputs.lock().unwrap().extend_from_slice(inputs);
        } else {
            #[cfg(windows)]
            crate::win::send_input(inputs);
        }
    }

    /// Tests only: the input control would have sent so far.
    pub fn test_inputs(&self) -> Vec<crate::control::Input> {
        self.0.test_inputs.lock().unwrap().clone()
    }

    fn show_banner(&self) {
        if self.0.config.test_pattern {
            return; // tests: never draw on the real screen
        }
        let text = {
            let s = self.lock();
            s.controller.as_ref().and_then(|c| s.viewers.get(c)).map(|v| {
                let hotkey = *self.0.hotkey.lock().unwrap();
                let back = if hotkey.is_empty() {
                    String::new()
                } else {
                    format!("  \u{b7}  {hotkey} takes it back")
                };
                format!("{} is controlling your PC{back}", v.name)
            })
        };
        #[cfg(windows)]
        crate::win::banner::show(text.as_deref());
        #[cfg(not(windows))]
        let _ = text;
    }

    /// Everything the window shows, in the same shape as the Python version's `state()`.
    pub fn state(&self) -> Value {
        let now = Instant::now();
        let s = self.lock();
        let ask = self.0.config.ask_timeout;
        let mut peers: Vec<_> = s
            .peers
            .iter()
            .filter(|(_, p)| now.duration_since(p.seen) < discovery::PEER_TIMEOUT)
            .map(|(id, p)| json!({ "id": id, "name": p.name, "ip": p.ip.to_string(), "port": p.port }))
            .collect();
        peers.sort_by_key(|p| p["name"].as_str().unwrap_or("").to_lowercase());
        let pc_name = |ip: IpAddr| {
            // the name is typed by whoever asks; the PC name comes from that address's own beacon
            s.peers
                .values()
                .find(|p| p.ip == ip && now.duration_since(p.seen) < discovery::PEER_TIMEOUT)
                .map(|p| p.name.clone())
        };
        let mut requests: Vec<_> = s.requests.iter().collect();
        requests.sort_by_key(|(_, r)| r.at);
        let mut viewers: Vec<_> = s.viewers.iter().collect();
        viewers.sort_by_key(|(_, v)| v.since);
        json!({
            "me": { "name": s.name, "ip": discovery::lan_ip().to_string(), "port": self.port() },
            "hidden": self.0.video.hidden(),
            "hotkey": *self.0.hotkey.lock().unwrap(),
            "controller": s.controller.as_ref().and_then(|c| s.viewers.get(c)).map(|v| v.name.clone()),
            "error": s.error.clone().or_else(|| self.0.video.error()),
            "peers": peers,
            "firewall": null,
            "requests": requests.iter().map(|(rid, r)| json!({
                "rid": rid, "name": r.name, "ip": r.ip.to_string(),
                "kind": match r.kind { Kind::View => "view", Kind::Control => "control" },
                "pc": pc_name(r.ip),
                "left": ask.saturating_sub(now.duration_since(r.at)).as_secs_f64().round() as u64,
            })).collect::<Vec<_>>(),
            "viewers": viewers.iter().map(|(vid, v)| json!({
                "vid": vid, "name": v.name, "ip": v.ip.to_string(),
                "secs": now.duration_since(v.since).as_secs(),
                "marks": v.marks.layer.is_some(), "hidden": v.marks.hidden, "comments": v.marks.comments,
            })).collect::<Vec<_>>(),
            "reviews": s.reviews.iter().rev().map(|r| json!({
                "fid": r.fid, "name": r.name, "ip": r.ip.to_string(), "comments": r.comments,
                "secs": now.duration_since(r.at).as_secs(), "mine": r.mine,
                "file": r.path.file_name().map(|f| f.to_string_lossy().into_owned()),
            })).collect::<Vec<_>>(),
        })
    }

    /// Starts discovery (when configured) on background threads.
    pub(crate) fn start_discovery(&self) {
        if !self.0.config.discover {
            return;
        }
        let me = self.clone();
        discovery::announce(self.0.id.clone(), self.port(), move || me.name());
        let me = self.clone();
        if let Err(e) = discovery::listen(self.0.id.clone(), move |peer, ip| me.saw_peer(peer, ip)) {
            self.set_error(format!("Can't look for other PCs (UDP {}): {e}", discovery::PORT));
        }
    }

    pub fn url(&self) -> String {
        let host = self.0.config.host;
        let ip = if host.is_loopback() || !host.is_unspecified() {
            host
        } else {
            discovery::lan_ip()
        };
        format!("http://{}/view", SocketAddr::new(ip, self.port()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([192, 168, 1, last])
    }

    #[test]
    fn gate_rules() {
        let now = Instant::now();
        let mut cooldown = HashMap::new();
        assert!(may_ask(now, ip(1), &cooldown, &[]));
        assert!(
            !may_ask(now, ip(1), &cooldown, &[ip(1)]),
            "one request per address at a time"
        );
        assert!(may_ask(now, ip(2), &cooldown, &[ip(1)]));
        let five: Vec<_> = (10..15).map(ip).collect();
        assert!(!may_ask(now, ip(1), &cooldown, &five), "at most 5 waiting");
        cooldown.insert(ip(1), now + Duration::from_secs(30));
        assert!(!may_ask(now, ip(1), &cooldown, &[]), "pause after a No");
        assert!(
            may_ask(now + Duration::from_secs(31), ip(1), &cooldown, &[]),
            "then they may ask again"
        );
    }
}
