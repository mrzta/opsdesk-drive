//! What went wrong in detail. It can name files, so it is in a file of its own and not in the log of the desktop:
//! that way it goes when somebody signs out.

use std::{
    fmt::Display,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::OnceLock,
};

use drive_desktop::places::Places;
use drive_sync::linux::local_time;

/// The one before is kept too.
const LARGEST: u64 = 256 * 1024;

static FILE: OnceLock<PathBuf> = OnceLock::new();

pub fn open(places: &Places) {
    let _ = FILE.set(places.data.join("sync/log"));
}

/// Losing a line is no reason to stop anything.
pub fn write(text: impl Display) {
    let Some(file) = FILE.get() else { return };
    if fs::metadata(file).is_ok_and(|it| it.len() > LARGEST) {
        let _ = fs::rename(file, file.with_extension("old"));
    }
    let _ = file.parent().map(fs::create_dir_all);
    if let Ok(mut log) = OpenOptions::new().create(true).append(true).mode(0o600).open(file) {
        let _ = writeln!(log, "{} {text}", local_time().unwrap_or_default());
    }
}

pub fn forget() {
    if let Some(file) = FILE.get() {
        let _ = fs::remove_file(file);
        let _ = fs::remove_file(file.with_extension("old"));
    }
}
