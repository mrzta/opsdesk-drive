//! The desktop's trash, as <https://specifications.freedesktop.org/trash-spec/latest/> has it, so that
//! the file manager shows what is in it and can put it back.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context, Result};
use rustix::fs::{self as sys, Mode, OFlags};

use super::files::{Look, Root};

/// Where files go that were deleted elsewhere, for the person to get them back from.
pub enum Bin {
    /// The trash in the folder where the desktop keeps the person's own data, such as `~/.local/share`.
    In(PathBuf),
    /// The desktop is asked to put a file in its trash, by a program that may not do that itself.
    Desktop(Box<Ask>),
}

/// Gets a file that is open for reading and writing, as the desktop only takes what a program could also
/// delete.
pub type Ask = dyn Fn(BorrowedFd<'_>) -> io::Result<()> + Send;

/// A trash on the same disk as the synced folder.
pub struct Trash {
    /// Paths are noted relative to this, except in the person's own trash.
    top: Option<PathBuf>,
    info: PathBuf,
    files: OwnedFd,
}

/// Where something in the trash is, to get it back at once.
pub struct Thrown {
    pub name: OsString,
    info: PathBuf,
}

impl Trash {
    /// `home` is where the desktop keeps the person's own data, such as `~/.local/share`.
    pub fn open(root: &Root, home: &Path) -> Result<Self> {
        let folder = fs::canonicalize(&root.path)?;
        let device = fs::metadata(&folder)?.dev();
        fs::DirBuilder::new().recursive(true).mode(0o700).create(home)?;
        if fs::metadata(home)?.dev() == device {
            return Self::in_dir(&home.join("Trash"), None);
        }
        let on_disk = |path: &&Path| fs::metadata(path).is_ok_and(|it| it.dev() == device);
        let top = folder.ancestors().take_while(on_disk).last().context("the folder is nowhere")?.to_path_buf();
        let person = rustix::process::getuid().as_raw();
        // One for all people, made by whoever looks after the computer.
        let shared = top.join(".Trash");
        let is_fine = |it: fs::Metadata| it.is_dir() && it.mode() & 0o1000 != 0;
        if fs::symlink_metadata(&shared).is_ok_and(is_fine)
            && let Ok(trash) = Self::in_dir(&shared.join(person.to_string()), Some(&top))
        {
            return Ok(trash);
        }
        Self::in_dir(&top.join(format!(".Trash-{person}")), Some(&top))
    }

    fn in_dir(dir: &Path, top: Option<&Path>) -> Result<Self> {
        let (files, info) = (dir.join("files"), dir.join("info"));
        for dir in [dir, &files, &info] {
            match fs::DirBuilder::new().mode(0o700).create(dir) {
                Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err.into()),
                _ => {}
            }
            let made = fs::symlink_metadata(dir)?;
            ensure!(made.is_dir() && made.uid() == rustix::process::getuid().as_raw(), "the trash is not a folder");
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        Ok(Self { top: top.map(Path::to_path_buf), info, files: sys::open(&files, flags, Mode::empty())? })
    }

    /// Moves something from `path` in the folder here, in one step.
    pub fn throw(&self, root: &Root, path: &Path) -> Result<Thrown> {
        let full = fs::canonicalize(&root.path)?.join(path);
        let noted = match &self.top {
            Some(top) => full.strip_prefix(top).context("the folder is not on that disk")?,
            None => &full,
        };
        let text = format!("[Trash Info]\nPath={}\nDeletionDate={}\n", encoded(noted), local_time()?);
        let wanted = path.file_name().context("no name")?;
        for number in 1..10_000 {
            let name = numbered(wanted, number);
            let mut info = name.clone();
            info.push(".trashinfo");
            let info = self.info.join(info);
            // First, as the specification says, because that is what reserves the name.
            let mut new = fs::OpenOptions::new();
            match new.write(true).create_new(true).mode(0o600).open(&info) {
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err.into()),
                Ok(mut file) => {
                    let moved = io::Write::write_all(&mut file, text.as_bytes())
                        .and_then(|()| root.move_out(path, &self.files, &name));
                    match moved {
                        Ok(()) => return Ok(Thrown { name, info }),
                        Err(err) => {
                            let _ = fs::remove_file(&info);
                            if err.kind() != io::ErrorKind::AlreadyExists {
                                return Err(err.into());
                            }
                        }
                    }
                }
            }
        }
        anyhow::bail!("the trash is full of files with this name")
    }

    pub fn look(&self, root: &Root, thrown: &Thrown) -> io::Result<Look> {
        root.look_in(self.files.as_fd(), &thrown.name)
    }

    /// Back to where it was, or to `to` if that is taken by now.
    pub fn take_back(&self, root: &Root, thrown: &Thrown, to: &Path) -> io::Result<()> {
        root.move_in(&self.files, &thrown.name, to)?;
        fs::remove_file(&thrown.info)
    }
}

