//! SaveHub Linux CLI 實作模組。

pub mod app;
pub mod catalog;
pub mod cli;
pub mod credentials;
pub mod diagnostics;
#[cfg(target_os = "linux")]
pub mod daemon;
#[cfg(target_os = "linux")]
pub mod inotify;
pub mod paths;
pub mod ui;
pub mod update;
pub mod watch;
