//! Keeps a local folder and an encrypted OpsDesk Drive vault the same.
//!
//! [`engine`] decides what to do and is independent of the operating system. The Windows binary
//! supplies the folder: a File Explorer sync root whose files download when they are opened. On Linux
//! it is an ordinary folder with all files in it.

pub mod backup;
pub mod delete_guard;
pub mod engine;
pub mod event_log;
pub mod free_space;
pub use drive_core::freshness;
pub mod icon;
pub mod ignore;
pub mod leave;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod names;
pub mod redact;
pub mod report;
pub mod selective;
pub mod settings;
pub mod shared;
pub mod status;
pub mod throttle;
pub mod transfer;
pub mod vault;
#[cfg(windows)]
pub mod windows;
