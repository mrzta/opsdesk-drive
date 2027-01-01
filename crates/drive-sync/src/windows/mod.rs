//! The Windows side: a File Explorer folder, an icon by the clock, and the saved sign-in.

pub mod account;
pub mod backup;
pub mod folder;
pub mod free_space;
pub mod icon;
pub mod leave;
pub mod menu;
pub mod notify;
pub mod package;
pub mod panel;
pub mod power;
pub mod recycle_bin;
pub mod report;
pub mod runner;
pub mod shared;
pub mod tray;
pub mod update;

/// `path` in a form that reaches it however long or unusual it is.
fn reach(path: std::path::PathBuf) -> std::path::PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    match crate::names::verbatim(&wide) {
        Some(wide) => std::ffi::OsString::from_wide(&wide).into(),
        None => path,
    }
}

/// A null-terminated string for Windows APIs.
fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.as_ref().encode_wide().chain([0]).collect()
}
