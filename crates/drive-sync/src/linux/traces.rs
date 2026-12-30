//! What the desktop keeps about the files in a folder, in places of its own: what was deleted from it and is in
//! the trash, and small pictures. When somebody signs out, that goes with the folder.
//!
//! Every entry in the trash and every small picture says which file it is of, and only those of the folder are
//! touched.

use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

use rustix::fs::{Mode, OFlags};

use super::files::{mount_of, Kind, Root};

/// Where the desktop keeps things for this person.
pub struct Desktop {
    /// Such as `~/.local/share`.
    pub data: PathBuf,
    /// Such as `~/.cache`.
    pub cache: PathBuf,
}

/// What came of [`Desktop::forget`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Forgotten {
    /// One of the folders itself was in the trash.
    pub was_thrown_away: bool,
    /// Entries of the trash that are still there.
    pub stuck: Vec<PathBuf>,
}

/// Every way to write where a folder is, also if it is gone by now. `real` is where it really was, if the person
/// had put it elsewhere, with a link to it.
pub fn names_of(folder: &Path, real: Option<PathBuf>) -> Vec<PathBuf> {
    let mut names = vec![folder.to_path_buf()];
    let above = || Some(fs::canonicalize(folder.parent()?).ok()?.join(folder.file_name()?));
    names.extend(fs::canonicalize(folder).ok().or_else(above));
    names.extend(real);
    names.sort();
    names.dedup();
    names
}

/// One place where deleted files are.
struct Bin {
    dir: PathBuf,
    /// What the paths in it start from, unless they are whole.
    top: PathBuf,
}

impl Desktop {
    /// Removes the traces of everything in `folders`, for good.
    pub fn forget(&self, folders: &[PathBuf]) -> Forgotten {
        let is_ours = |path: &Path| folders.iter().any(|folder| path.starts_with(folder));
        let mut forgotten = Forgotten::default();
        let mut thrown = HashSet::new();
        for bin in self.bins(folders) {
            for (name, was_at) in bin.entries().into_iter().filter(|(_, was_at)| is_ours(was_at)) {
                match bin.remove(&name) {
                    Ok(()) => {
                        forgotten.was_thrown_away |= folders.contains(&was_at);
                        thrown.insert(name);
                    }
                    Err(_) => forgotten.stuck.push(bin.dir.join("files").join(name)),
                }
            }
            bin.forget_sizes(&thrown);
        }
        self.forget_pictures(|uri| match uri.split_once("://") {
            Some(("file", rest)) => rest.find('/').is_some_and(|start| is_ours(&decoded(&rest[start..]))),
            // Of something in the trash.
            Some(("trash", rest)) => {
                let path = decoded(rest.trim_start_matches('/'));
                path.components().next().is_some_and(|name| thrown.contains(name.as_os_str()))
            }
            _ => false,
        });
        forgotten
    }

    /// The person's own trash, and those at the top of the disks that the folders are on.
    fn bins(&self, folders: &[PathBuf]) -> Vec<Bin> {
        let person = rustix::process::getuid().as_raw();
        let mut bins = vec![Bin { dir: self.data.join("Trash"), top: PathBuf::from("/") }];
        for folder in folders {
            let mut there = folder.ancestors().filter_map(|path| Some((path, fs::metadata(path).ok()?.dev())));
            let Some((first, disk)) = there.next() else { continue };
            let top = there.take_while(|(_, other)| *other == disk).last().map_or(first, |(path, _)| path);
            for dir in [top.join(".Trash").join(person.to_string()), top.join(format!(".Trash-{person}"))] {
                if bins.iter().all(|bin| bin.dir != dir) {
                    bins.push(Bin { dir, top: top.to_path_buf() });
                }
            }
        }
        let is_mine = |bin: &Bin| fs::symlink_metadata(&bin.dir).is_ok_and(|it| it.is_dir() && it.uid() == person);
        bins.retain(is_mine);
        bins
    }

