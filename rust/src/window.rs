//! The owner's window: the same page as the Python version (`pixshare_ui.html`, unchanged), in the system's
//! web view (Edge WebView2 on Windows, WebKit on Mac). The page calls `window.pywebview.api.<name>(...)`;
//! a small script gives it that object and sends each call here, where [`call`] answers it.
//!
//! Security: only this page gets the bridge. It loads from the app itself (never the network), may not
//! navigate anywhere else or open windows, and calls from any other address are ignored.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Window, WindowBuilder, WindowId};
use wry::http::{Request, Response, header};
use wry::{WebContext, WebView, WebViewBuilder};

use crate::backend::Backend;
use crate::updater::Updater;

/// What the window's buttons reach.
#[derive(Clone)]
pub struct App {
    pub backend: Backend,
    pub updater: Updater,
    /// the firewall bar: `{rules, public}` on the installed Windows app, else null
    firewall: Arc<Mutex<Value>>,
}

impl App {
    pub fn new(backend: Backend, updater: Updater) -> Self {
        let app = Self {
            backend,
            updater,
            firewall: Arc::default(),
        };
        // only the installed app (a release) checks: a test copy's rules would never match its path
        if cfg!(windows) && crate::updater::VERSION != "dev" {
            let a = app.clone();
            std::thread::spawn(move || a.check_firewall());
        }
        app
    }

    fn check_firewall(&self) {
        if let Ok(exe) = std::env::current_exe() {
            *self.firewall.lock().unwrap() = crate::firewall::state(&exe);
        }
    }
}

const PAGE: &str = include_str!("../../pixshare_ui.html");
const ORIGINS: [&str; 2] = ["http://pixshare.localhost", "pixshare://localhost"]; // Windows, Mac

/// Gives the page the `window.pywebview.api` it was written for: every method returns a promise.
const BRIDGE: &str = r#"(() => {
  let next = 0;
  const waiting = new Map();
  window.__pixshareReply = (id, ok, value) => {
    const w = waiting.get(id);
    if (!w) return;
    waiting.delete(id);
    ok ? w[0](value) : w[1](new Error(value));
  };
  const api = new Proxy({}, { get: (_, name) => (...args) => new Promise((resolve, reject) => {
    const id = ++next;
    waiting.set(id, [resolve, reject]);
    window.ipc.postMessage(JSON.stringify({ id, name, args }));
  }) });
  window.pywebview = { api };
  window.addEventListener("DOMContentLoaded", () => window.dispatchEvent(new Event("pywebviewready")));
})();"#;

enum Do {
    Run(String),
    Front,
    View { title: String, url: String },
}

/// Opens the window and runs until it is closed. `self_test`: invisible, and the process ends with 0 as soon as
/// the page has started and called the app (the updater's proof that a new copy works).
pub fn run(app: App, self_test: bool) -> Result<()> {
    let event_loop = EventLoopBuilder::<Do>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let window = WindowBuilder::new()
        .with_visible(!self_test)
        .with_title("PixShare")
        .with_inner_size(LogicalSize::new(1060.0, 700.0))
        .with_min_inner_size(LogicalSize::new(780.0, 520.0))
        .with_window_icon(icon())
        .build(&event_loop)?;
    // never in the picture viewers see (a viewer's own name and requests stay private)
    window.set_content_protection(true);

    let data = if self_test {
        Some(std::env::temp_dir().join(format!("pixshare-self-test-{}", std::process::id())))
    } else {
        crate::settings::file().and_then(|f| f.parent().map(|d| d.join("webview2")))
    };
    let mut context = WebContext::new(data);
    let (a, p) = (app.clone(), proxy.clone());
    let builder = WebViewBuilder::new_with_web_context(&mut context)
        .with_custom_protocol("pixshare".into(), |_, _| {
            Response::builder()
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .body(Cow::Borrowed(PAGE.as_bytes()))
                .unwrap()
        })
        .with_url("pixshare://localhost/")
        .with_initialization_script_for_main_only(BRIDGE, true)
        .with_navigation_handler(|url| ORIGINS.iter().any(|o| url.starts_with(o)))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler(move |request: Request<String>| {
            let from = request.uri().to_string();
            if !ORIGINS.iter().any(|o| from.starts_with(o)) {
                return;
            }
            if self_test {
                std::process::exit(0); // the page is up and talking to the app
            }
            let (a, p) = (a.clone(), p.clone());
            // off the window's thread: a call may wait (saving a name, the clipboard, the firewall prompt)
            std::thread::spawn(move || {
                let _ = p.send_event(Do::Run(reply(&a, &p, request.body())));
            });
        });
    // TEST BUILDS ONLY: automatic tests drive the page through DevTools on this port (127.0.0.1)
    #[cfg(all(windows, feature = "test-hooks"))]
    let builder = match std::env::var("PIXSHARE_TEST_DEVTOOLS_PORT") {
        Ok(port) => wry::WebViewBuilderExtWindows::with_additional_browser_args(
            builder,
            format!("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --remote-debugging-port={port}"),
        ),
        Err(_) => builder,
    };
    let main_view = builder
        .build(&window)
        .context("couldn't open the window (is Microsoft Edge WebView2 installed?)")?;

    let p = proxy.clone();
    app.backend.on_request(move || {
        let _ = p.send_event(Do::Front);
    });

    let mut viewers: HashMap<WindowId, (Window, WebView)> = HashMap::new();
    event_loop.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(Do::Run(js)) => {
                let _ = main_view.evaluate_script(&js);
            }
            Event::UserEvent(Do::Front) => {
                window.set_minimized(false);
                window.set_visible(true);
                window.set_focus();
            }
            Event::UserEvent(Do::View { title, url }) => match open_viewer(target, &mut context, &title, &url) {
                Ok((w, v)) => {
                    viewers.insert(w.id(), (w, v));
                }
                Err(e) => tracing::warn!("couldn't open the viewer: {e:#}"),
            },
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if window_id == window.id() {
                    // end now, even if a capture thread is busy: frees the port for an update
                    std::process::exit(0);
                }
                viewers.remove(&window_id);
            }
            _ => {}
        }
    })
}

