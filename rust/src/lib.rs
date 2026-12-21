//! PixShare: see who in the office has PixShare open, ask to view their screen, and approve who views yours.
//!
//! `server::start` runs the network side on its own threads and returns a [`backend::Backend`], which the window
//! (and the tests) use to read the state and answer requests.

pub mod backend;
pub mod capture;
pub mod control;
pub mod discovery;
pub mod firewall;
pub mod guard;
pub mod keyframe;
pub mod marks;
pub mod server;
pub mod settings;
pub mod sound;
pub mod updater;
pub mod video;
#[cfg(windows)]
pub mod win;
pub mod window;
