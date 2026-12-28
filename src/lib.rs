//! Shared spacemux daemon and client, used by the CLI and the desktop app.

pub mod agent;
pub mod client;
pub mod config;
pub mod daemon;
pub mod ipc;
pub mod layout;
pub mod pane;
pub mod platform;
pub mod tcp;
pub mod tui;
#[cfg(windows)]
pub mod winsec;
