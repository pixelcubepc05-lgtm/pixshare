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
    /// Set the Windows Firewall rules for this exe and end (needs admin: the installer and the Fix button).
    #[arg(long)]
    firewall: bool,
    /// With --firewall: switch networks marked Public to Private (the office network).
    #[arg(long)]
    private_network: bool,
    /// Remove this exe's firewall rules and end (uninstall; needs admin).
    #[arg(long)]
    firewall_remove: bool,
    /// Check that this copy works (encoder, window, web view) and end with 0. The updater runs this first.
    #[arg(long, hide = true)]
    self_test: bool,
    /// TEST BUILDS ONLY: allow every view request without asking.
    #[cfg(feature = "test-hooks")]
    #[arg(long)]
    auto_allow: bool,
}

fn main() {
    tracing_subscriber::fmt().with_env_filter(filter()).init();
    let args = Args::parse();
    if args.firewall || args.firewall_remove {
        let exe = std::env::current_exe().unwrap_or_default();
        std::process::exit(if args.firewall_remove {
            pixshare::firewall::remove(&exe)
        } else {
            pixshare::firewall::apply(&exe, args.port, args.private_network)
        });
    }
    if args.self_test {
        self_test();
    }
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
    if !args.test_pattern {
        backend.listen_hotkey(); // the real app only: tests never take the shortcut from the PixShare in use
    }
    let app = pixshare::window::App::new(backend, pixshare::updater::Updater::start());
    if let Err(e) = pixshare::window::run(app, false) {
        fail(&format!("{e:#}"));
    }
}

/// The app has no console: say what went wrong in a box, then end.
fn fail(message: &str) -> ! {
    tracing::error!("PixShare can't start: {message}");
    #[cfg(windows)]
    pixshare::win::error_box("PixShare can't start", message);
    std::process::exit(1);
}

/// Encoder, then the window with its page (invisible). Ends the process: 0 only if all of it works.
fn self_test() -> ! {
    if let Err(e) = pixshare::video::self_test() {
        eprintln!("self-test: video: {e:#}");
        std::process::exit(2);
    }
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(45));
        eprintln!("self-test: the window's page never started");
        std::process::exit(3);
    });
    let mut config = Config::new(0, std::net::Ipv4Addr::LOCALHOST.into());
    config.discover = false;
    let backend = pixshare::backend::Backend::new(config).unwrap_or_else(|e| {
        eprintln!("self-test: {e:#}");
        std::process::exit(4)
    });
    let app = pixshare::window::App::new(backend, pixshare::updater::Updater::start());
    let e = pixshare::window::run(app, true).err();
    eprintln!("self-test: window: {e:?}");
    std::process::exit(5);
}

/// Only PixShare's own messages and warnings; the WebRTC library's chatter stays out.
fn filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "warn,pixshare=info,rtc=error,webrtc=error".into())
}
