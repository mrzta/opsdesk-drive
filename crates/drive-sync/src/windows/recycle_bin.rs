//! What was deleted from the synced folder waits in the Recycle Bin, and goes from there when somebody signs out.
//!
//! For each item, Windows keeps two files in `$Recycle.Bin\<user>` on the same disk. `$I` and some letters notes
//! where it was, and `$R` with the same letters is the item itself.

use std::{
    ffi::OsString,
    fs, io,
    os::windows::ffi::OsStringExt,
    path::{Component, Path, PathBuf, Prefix},
};

use anyhow::Result;
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_UPDATEDIR, SHCNF_PATHW};

use super::{
    account::log,
    folder::{relative_to, user_id},
    leave::remove_file,
    reach, wide,
};

/// Remove what was in the folder `root`, or was the folder itself, for good. Returns how many could not go.
pub fn forget(root: &Path) -> Result<usize> {
    let mut stuck = 0;
    let names = names_of(root);
    for name in &names {
        let Some(bin) = bin_for(name)? else { continue };
        stuck = stuck.max(remove_from(&bin, &names)?);
        // So that an open window and the icon show it.
        let shown = wide(&bin);
        unsafe { SHChangeNotify(SHCNE_UPDATEDIR, SHCNF_PATHW, Some(shown.as_ptr().cast()), None) };
    }
    Ok(stuck)
}

/// The folder as it is written here, and in full, as with `RUNNER~1` or a link on the way to it. The Recycle Bin
/// can have noted either. The folder itself may be gone already.
fn names_of(root: &Path) -> Vec<PathBuf> {
    let mut names = vec![root.to_path_buf()];
    let above = root.parent().and_then(|above| fs::canonicalize(above).ok());
    if let (Some(above), Some(name)) = (above, root.file_name()) {
        names.push(above.join(name));
    }
    names
}

/// This person's Recycle Bin on the disk of `path`. `None` for a folder in the network, which has none.
fn bin_for(path: &Path) -> Result<Option<PathBuf>> {
    let Some(Component::Prefix(prefix)) = path.components().next() else { return Ok(None) };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else { return Ok(None) };
    Ok(Some(PathBuf::from(format!(r"{}:\$Recycle.Bin", char::from(letter))).join(user_id()?)))
}

fn remove_from(bin: &Path, roots: &[PathBuf]) -> Result<usize> {
    let entries = match fs::read_dir(bin) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        entries => entries?,
    };
    let mut stuck = 0;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(letters) = name.to_str().and_then(|name| name.strip_prefix("$I")) else { continue };
        let was_in_root = fs::read(entry.path())
            .ok()
            .and_then(|note| place(&note))
            .is_some_and(|place| roots.iter().any(|root| relative_to(root, &place).is_some()));
        if !was_in_root {
            continue;
        }
        // The note goes last, so that this can be done again if it stops in the middle.
        let gone = remove(&reach(bin.join(format!("$R{letters}")))).and_then(|()| remove_file(&entry.path()));
        if let Err(err) = gone {
            log(&format!("an item stays in the Recycle Bin: {err}"));
            stuck += 1;
        }
    }
    Ok(stuck)
}

/// A folder with everything in it, but not what links in it lead to.
fn remove(item: &Path) -> io::Result<()> {
    let kind = match fs::symlink_metadata(item) {
        // Only the note was left.
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        kind => kind?.file_type(),
    };
    if !kind.is_dir() {
        return remove_file(item).or_else(|_| fs::remove_dir(item));
    }
    for entry in fs::read_dir(item)? {
        remove(&reach(entry?.path()))?;
    }
    fs::remove_dir(item)
}

/// Where an item was, from its note: the version, the size, the time, and then the path.
fn place(note: &[u8]) -> Option<PathBuf> {
    let version = u64::from_le_bytes(note.get(..8)?.try_into().ok()?);
    let path = match version {
        1 => note.get(24..)?,
        // Since Windows 10, with the length first.
        2 => {
            let length = u32::from_le_bytes(note.get(24..28)?.try_into().ok()?);
            note.get(28..)?.get(..usize::try_from(length).ok()?.checked_mul(2)?)?
        }
        _ => return None,
    };
    let path = path.as_chunks().0.iter().map(|two| u16::from_le_bytes(*two)).take_while(|unit| *unit != 0);
    let path: Vec<u16> = path.collect();
    (!path.is_empty()).then(|| OsString::from_wide(&path).into())
}