/// `name`, `name.2`… before the ending. Names can have at most 255 bytes, also with what is added.
fn numbered(name: &OsStr, number: u32) -> OsString {
    const LONGEST: usize = 255 - ".trashinfo".len();
    let text = name.to_string_lossy();
    if number == 1 && name.len() <= LONGEST {
        return name.to_os_string();
    }
    let (stem, ending) = match text.rfind('.') {
        Some(dot) if dot > 0 && text.len() - dot < 20 => text.split_at(dot),
        _ => (&*text, ""),
    };
    let mut stem = stem.to_string();
    let number = if number == 1 { String::new() } else { format!(".{number}") };
    while stem.len() + number.len() + ending.len() > LONGEST {
        stem.pop();
    }
    format!("{stem}{number}{ending}").into()
}

/// As in a web address, which leaves `/` as it is.
fn encoded(path: &Path) -> String {
    path.as_os_str()
        .as_bytes()
        .iter()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => char::from(*byte).to_string(),
            byte => format!("%{byte:02X}"),
        })
        .collect()
}

/// The time on this computer's clock.
pub fn local_time() -> Result<String> {
    // SAFETY: `localtime_r` only writes to the structure it is given, which is valid when it says so.
    let (time, done) = unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        let secs = libc::time(std::ptr::null_mut());
        let done = !libc::localtime_r(&raw const secs, &raw mut time).is_null();
        (time, done)
    };
    ensure!(done, "the time is not known");
    Ok(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        time.tm_year + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min,
        time.tm_sec
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_trash_is_as_other_programs_expect_it() {
        let dir = tempfile::tempdir().unwrap();
        let (home, folder) = (dir.path().join("share"), dir.path().join("My Drive"));
        fs::create_dir_all(folder.join("Ä b")).unwrap();
        let root = Root::open(&folder).unwrap();
        let trash = Trash::open(&root, &home).unwrap();
        let path = Path::new("Ä b/50% [1].txt");
        for text in ["one", "two"] {
            fs::write(folder.join(path), text).unwrap();
            trash.throw(&root, path).unwrap();
        }
        let files = home.join("Trash/files");
        assert_eq!(fs::read(files.join("50% [1].txt")).unwrap(), b"one");
        assert_eq!(fs::read(files.join("50% [1].2.txt")).unwrap(), b"two");
        let info = fs::read_to_string(home.join("Trash/info/50% [1].2.txt.trashinfo")).unwrap();
        let lines: Vec<_> = info.lines().collect();
        assert_eq!(lines[0], "[Trash Info]");
        let at = format!("Path={}/My%20Drive/%C3%84%20b/50%25%20%5B1%5D.txt", dir.path().display());
        assert_eq!(lines[1], at);
        let date = lines[2].strip_prefix("DeletionDate=").unwrap();
        assert!(date.len() == 19 && &date[10..11] == "T", "{date}");

        fs::write(folder.join("back.txt"), "back").unwrap();
        let thrown = trash.throw(&root, Path::new("back.txt")).unwrap();
        trash.take_back(&root, &thrown, Path::new("back.txt")).unwrap();
        assert_eq!(fs::read(folder.join("back.txt")).unwrap(), b"back");
        assert!(!home.join("Trash/info/back.txt.trashinfo").exists());
        assert!(trash.throw(&root, Path::new("nothing")).is_err());
        assert_eq!(fs::read_dir(home.join("Trash/info")).unwrap().count(), 2);
    }

    #[test]
    fn long_names_stay_within_what_a_disk_takes() {
        for name in ["é".repeat(127), format!("{}.docx", "a".repeat(250))] {
            for number in [1, 2, 9999] {
                let made = numbered(OsStr::new(&name), number);
                assert!(made.len() <= 245, "{made:?}");
            }
        }
        assert_eq!(numbered(OsStr::new(".hidden"), 2), ".hidden.2");
        assert_eq!(numbered(OsStr::new("a.tar.gz"), 3), "a.tar.3.gz");
    }
}
