//! PixShare: see who in the office has PixShare open, ask to view their screen, and approve who views yours.

mod capture;
mod keyframe;
mod server;
mod video;

use std::net::IpAddr;

use clap::Parser;

/// Command-line flags. Kept compatible with the Python PixShare (the installer and old updaters call these).
#[derive(Parser, Debug, Clone)]
#[command(version, about)]
pub struct Args {
    /// TCP port for the viewer page and requests.
    #[arg(long, default_value_t = 47800)]
    pub port: u16,
    /// This PC's name as others see it.
    #[arg(long)]
    pub name: Option<String>,
    /// Address to listen on. Development and tests use 127.0.0.1, which needs no firewall rule.
    #[arg(long, default_value = "0.0.0.0")]
    pub host: IpAddr,
    /// Share a moving test picture instead of the screen (tests on machines without a display).
    #[arg(long)]
    pub test_pattern: bool,
    /// TEST BUILDS ONLY: allow every view request without asking.
    #[cfg(feature = "test-hooks")]
    #[arg(long)]
    pub auto_allow: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();
    let video = video::Video::start(video::Settings {
        fps: 30,
        max_height: 1080,
        test_pattern: args.test_pattern,
    })?;
    server::serve(args, video).await
}