#[cfg(test)]
mod tests {
    use super::{super::folder::to_recycle_bin, *};
    use std::os::windows::ffi::OsStrExt;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("opsdesk-bin-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn note(version: u64, path: &str) -> Vec<u8> {
        let wide: Vec<u16> = std::ffi::OsStr::new(path).encode_wide().chain([0]).collect();
        let mut note = version.to_le_bytes().to_vec();
        note.extend([0; 16]);
        if version == 2 {
            note.extend(u32::try_from(wide.len()).unwrap().to_le_bytes());
        }
        note.extend(wide.iter().flat_map(|unit| unit.to_le_bytes()));
        if version == 1 {
            note.resize(544, 0);
        }
        note
    }

    #[test]
    fn only_what_was_in_the_folder_goes() {
        let bin = temp_dir();
        let items = [
            ("AAAAAA.txt", 2, r"C:\Users\me\OpsDesk Drive\Plan.txt", true),
            ("BBBBBB.txt", 1, r"c:\users\me\opsdesk drive\Work\Müller.txt", true),
            ("CCCCCC", 2, r"C:\Users\me\OpsDesk Drive", true),
            ("DDDDDD.txt", 2, r"C:\Users\me\OpsDesk Drive 2\Plan.txt", false),
            ("EEEEEE.txt", 2, r"C:\Users\me\Desktop\Plan.txt", false),
            ("FFFFFF.txt", 9, r"C:\Users\me\OpsDesk Drive\later.txt", false),
        ];
        for (letters, version, path, _) in items {
            fs::write(bin.join(format!("$I{letters}")), note(version, path)).unwrap();
            fs::write(bin.join(format!("$R{letters}")), "x").unwrap();
        }
        // An item that is gone already, a note that is cut off, and a file of Windows itself.
        fs::write(bin.join("$IGGGGGG.txt"), note(2, r"C:\Users\me\OpsDesk Drive\gone.txt")).unwrap();
        fs::write(bin.join("$IHHHHHH.txt"), &note(2, r"C:\Users\me\OpsDesk Drive\cut.txt")[..40]).unwrap();
        fs::write(bin.join("desktop.ini"), "x").unwrap();

        assert_eq!(remove_from(&bin, &[r"C:\Users\me\OpsDesk Drive".into()]).unwrap(), 0);
        for (letters, _, path, goes) in items {
            for kind in ["$I", "$R"] {
                assert_eq!(bin.join(format!("{kind}{letters}")).exists(), !goes, "{kind} of {path}");
            }
        }
        assert!(!bin.join("$IGGGGGG.txt").exists());
        assert!(bin.join("$IHHHHHH.txt").exists() && bin.join("desktop.ini").exists());
        fs::remove_dir_all(bin).unwrap();
        assert_eq!(remove_from(Path::new(r"C:\there\is\no\bin"), &[r"C:\a".into()]).unwrap(), 0);
    }

    /// With the real Recycle Bin, in which it only touches what this test put there.
    #[test]
    fn windows_notes_the_place_as_expected() {
        let (root, other) = (temp_dir(), temp_dir());
        fs::create_dir_all(root.join("Work/Old")).unwrap();
        fs::write(root.join("Work/Old/a.txt"), "a").unwrap();
        fs::write(root.join("Plan.txt"), "b").unwrap();
        fs::write(other.join("mine.txt"), "c").unwrap();
        let paths = [root.join("Work"), root.join("Plan.txt"), other.join("mine.txt")];
        let bin = bin_for(&root).unwrap().unwrap();
        let count = |root: &Path| {
            let notes = fs::read_dir(&bin).unwrap().flatten().map(|entry| entry.path());
            let notes = notes.filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("$I")));
            let places: Vec<_> = notes.filter_map(|path| place(&fs::read(path).ok()?)).collect();
            let names = names_of(root);
            places.iter().filter(|place| names.iter().any(|name| relative_to(name, place).is_some())).count()
        };
        // Some computers are set to delete at once.
        if paths.iter().any(|path| to_recycle_bin(path).is_err()) || count(&other) == 0 {
            eprintln!("skipped: nothing gets into a Recycle Bin here");
            return;
        }
        assert_eq!((count(&root), count(&other)), (2, 1));
        assert_eq!(forget(&root).unwrap(), 0);
        assert_eq!((count(&root), count(&other)), (0, 1));
        assert_eq!(forget(&other).unwrap(), 0);
        assert_eq!(count(&other), 0);
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(other).unwrap();
    }
}
