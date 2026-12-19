use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::net::IpAddr;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use clap::Parser;
use pixshare::backend::{APP_PORT, Backend, Config};
use serde_json::Value;

/// Command-line flags. Kept compatible with the Python PixShare (the installer and old updaters call these).
#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// TCP port for the viewer page and requests.
    #[arg(long, default_value_t = APP_PORT)]
    port: u16,
    /// This PC's name as others see it.
    #[arg(long)]
    name: Option<String>,
    /// Address to listen on. Development and tests use 127.0.0.1, which needs no firewall rule.
    #[arg(long, default_value = "0.0.0.0")]
    host: IpAddr,
    /// Share a moving test picture instead of the screen (tests on machines without a display).
    #[arg(long)]
    test_pattern: bool,
    /// TEST BUILDS ONLY: allow every view request without asking.
    #[cfg(feature = "test-hooks")]
    #[arg(long)]
    auto_allow: bool,
}

fn main() {
    tracing_subscriber::fmt().with_env_filter(filter()).init();
    let args = Args::parse();
    let mut config = Config::new(args.port, args.host);
    config.name = args.name;
    config.test_pattern = args.test_pattern;
    #[cfg(feature = "test-hooks")]
    {
        config.auto_allow = args.auto_allow;
    }
    let backend = match pixshare::server::start(config) {
        Ok(b) => b,
        Err(e) => fail(&format!("{e:#}")),
    };
    if let Some(e) = backend.state()["error"].as_str() {
        fail(e);
    }
    console(&backend);
}

/// Only PixShare's own messages and warnings; the WebRTC library's chatter stays out of the console.
fn filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "warn,pixshare=info,rtc=error,webrtc=error".into())
}

fn fail(message: &str) -> ! {
    eprintln!("\nPixShare can't start: {message}\n\nPress Enter to close.");
    let _ = std::io::stdin().lock().lines().next();
    std::process::exit(1);
}

/// Until the owner window is built (next milestone), this console is the owner's side: it asks Allow / Deny,
/// shows who is watching, and hides the screen. A request is allowed only by typing y and Enter after it appears.
fn console(b: &Backend) -> ! {
    println!("PixShare 2 (Rust test build) is running as \"{}\".", b.name());
    println!("Others open:  {}", b.url());
    println!("On this PC:   http://localhost:{}/view", b.port());
    println!("Type  h + Enter  to hide or show your screen,  q + Enter  to quit.\n");

    let (lines_tx, lines) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if lines_tx.send(line.trim().to_lowercase()).is_err() {
                break;
            }
        }
    });

    let mut asked: HashSet<String> = HashSet::new();
    let mut watching: HashSet<String> = HashSet::new();
    loop {
        let state = b.state();
        report_viewers(&state, &mut watching);
        let request = state["requests"]
            .as_array()
            .and_then(|r| r.iter().find(|r| !asked.contains(s(&r["rid"]))).cloned());
        if let Some(r) = request {
            let rid = s(&r["rid"]).to_owned();
            asked.insert(rid.clone());
            while lines.try_recv().is_ok() {} // anything typed before the question can't answer it
            let pc = r["pc"]
                .as_str()
                .map(|p| format!("from the PC \"{p}\""))
                .unwrap_or("not a PixShare PC we can see".into());
            print!(
                "\n>>> {} ({}, {}) wants to view your screen.\n    Allow? Type y or n, then Enter ({} s): ",
                s(&r["name"]),
                pc,
                s(&r["ip"]),
                r["left"]
            );
            let _ = std::io::stdout().flush();
            let start = Instant::now();
            loop {
                match lines.recv_timeout(Duration::from_millis(300)) {
                    Ok(answer) if answer == "y" || answer == "yes" => {
                        b.answer(&rid, true);
                        println!("    Allowed.");
                        break;
                    }
                    Ok(answer) if answer == "n" || answer == "no" => {
                        b.answer(&rid, false);
                        println!("    Denied.");
                        break;
                    }
                    Ok(_) => {
                        print!("    Type y or n, then Enter: ");
                        let _ = std::io::stdout().flush();
                    }
                    Err(_) => {
                        let still_waiting = b.state()["requests"]
                            .as_array()
                            .is_some_and(|r| r.iter().any(|r| s(&r["rid"]) == rid));
                        if !still_waiting {
                            let why = if start.elapsed() >= b.config().ask_timeout {
                                "no answer, so it was declined"
                            } else {
                                "they stopped asking"
                            };
                            println!("\n    ({why})");
                            break;
                        }
                    }
                }
            }
            continue;
        }
        match lines.recv_timeout(Duration::from_millis(300)) {
            Ok(cmd) if cmd == "q" => std::process::exit(0),
            Ok(cmd) if cmd == "h" => {
                let hidden = b.set_hidden(!b.video().hidden());
                println!(
                    "{}",
                    if hidden {
                        "Your screen is HIDDEN: viewers see a blur."
                    } else {
                        "Your screen is shown again."
                    }
                );
            }
            _ => {}
        }
    }
}

fn report_viewers(state: &Value, watching: &mut HashSet<String>) {
    let now: Vec<&Value> = state["viewers"]
        .as_array()
        .map(|v| v.iter().collect())
        .unwrap_or_default();
    for v in &now {
        if watching.insert(s(&v["vid"]).to_owned()) {
            println!("+ {} ({}) is watching.", s(&v["name"]), s(&v["ip"]));
        }
    }
    let still: HashSet<String> = now.iter().map(|v| s(&v["vid"]).to_owned()).collect();
    for gone in watching.difference(&still).cloned().collect::<Vec<_>>() {
        watching.remove(&gone);
        println!("- a viewer left.");
    }
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