fn open_viewer(
    target: &tao::event_loop::EventLoopWindowTarget<Do>,
    context: &mut WebContext,
    title: &str,
    url: &str,
) -> Result<(Window, WebView)> {
    let window = WindowBuilder::new()
        .with_title(title)
        .with_inner_size(LogicalSize::new(1280.0, 760.0))
        .with_min_inner_size(LogicalSize::new(640.0, 400.0))
        .with_window_icon(icon())
        .build(target)?;
    let view = WebViewBuilder::new_with_web_context(context)
        .with_url(url)
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .build(&window)?;
    Ok((window, view))
}

#[cfg(windows)]
fn icon() -> Option<tao::window::Icon> {
    use tao::platform::windows::IconExtWindows;
    tao::window::Icon::from_resource(1, None).ok() // put in the exe by build.rs
}

#[cfg(not(windows))]
fn icon() -> Option<tao::window::Icon> {
    None // a Mac app's icon comes from its bundle
}

/// One call from the page, answered as the script that settles its promise.
fn reply(a: &App, p: &EventLoopProxy<Do>, message: &str) -> String {
    let (id, result) = match serde_json::from_str::<Value>(message) {
        Ok(m) => {
            let args = m["args"].as_array().cloned().unwrap_or_default();
            (
                m["id"].as_u64().unwrap_or(0),
                call(a, p, m["name"].as_str().unwrap_or(""), &args),
            )
        }
        Err(_) => (0, Err("bad call".to_owned())),
    };
    let (ok, value) = match result {
        Ok(v) => (true, v),
        Err(e) => (false, Value::String(e)),
    };
    format!("window.__pixshareReply({id}, {ok}, {value})")
}

