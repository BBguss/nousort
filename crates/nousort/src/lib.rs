//! nousort: automatic file organizer for Windows.
//!
//! The binary `nousort` runs the engine with a tray icon; `nousortctl` is the
//! console front-end for scripting.

pub use nousort_core as core;

#[cfg(windows)]
pub mod app;
#[cfg(windows)]
pub mod autostart;
#[cfg(windows)]
pub mod cli;
#[cfg(windows)]
pub mod ctl;
#[cfg(windows)]
pub mod engine;
#[cfg(windows)]
pub mod folders;
#[cfg(windows)]
pub mod fsops;
#[cfg(windows)]
pub mod instance;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
pub mod localtime;
#[cfg(windows)]
pub mod logging;
#[cfg(windows)]
pub mod look;
#[cfg(windows)]
pub mod paths;
#[cfg(windows)]
pub mod power;
#[cfg(windows)]
pub mod preview;
#[cfg(windows)]
pub mod probe;
#[cfg(windows)]
pub mod report;
#[cfg(windows)]
pub mod scan;
#[cfg(windows)]
pub mod settings;
#[cfg(windows)]
pub mod shellmenu;
#[cfg(windows)]
pub mod thumbnail;
#[cfg(windows)]
pub mod toast;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod ui;
#[cfg(windows)]
pub mod ui_server;
#[cfg(windows)]
mod util;
#[cfg(windows)]
pub mod watch;

// Scaffolding: dependencies the upcoming modules use. Drop each line once a
// module uses the crate for real.
#[cfg(not(windows))]
use {log as _, serde as _, serde_json as _};
#[cfg(windows)]
use windows_core as _;
