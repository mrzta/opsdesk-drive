//! Windows side of automatic "Free up space": reads placeholder state and turns chosen files
//! back into online-only placeholders. [`crate::free_space`] decides which files may be chosen.
//!
//! Only an exclusive handle is updated, only while the placeholder is still in sync, and never
//! while it is marked "Always keep on this device".

use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{ensure, Context, Result};
use cloud_filter::placeholder::{PinState, Placeholder, UpdateOptions};
use windows::{
    core::PCWSTR,
    Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    },
};

use super::{folder::ExplorerFolder, wide};
use crate::{
    engine::LocalFolder,
    free_space::{self, LocalFile, Policy},
};

/// Make the files chosen by `policy` online-only again. Their contents stay in the vault.
pub fn run(folder: &ExplorerFolder, root: &Path, policy: &Policy) -> Result<()> {
    if !policy.enabled {
        return Ok(());
    }
    let mut files = Vec::new();
    for item in folder.scan()? {
        if item.is_dir {
            continue;
        }
        let full = folder.full(&item.path);
        let Ok(metadata) = fs::metadata(&full) else {
            continue;
        };
        let attributes = metadata.file_attributes();
        files.push(LocalFile {
            path: item.path,
            is_dir: false,
            uploaded: item.tag.is_some(),
            edited: item.edited,
            pinned: attributes & FILE_ATTRIBUTE_PINNED.0 != 0,
            online_only: attributes & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 != 0,
            size: metadata.file_size(),
            last_opened: last_opened(&metadata),
        });
    }
    // If the disk size cannot be read, still honour the age rule but never force on low space.
    let free = free_bytes(root).unwrap_or(u64::MAX);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    let plan = free_space::plan(&files, policy, free, now);
    if plan.files.is_empty() {
        return Ok(());
    }
    let mut freed = 0usize;
    let mut first_error = None;
    for path in &plan.files {
        match dehydrate(folder, path) {
            Ok(()) => freed += 1,
            // Busy or changed since the scan; the next pass will look again.
            Err(err) => {
                first_error.get_or_insert(err);
            }
        }
    }
    if freed > 0 {
        super::account::log(&format!("freed up space in {freed} file(s)"));
    }
    if let Some(err) = first_error {
        super::account::log(&format!("could not free up space in some files: {err:#}"));
    }
    Ok(())
}

fn dehydrate(folder: &ExplorerFolder, path: &Path) -> Result<()> {
    let full = folder.full(path);
    let mut file = Placeholder::options().exclusive().write_access().open(&full)?;
    let info = file.info()?.context("not a synced file")?;
    ensure!(info.is_in_sync(), "it was edited just now");
    ensure!(
        !matches!(info.pin_state(), PinState::Pinned),
        "it is kept on this device"
    );
    let options = UpdateOptions::default().update_if_in_sync().dehydrate();
    file.update(options, None)?;
    Ok(())
}

fn free_bytes(root: &Path) -> Option<u64> {
    let root = wide(root);
    let mut available = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), Some(&mut available), None, None).ok()?;
    }
    Some(available)
}

fn seconds(time: std::io::Result<SystemTime>) -> Option<u64> {
    let secs = time.ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    (secs > 0).then_some(secs)
}

/// The latest time this PC saw the file used or changed, so a recent save counts as use too.
fn last_opened(metadata: &fs::Metadata) -> Option<u64> {
    [
        seconds(metadata.accessed()),
        seconds(metadata.modified()),
        seconds(metadata.created()),
    ]
    .into_iter()
    .flatten()
    .max()
}