    /// Removes the small pictures of files whose address `is_ours`.
    fn forget_pictures(&self, is_ours: impl Fn(&str) -> bool) {
        let mut next = vec![(self.cache.join("thumbnails"), 0)];
        while let Some((dir, depth)) = next.pop() {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_dir() && depth < 2 {
                    next.push((entry.path(), depth + 1));
                } else if kind.is_file() && picture_of(&entry.path()).is_some_and(|uri| is_ours(&uri)) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
}

impl Bin {
    /// The name that each entry has in here, and where it was before.
    fn entries(&self) -> Vec<(OsString, PathBuf)> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(self.dir.join("info")).into_iter().flatten().flatten() {
            let file = entry.file_name();
            let Some(name) = file.as_bytes().strip_suffix(b".trashinfo").filter(|name| !name.is_empty()) else { continue };
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let Ok(about) = fs::read(entry.path()) else { continue };
            let path = about.split(|byte| *byte == b'\n').find_map(|line| line.strip_prefix(b"Path="));
            let Some(path) = path.map(|path| self.top.join(decoded_bytes(path))) else { continue };
            // One that leads up again could mean anything.
            if path.is_absolute() && path.components().all(|part| part != Component::ParentDir) {
                entries.push((OsStr::from_bytes(name).to_os_string(), path));
            }
        }
        entries
    }

    /// The note about it goes last, so that a next try finds the rest.
    fn remove(&self, name: &OsStr) -> io::Result<()> {
        remove_tree(&Root::open(&self.dir.join("files"))?, Path::new(name))?;
        let mut note = name.to_os_string();
        note.push(".trashinfo");
        fs::remove_file(self.dir.join("info").join(note))
    }

    /// The desktop keeps a list of how large the folders in here are, with their names.
    fn forget_sizes(&self, gone: &HashSet<OsString>) {
        let file = self.dir.join("directorysizes");
        let Ok(before) = fs::read(&file) else { return };
        let is_gone = |line: &[u8]| {
            line.splitn(3, |byte| *byte == b' ').nth(2).is_some_and(|name| gone.contains(&decoded_bytes(name)))
        };
        let lines = before.split_inclusive(|byte| *byte == b'\n');
        let after: Vec<u8> = lines.filter(|line| !is_gone(line.trim_ascii_end())).flatten().copied().collect();
        if after != before {
            let next = self.dir.join("directorysizes.opsdesk-drive");
            let _ = fs::write(&next, after).and_then(|()| fs::rename(&next, file));
        }
    }
}

/// Removes something and all that is in it. Follows no link and enters no other disk.
fn remove_tree(root: &Root, path: &Path) -> io::Result<()> {
    match root.look(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        look => match look?.kind {
            Kind::Dir => {}
            Kind::OtherDisk => return Err(io::Error::from_raw_os_error(libc::EXDEV)),
            _ => return root.remove_file(path),
        },
    }
    let (mut dirs, mut done) = (vec![path.to_path_buf()], 0);
    while let Some(at) = dirs.get(done).cloned() {
        done += 1;
        let this = root.open_at(&at, OFlags::PATH | OFlags::DIRECTORY, Mode::empty())?;
        if mount_of(&this).is_none() || mount_of(&this) != mount_of(&root.dir) {
            return Err(io::Error::from_raw_os_error(libc::EXDEV));
        }
        let mode = root.look_at(&this)?.mode;
        if mode & 0o700 != 0o700 {
            fs::set_permissions(format!("/proc/self/fd/{}", this.as_raw_fd()), fs::Permissions::from_mode(mode | 0o700))?;
        }
        for (name, look) in root.list(&root.open_dir(&at)?)? {
            match look.kind {
                Kind::Dir => dirs.push(at.join(name)),
                Kind::OtherDisk => return Err(io::Error::from_raw_os_error(libc::EXDEV)),
                _ => root.remove_file(&at.join(name))?,
            }
        }
    }
    dirs.iter().rev().try_for_each(|dir| root.remove_dir(dir))
}

/// Which file a small picture is of. That is written in it, before the picture itself.
fn picture_of(file: &Path) -> Option<String> {
    let mut start = Vec::new();
    fs::File::open(file).ok()?.take(64 * 1024).read_to_end(&mut start).ok()?;
    let mut rest = start.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    loop {
        let (length, after) = rest.split_first_chunk::<4>()?;
        let (kind, after) = after.split_first_chunk::<4>()?;
        let (inside, after) = after.split_at_checked(u32::from_be_bytes(*length) as usize)?;
        match kind {
            b"IDAT" | b"IEND" => return None,
            b"tEXt" => {
                if let Some(uri) = inside.strip_prefix(b"Thumb::URI\0") {
                    return String::from_utf8(uri.to_vec()).ok();
                }
            }
            _ => {}
        }
        // Each part ends with a checksum.
        rest = after.get(4..)?;
    }
}

fn decoded(text: &str) -> PathBuf {
    decoded_bytes(text.as_bytes()).into()
}

/// As in a web address: `%20` is a space.
fn decoded_bytes(text: &[u8]) -> OsString {
    let digit = |byte: Option<&u8>| char::from(*byte?).to_digit(16).and_then(|digit| u8::try_from(digit).ok());
    let mut bytes = Vec::with_capacity(text.len());
    let mut at = 0;
    while let Some(byte) = text.get(at) {
        match (byte, digit(text.get(at + 1)), digit(text.get(at + 2))) {
            (b'%', Some(high), Some(low)) => {
                bytes.push(high * 16 + low);
                at += 3;
            }
            _ => {
                bytes.push(*byte);
                at += 1;
            }
        }
    }
    OsString::from_vec(bytes)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::{super::trash::Trash, *};

    fn picture(uri: &str) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, inside) in [("IHDR", vec![0; 13]), ("tEXt", format!("Thumb::URI\0{uri}").into()), ("IDAT", vec![1])] {
            png.extend(u32::try_from(inside.len()).unwrap().to_be_bytes());
            png.extend(kind.as_bytes());
            png.extend(inside);
            png.extend([0; 4]);
        }
        png
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let entries = fs::read_dir(dir).into_iter().flatten().flatten();
        let mut names: Vec<_> = entries.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn only_what_was_in_the_folder_goes() {
        let dir = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(dir.path()).unwrap();
        let desktop = Desktop { data: home.join("share"), cache: home.join("cache") };
        let (drive, other) = (home.join("Ä Drive"), home.join("Ä Drive - other"));
        for folder in [&drive, &other] {
            fs::create_dir_all(folder.join("Work/Old")).unwrap();
            fs::write(folder.join("Work/Old/50% plan.txt"), "plan").unwrap();
            fs::write(folder.join("letter.txt"), "letter").unwrap();
            let root = Root::open(folder).unwrap();
            let trash = Trash::open(&root, &desktop.data).unwrap();
            for name in ["Work", "letter.txt"] {
                trash.throw(&root, Path::new(name)).unwrap();
            }
        }
        let trash = desktop.data.join("Trash");
        // A folder that nothing can be removed from as it is, with a link to something that is not of the drive.
        symlink(&other, trash.join("files/Work/a link")).unwrap();
        fs::write(other.join("mine.txt"), "mine").unwrap();
        fs::set_permissions(trash.join("files/Work/Old"), fs::Permissions::from_mode(0o500)).unwrap();
        // Notes that say nothing, lead up again, or are of something that is not there any more.
        let note = |name: &str, path: &str| {
            fs::write(trash.join(format!("info/{name}.trashinfo")), format!("[Trash Info]\nPath={path}\n")).unwrap();
        };
        fs::write(trash.join("files/up"), "up").unwrap();
        note("up", &format!("{}/x/../../y", drive.display()));
        fs::write(trash.join("files/odd"), "odd").unwrap();
        fs::write(trash.join("info/odd.trashinfo"), "nothing").unwrap();
        note("gone", &format!("{}/gone.txt", drive.display()));
        fs::write(trash.join("directorysizes"), "9 1 Work\n9 1 Work.2\n9 1 Else%20where\n").unwrap();

        let pictures = desktop.cache.join("thumbnails");
        for size in ["normal", "fail/some-app"] {
            fs::create_dir_all(pictures.join(size)).unwrap();
        }
        let uri = |folder: &Path, name: &str| format!("file://{}/{name}", folder.display()).replace("Ä D", "%C3%84%20D");
        for (file, uri) in [
            ("normal/1.png", uri(&drive, "a%20photo.jpg")),
            ("fail/some-app/2.png", uri(&drive, "Work/b.pdf")),
            ("normal/3.png", "trash:///letter.txt".into()),
            ("normal/4.png", uri(&other, "a%20photo.jpg")),
            ("normal/5.png", "trash:///letter.2.txt".into()),
        ] {
            fs::write(pictures.join(file), picture(&uri)).unwrap();
        }
        fs::write(pictures.join("normal/6.png"), "no picture").unwrap();

        let names = names_of(&drive, None);
        assert_eq!(desktop.forget(&names), Forgotten::default());
        assert_eq!(names_in(&trash.join("files")), ["Work.2", "letter.2.txt", "odd", "up"]);
        let left = ["Work.2.trashinfo", "letter.2.txt.trashinfo", "odd.trashinfo", "up.trashinfo"];
        assert_eq!(names_in(&trash.join("info")), left);
        assert_eq!(fs::read_to_string(trash.join("directorysizes")).unwrap(), "9 1 Work.2\n9 1 Else%20where\n");
        assert_eq!(fs::read_to_string(trash.join("files/Work.2/Old/50% plan.txt")).unwrap(), "plan");
        assert_eq!(fs::read_to_string(other.join("mine.txt")).unwrap(), "mine");
        assert_eq!(names_in(&pictures.join("normal")), ["4.png", "5.png", "6.png"]);
        assert!(names_in(&pictures.join("fail/some-app")).is_empty());

        // The folder itself, thrown away by hand, and once more when nothing is left.
        let above = Root::open(&home).unwrap();
        Trash::open(&above, &desktop.data).unwrap().throw(&above, Path::new("Ä Drive")).unwrap();
        assert!(desktop.forget(&names).was_thrown_away);
        assert_eq!(desktop.forget(&names), Forgotten::default());
        assert_eq!(names_in(&trash.join("files")).len(), 4);
        // Without any trash or pictures.
        let nothing = Desktop { data: home.join("no"), cache: home.join("where") };
        assert_eq!(nothing.forget(&names), Forgotten::default());
    }

    #[test]
    fn a_folder_is_known_by_all_its_names() {
        let dir = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(home.join("real home")).unwrap();
        symlink("real home", home.join("home")).unwrap();
        let folder = home.join("home/Drive");
        // Also when it is gone.
        assert_eq!(names_of(&folder, None), [folder.clone(), home.join("real home/Drive")]);
        fs::create_dir(home.join("elsewhere")).unwrap();
        symlink(home.join("elsewhere"), &folder).unwrap();
        assert_eq!(names_of(&folder, None), [home.join("elsewhere"), folder.clone()]);
        fs::remove_file(&folder).unwrap();
        assert!(names_of(&folder, Some(home.join("elsewhere"))).contains(&home.join("elsewhere")));
    }
}