/// The window's api, by the same names as the Python version's `Api` class.
fn call(a: &App, p: &EventLoopProxy<Do>, name: &str, args: &[Value]) -> Result<Value, String> {
    let b = &a.backend;
    let text = |i: usize| args.get(i).and_then(Value::as_str).unwrap_or("").to_owned();
    let flag = |i: usize| args.get(i).and_then(Value::as_bool).unwrap_or(false);
    Ok(match name {
        "state" => {
            let mut s = b.state();
            if let (Some(s), Value::Object(u)) = (s.as_object_mut(), a.updater.state()) {
                s.extend(u);
            }
            s["firewall"] = a.firewall.lock().unwrap().clone();
            s
        }
        "answer" => {
            b.answer(&text(0), flag(1));
            Value::Null
        }
        "stop_viewer" => {
            b.stop_viewer(&text(0));
            Value::Null
        }
        "rename" => json!(b.rename(&text(0))),
        "set_hidden" => json!(b.set_hidden(flag(0))),
        "copy_my_link" => {
            let me = &b.state()["me"];
            let url = format!("http://{}:{}/view", me["ip"].as_str().unwrap_or(""), me["port"]);
            copy(&url);
            json!(url)
        }
        "copy_phone_link" => match peer(b, &text(0)) {
            Some((_, url)) => {
                copy(&url);
                json!(url)
            }
            None => Value::Null,
        },
        "view" => match peer(b, &text(0)) {
            Some((pc, url)) => {
                let url = format!("{url}?name={}", encode(&b.name()));
                p.send_event(Do::View {
                    title: format!("{pc} · PixShare"),
                    url,
                })
                .map_err(|_| "closing")?;
                json!(true)
            }
            None => json!(false),
        },
        "install_update" => {
            // the new copy is checked and in place: end this one so it can take the port
            a.updater.install(|| std::process::exit(0));
            Value::Null
        }
        "fix_firewall" => json!(fix_firewall(a)),
        "hide_marks" => {
            b.hide_marks(&text(0), flag(1));
            Value::Null
        }
        // the owner's own copy: this screen with that viewer's marks
        "save_picture" => b.make_review(&text(0), true).map(Value::from).unwrap_or(Value::Null),
        // sent to the page as a data URL: the picture is never served on the network
        "review_image" => match b.review_path(&text(0)).and_then(|p| std::fs::read(p).ok()) {
            Some(png) => {
                use base64::Engine;
                json!(format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(png)
                ))
            }
            None => Value::Null,
        },
        "open_review" => {
            open_review(b.review_path(&text(0)), b.review_folder());
            Value::Null
        }
        "save_review" => match b.review_path(&text(0)) {
            Some(from) => {
                let picked = rfd::FileDialog::new()
                    .set_file_name(
                        from.file_name()
                            .map(|f| f.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    )
                    .add_filter("PNG picture", &["png"])
                    .save_file();
                match picked.map(|to| std::fs::copy(&from, &to).map(|_| to)) {
                    Some(Ok(to)) => json!(to.display().to_string()),
                    _ => Value::Null,
                }
            }
            None => Value::Null,
        },
        "stop_control" => {
            b.stop_control();
            Value::Null
        }
        _ => return Err(format!("PixShare has no \"{name}\"")),
    })
}

/// Windows asks for admin once, then PixShare's firewall rules are set (and a Public network made Private).
#[cfg(windows)]
fn fix_firewall(a: &App) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let public = a.firewall.lock().unwrap()["public"] == true;
    let ok = crate::firewall::fix_elevated(&exe, a.backend.port(), public);
    a.check_firewall();
    ok
}

#[cfg(not(windows))]
fn fix_firewall(_: &App) -> bool {
    false
}

/// Shows a saved picture in Explorer (or Finder), or the pictures folder.
fn open_review(file: Option<std::path::PathBuf>, folder: Option<std::path::PathBuf>) {
    let mut c = if cfg!(windows) {
        std::process::Command::new("explorer")
    } else {
        std::process::Command::new("open")
    };
    match (file, folder) {
        (Some(f), _) if cfg!(windows) => c.arg(format!("/select,{}", f.display())),
        (Some(f), _) => c.arg("-R").arg(f),
        (None, Some(d)) => {
            let _ = std::fs::create_dir_all(&d);
            c.arg(d)
        }
        (None, None) => return,
    };
    let _ = c.spawn();
}

/// A PC from the list: its name and viewer address.
fn peer(b: &Backend, id: &str) -> Option<(String, String)> {
    let state = b.state();
    let p = state["peers"].as_array()?.iter().find(|p| p["id"] == id)?;
    Some((
        p["name"].as_str()?.to_owned(),
        format!("http://{}:{}/view", p["ip"].as_str()?, p["port"]),
    ))
}

fn copy(text: &str) {
    if let Err(e) = arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
        tracing::warn!("couldn't copy to the clipboard: {e}");
    }
}

/// Percent-encodes a name for a link's query.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|c| match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (c as char).to_string(),
            _ => format!("%{c:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_in_links() {
        assert_eq!(encode("Kamal's PC & co"), "Kamal%27s%20PC%20%26%20co");
        assert_eq!(encode("කමල්"), "%E0%B6%9A%E0%B6%B8%E0%B6%BD%E0%B7%8A");
    }

    #[test]
    fn the_page_is_the_python_versions() {
        assert!(
            PAGE.contains("pywebviewready"),
            "the window waits for this event to start"
        );
    }
}
