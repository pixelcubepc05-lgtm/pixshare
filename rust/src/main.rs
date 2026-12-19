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
    /// TEST BUILDS ONLY: allow every view request without asking.
    #[cfg(feature = "test-hooks")]
    #[arg(long)]
    auto_allow: bool,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();
    let mut config = Config::new(args.port, args.host);
    config.name = args.name;
    config.test_pattern = args.test_pattern;
    #[cfg(feature = "test-hooks")]
    {
        config.auto_allow = args.auto_allow;
    }
    let backend = pixshare::server::start(config)?;
    if let Some(e) = backend.state()["error"].as_str() {
        anyhow::bail!("{e}");
    }
    println!("PixShare is running: {}", backend.url());
    // the owner window comes in the next step; until then this console shows requests, and Ctrl+C quits
    loop {
        std::thread::park();
    }
}
