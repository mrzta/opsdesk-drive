//! The Windows side: a File Explorer folder, an icon by the clock, and the saved sign-in.

pub mod account;
pub mod folder;
pub mod free_space;
pub mod icon;
pub mod menu;
pub mod notify;
pub mod panel;
pub mod power;
pub mod report;
pub mod runner;
pub mod tray;
pub mod update;

/// A null-terminated string for Windows APIs.
fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.as_ref().encode_wide().chain([0]).collect()
}
