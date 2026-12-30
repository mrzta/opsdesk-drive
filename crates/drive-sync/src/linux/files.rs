//! File operations that cannot leave one folder, whatever other programs change in it meanwhile.
//!
//! Every path is relative to the folder and is opened by the kernel in one step that follows no
//! links and enters no other disk. Where a program may not ask for that, such as in a snap, each part of
//! the path is opened on its own, with the same rules.

use std::{
    ffi::{OsStr, OsString},
    fmt, fs, io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::ffi::OsStringExt,
    },
    path::{Component, Path, PathBuf},
    sync::{Once, OnceLock},
};

use rustix::fs::{self as sys, AtFlags, FileType, Mode, OFlags, RenameFlags, ResolveFlags, StatxFlags};
use serde::{Deserialize, Serialize};

use crate::engine::Stamp;

/// Tells one file from another, also after it was renamed. The number alone is not enough, because a
/// new file often gets that of one just deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Identity {
    #[serde(rename = "i")]
    pub inode: u64,
    #[serde(rename = "b")]
    pub born: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Link,
    /// A pipe, a device or the like.
    Special,
    /// The top of another disk.
    OtherDisk,
}

#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub kind: Kind,
    pub identity: Identity,
    pub stamp: Stamp,
    /// Seconds since 1970.
    pub modified: i64,
    pub mode: u32,
}

pub struct Root {
    pub path: PathBuf,
    pub(super) dir: OwnedFd,
    device: (u32, u32),
    mount: u64,
}

