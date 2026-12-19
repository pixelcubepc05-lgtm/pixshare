// The installed app has a window only; no black console behind it. Debug builds keep the console for logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::IpAddr;

use clap::Parser;
use pixshare::backend::{APP_PORT, Config};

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
    /// Run without the window (automatic tests). Nobody can click Allow, so requests are refused.
    #[arg(long)]
    no_window: bool,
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
        Err(e) => {
            tracing::error!("PixShare can't start: {e:#}");
            std::process::exit(1);
        }
    };
    // a start-up problem (say, the port is taken) shows in the window's red bar; without one, it ends here
    if args.no_window {
        if let Some(e) = backend.state()["error"].as_str() {
            tracing::error!("{e}");
            std::process::exit(1);
        }
        println!("PixShare is running: {}", backend.url());
        loop {
            std::thread::park();
        }
    }
    if let Err(e) = pixshare::window::run(backend) {
        tracing::error!("{e:#}");
        std::process::exit(1);
    }
}

/// Only PixShare's own messages and warnings; the WebRTC library's chatter stays out.
fn filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "warn,pixshare=info,rtc=error,webrtc=error".into())
}
