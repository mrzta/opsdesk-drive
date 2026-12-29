//! File Explorer's right-click menu entries in the Microsoft Store version, whose registry entries
//! File Explorer cannot see. `windows/OpsDeskDrive/Store/Package.appxmanifest` names this library.
//! Each entry runs `OpsDeskDriveSync.exe`, as the entries in `drive-sync`'s `menu.rs` do.
#![allow(non_snake_case)]

#[cfg(any(windows, test))]
mod place;

#[cfg(windows)]
mod explorer;
