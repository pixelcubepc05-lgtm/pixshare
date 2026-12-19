//! The app's state and the owner's side: who is asking, who is watching, and the owner's answers.
//!
//! The window calls the methods here (same names as the Python version's `api.*`). The HTTP side (`server.rs`)
//! asks the owner through `ask` and registers viewers. One lock guards all state; it is never held across an
//! `.await`.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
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
}

pub(crate) struct Inner {
    pub config: Config,
    /// Tells our own beacons apart from other PCs' (two copies can share an address).
    pub id: String,
    pub video: Video,
    pub sound: crate::sound::Sound,
    state: Mutex<State>,
    on_request: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    port: Mutex<u16>,
    runtime: Mutex<Option<tokio::runtime::Handle>>,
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
            port: Mutex::new(port),
            runtime: Mutex::default(),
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
        let v = self.lock().viewers.remove(vid);
        if let Some(v) = v {
            tracing::info!("{} stopped viewing", v.name);
            let _ = v.pc.close().await;
        }
    }

    // ---------- called from the window (any thread) ----------

    /// The owner's answer to a request.
    pub fn answer(&self, rid: &str, allow: bool) {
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
        self.0.video.set_hidden(hidden);
        self.0.sound.set_hidden(hidden); // a hidden screen is silent too
        hidden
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
            "hotkey": "",
            "controller": null,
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
                "marks": false, "hidden": false, "comments": [],
            })).collect::<Vec<_>>(),
            "reviews": [],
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
