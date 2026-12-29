//! The [icon](crate::icon) in the forms Windows takes.

use std::path::{Path, PathBuf};

use anyhow::Result;
use windows::Win32::UI::WindowsAndMessaging::{CreateIcon, HICON};

use crate::icon::{draw, ico, Colour};

pub fn load(badge: Colour) -> Result<HICON> {
    const SIZE: usize = 32;
    let mask = [0u8; SIZE * SIZE / 8];
    let pixels = draw(SIZE, Some(badge));
    let side = SIZE as i32;
    Ok(unsafe { CreateIcon(None, side, side, 1, 32, mask.as_ptr(), pixels.as_ptr()) }?)
}

/// Write the plain icon to `dir` for File Explorer.
pub fn save(dir: &Path) -> Result<PathBuf> {
    // File Explorer remembers icons by path, so a new drawing needs a new name.
    let path = dir.join("drive-2.ico");
    std::fs::write(&path, ico())?;
    let _ = std::fs::remove_file(dir.join("drive.ico"));
    Ok(path)
}