fn stat(dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<(sys::Statx, Kind)> {
    let wanted = StatxFlags::BASIC_STATS | StatxFlags::BTIME | StatxFlags::MNT_ID;
    let mut flags = AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT;
    if name.is_empty() {
        flags |= AtFlags::EMPTY_PATH;
    }
    let stat = sys::statx(dir, name, flags, wanted)?;
    let kind = match FileType::from_raw_mode(u32::from(stat.stx_mode)) {
        FileType::RegularFile => Kind::File,
        FileType::Directory => Kind::Dir,
        FileType::Symlink => Kind::Link,
        _ => Kind::Special,
    };
    Ok((stat, kind))
}

fn nanos(time: sys::StatxTimestamp) -> i64 {
    time.tv_sec.wrapping_mul(1_000_000_000).wrapping_add(i64::from(time.tv_nsec))
}

fn look_of(stat: &sys::Statx, kind: Kind) -> Look {
    Look {
        kind,
        identity: Identity { inode: stat.stx_ino, born: nanos(stat.stx_btime) },
        stamp: Stamp {
            size: stat.stx_size,
            modified: nanos(stat.stx_mtime).cast_unsigned(),
            // Goes forward with changes, and no program can set it back.
            writes: nanos(stat.stx_ctime).cast_unsigned(),
        },
        modified: stat.stx_mtime.tv_sec,
        mode: u32::from(stat.stx_mode) & 0o777,
    }
}

impl Root {
    /// `path` itself may be a link to a folder elsewhere.
    pub fn open(path: &Path) -> io::Result<Self> {
        ignore_lease_signals();
        let dir = sys::open(path, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        let (stat, _) = stat(dir.as_fd(), OsStr::new(""))?;
        Ok(Self {
            path: path.to_path_buf(),
            dir,
            device: (stat.stx_dev_major, stat.stx_dev_minor),
            mount: stat.stx_mnt_id,
        })
    }

    pub fn again(&self) -> io::Result<Self> {
        Ok(Self { path: self.path.clone(), dir: self.dir.try_clone()?, ..*self })
    }

    pub fn identity(&self) -> io::Result<Identity> {
        let (stat, kind) = stat(self.dir.as_fd(), OsStr::new(""))?;
        Ok(look_of(&stat, kind).identity)
    }

    /// Whether the folder is still where it was opened.
    pub fn is_in_place(&self) -> io::Result<bool> {
        let now = Self::open(&self.path)?;
        Ok(now.identity()? == self.identity()? && now.device == self.device)
    }

    pub fn open_at(&self, path: &Path, flags: OFlags, mode: Mode) -> io::Result<OwnedFd> {
        let path = if path.as_os_str().is_empty() { Path::new(".") } else { path };
        let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
        let flags = flags | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        if !opens_in_one_step() {
            return self.open_part_by_part(path, flags, mode);
        }
        loop {
            match sys::openat2(&self.dir, path, flags, mode, resolve) {
                Err(rustix::io::Errno::INTR) => {}
                result => return Ok(result?),
            }
        }
    }

    fn open_part_by_part(&self, path: &Path, flags: OFlags, mode: Mode) -> io::Result<OwnedFd> {
        let mut dir = None;
        let mut parts = path.components().peekable();
        while let Some(part) = parts.next() {
            let name = match part {
                Component::Normal(name) => name,
                Component::CurDir => OsStr::new("."),
                _ => return Err(io::Error::from_raw_os_error(libc::EXDEV)),
            };
            let above = dir.as_ref().map_or(self.dir.as_fd(), AsFd::as_fd);
            let opened = match parts.peek() {
                Some(_) => {
                    let way = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                    sys::openat(above, name, way, Mode::empty())
                }
                None => sys::openat(above, name, flags, mode),
            }?;
            if self.look_at(&opened)?.kind == Kind::OtherDisk {
                return Err(io::Error::from_raw_os_error(libc::EXDEV));
            }
            dir = Some(opened);
        }
        dir.ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }

    pub fn open_dir(&self, path: &Path) -> io::Result<OwnedFd> {
        self.open_at(path, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())
    }

    /// For reading only. Never waits, also not for the other end of a pipe.
    pub fn open_file(&self, path: &Path) -> io::Result<fs::File> {
        let file = self.open_at(path, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty())?;
        match stat(file.as_fd(), OsStr::new(""))?.1 {
            Kind::File => Ok(file.into()),
            _ => Err(io::Error::other("it is not a file")),
        }
    }

    pub fn create_file(&self, path: &Path) -> io::Result<fs::File> {
        let flags = OFlags::RDWR | OFlags::CREATE;
        Ok(self.open_at(path, flags, Mode::from_raw_mode(0o600))?.into())
    }

    fn parent<'p>(&self, path: &'p Path) -> io::Result<(OwnedFd, &'p OsStr)> {
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let above = path.parent().unwrap_or(Path::new(""));
        Ok((self.open_at(above, OFlags::PATH | OFlags::DIRECTORY, Mode::empty())?, name))
    }

    pub fn look(&self, path: &Path) -> io::Result<Look> {
        let (dir, name) = self.parent(path)?;
        self.look_in(dir.as_fd(), name)
    }

    pub fn look_in(&self, dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<Look> {
        let (stat, kind) = stat(dir, name)?;
        let here = (stat.stx_dev_major, stat.stx_dev_minor) == self.device && stat.stx_mnt_id == self.mount;
        Ok(look_of(&stat, if here { kind } else { Kind::OtherDisk }))
    }

    pub fn look_at(&self, file: &impl AsFd) -> io::Result<Look> {
        self.look_in(file.as_fd(), OsStr::new(""))
    }

    /// What is in an open folder. Something that is gone by the time it is looked at is left out.
    pub fn list(&self, dir: &OwnedFd) -> io::Result<Vec<(OsString, Look)>> {
        let mut found = Vec::new();
        for entry in sys::Dir::read_from(dir)? {
            let name = OsString::from_vec(entry?.file_name().to_bytes().to_vec());
            if name == "." || name == ".." {
                continue;
            }
            match self.look_in(dir.as_fd(), &name) {
                Ok(look) => found.push((name, look)),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        Ok(found)
    }

    /// Never replaces anything that is at `to`.
    pub fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.rename_with(from, to, RenameFlags::NOREPLACE)
    }

    /// Two items change places in one step.
    pub fn swap(&self, one: &Path, other: &Path) -> io::Result<()> {
        self.rename_with(one, other, RenameFlags::EXCHANGE)
    }

    fn rename_with(&self, from: &Path, to: &Path, flags: RenameFlags) -> io::Result<()> {
        let (from, old) = self.parent(from)?;
        let (to, new) = self.parent(to)?;
        Ok(sys::renameat_with(from, old, to, new, flags)?)
    }

    /// Into an open folder on the same disk, which can be outside this one.
    pub fn move_out(&self, from: &Path, dir: &OwnedFd, name: &OsStr) -> io::Result<()> {
        let (from, old) = self.parent(from)?;
        Ok(sys::renameat_with(from, old, dir, name, RenameFlags::NOREPLACE)?)
    }

    pub fn move_in(&self, dir: &OwnedFd, name: &OsStr, to: &Path) -> io::Result<()> {
        let (to, new) = self.parent(to)?;
        Ok(sys::renameat_with(dir, name, to, new, RenameFlags::NOREPLACE)?)
    }

    pub fn make_dir(&self, path: &Path, mode: u32) -> io::Result<()> {
        let (dir, name) = self.parent(path)?;
        Ok(sys::mkdirat(dir, name, Mode::from_raw_mode(mode))?)
    }

    pub fn remove_file(&self, path: &Path) -> io::Result<()> {
        let (dir, name) = self.parent(path)?;
        Ok(sys::unlinkat(dir, name, AtFlags::empty())?)
    }

    /// Only if it is empty.
    pub fn remove_dir(&self, path: &Path) -> io::Result<()> {
        let (dir, name) = self.parent(path)?;
        Ok(sys::unlinkat(dir, name, AtFlags::REMOVEDIR)?)
    }

    /// Makes sure that the names in a folder outlast a power cut.
    pub fn settle_dir(&self, path: &Path) -> io::Result<()> {
        Ok(sys::fsync(self.open_dir(path)?)?)
    }

    /// Bytes that this person can still fill, and those of the whole disk.
    pub fn space(&self) -> io::Result<(u64, u64)> {
        let disk = sys::fstatvfs(&self.dir)?;
        Ok((disk.f_bavail.saturating_mul(disk.f_frsize), disk.f_blocks.saturating_mul(disk.f_frsize)))
    }

    fn format(&self) -> io::Result<u64> {
        // The numbers are 32 bits wide, but the type of the field differs between systems.
        #[allow(clippy::unnecessary_cast, clippy::cast_sign_loss)]
        Ok(sys::fstatfs(&self.dir)?.f_type as u64 & 0xffff_ffff)
    }
}

/// Whether this program may leave the way to a file to the kernel. Snaps may not, and hear so in one of two
/// ways, depending on their age.
fn opens_in_one_step() -> bool {
    static CAN: OnceLock<bool> = OnceLock::new();
    *CAN.get_or_init(|| {
        let flags = OFlags::PATH | OFlags::CLOEXEC;
        let tried = sys::openat2(sys::CWD, "/", flags, Mode::empty(), ResolveFlags::empty());
        !matches!(tried, Err(rustix::io::Errno::NOSYS | rustix::io::Errno::PERM))
    })
}

/// Linux sends this signal when a program wants to write to a file that is being asked about. By default
/// it would end this program.
fn ignore_lease_signals() {
    static ONCE: Once = Once::new();
    // SAFETY: nothing here waits for this signal, and ignoring one runs no code.
    ONCE.call_once(|| unsafe {
        libc::signal(libc::SIGIO, libc::SIG_IGN);
    });
}

/// Whether some program has this file open for writing. `false` as well if Linux does not say, which is
/// the case for files of other people.
pub fn has_writer(file: &fs::File) -> bool {
    let set = |kind: libc::c_int| {
        // SAFETY: the descriptor is open, and this command only takes a number.
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLEASE, kind) }
    };
    if set(libc::F_RDLCK) == 0 {
        set(libc::F_UNLCK);
        return false;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN)
}

/// Tells one mounted disk from another. A folder can also be mounted in another place of the same disk, which
/// `statx` only says since Linux 5.8.
pub fn mount_of(file: &impl AsFd) -> Option<u64> {
    let about = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_fd().as_raw_fd())).ok()?;
    about.lines().find_map(|line| line.strip_prefix("mnt_id:"))?.trim().parse().ok()
}

/// The rights that a new file gets from other programs of this person.
pub fn usual_mode() -> u32 {
    let mask = fs::read_to_string("/proc/self/status").ok().and_then(|status| {
        let line = status.lines().find_map(|line| line.strip_prefix("Umask:"))?;
        u32::from_str_radix(line.trim(), 8).ok()
    });
    0o666 & !mask.unwrap_or(0o022)
}

/// Why a folder cannot be synced where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskProblem {
    Network,
    /// Such as the format of a USB stick.
    Foreign(&'static str),
    Unsuitable,
}

impl fmt::Display for DiskProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network => f.write_str(
                "This folder is on a network drive. Those do not say when a file changes, so it cannot be kept \
                 in sync safely.",
            ),
            Self::Foreign(format) => write!(
                f,
                "This folder is on a disk with the format {format}. It lacks what is needed to replace files \
                 safely. A disk with a Linux format works.",
            ),
            Self::Unsuitable => f.write_str(
                "This disk cannot replace files safely, so the folder cannot be kept in sync there.",
            ),
        }
    }
}

impl std::error::Error for DiskProblem {}

/// Tries in `dir`, which is below `root` and empty, whether the disk can do all that is needed.
pub fn check_disk(root: &Root, dir: &Path) -> anyhow::Result<()> {
    let problem = match root.format()? {
        // NFS, SMB, SMB2, CIFS, AFS (two), Ceph, 9P, Coda.
        0x6969 | 0x517b | 0xfe53_4d42 | 0xff53_4d42 | 0x5346_414f | 0x6b41_4653 | 0x00c3_6400 | 0x0102_1997
        | 0x7375_7245 => Some(DiskProblem::Network),
        // Also the way to many network drives. They forward too little of what programs do to them.
        0x6573_5546 => Some(DiskProblem::Unsuitable),
        0x4d44 => Some(DiskProblem::Foreign("FAT")),
        0x2011_bab0 => Some(DiskProblem::Foreign("exFAT")),
        0x7366_746e | 0x5346_544e => Some(DiskProblem::Foreign("NTFS")),
        _ => None,
    };
    if let Some(problem) = problem {
        return Err(problem.into());
    }
    let (one, other) = (dir.join("one"), dir.join("other"));
    let works = (|| -> io::Result<bool> {
        for (path, text) in [(&one, "1"), (&other, "2")] {
            fs::write(root.path.join(path), text)?;
        }
        let before = (root.look(&one)?, root.look(&other)?);
        root.swap(&one, &other)?;
        let after = (root.look(&one)?, root.look(&other)?);
        let swapped = (before.0.identity, before.1.identity) == (after.1.identity, after.0.identity);
        let tells_apart = before.0.identity != before.1.identity && before.0.identity.born != 0;
        let keeps = root.rename(&one, &other).is_err_and(|err| err.kind() == io::ErrorKind::AlreadyExists);
        Ok(swapped && tells_apart && keeps)
    })();
    for path in [&one, &other] {
        let _ = root.remove_file(path);
    }
    match works {
        Ok(true) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::StorageFull => Err(err.into()),
        _ => Err(DiskProblem::Unsuitable.into()),
    }
}
