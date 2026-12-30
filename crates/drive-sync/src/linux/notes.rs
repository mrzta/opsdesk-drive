//! What this computer knows about each synced item: which stored one it is, and what it looked like
//! when both were the same.
//!
//! Kept beside the folder and not in it, because many programs save by putting a new file in the place
//! of the old one, and anything attached to the old one goes with it. Nothing is lost if the notes are:
//! then items are matched by name and contents again.
//!
//! The file only grows, line by line, and is written afresh now and then. Each line carries a checksum, so
//! half a line after a power cut is noticed and left out.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::files::{Identity, Look};
use crate::engine::{Stamp, Tag};

const FORMAT: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(rename = "f")]
    pub path: PathBuf,
    #[serde(rename = "d", default, skip_serializing_if = "std::ops::Not::not")]
    pub is_dir: bool,
    #[serde(flatten)]
    pub identity: Identity,
    #[serde(rename = "t")]
    pub tag: Tag,
    /// Size, time of the last change to the contents, and to anything. Of no use for a folder.
    #[serde(rename = "s")]
    pub was: (u64, u64, u64),
    /// Of the contents at that time.
    #[serde(rename = "h", default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// A program had it open for writing when it was read. One that writes through memory can change it
    /// again without its times showing that, so it is compared once more when the program is done.
    #[serde(rename = "o", default, skip_serializing_if = "std::ops::Not::not")]
    pub was_open: bool,
}

impl Record {
    pub fn new(path: &Path, look: &Look, tag: &Tag, hash: Option<String>) -> Self {
        let mut new = Self {
            path: path.to_path_buf(),
            is_dir: look.kind == super::files::Kind::Dir,
            identity: look.identity,
            tag: tag.clone(),
            was: (0, 0, 0),
            hash,
            was_open: false,
        };
        if !new.is_dir {
            new.set_stamp(look.stamp);
        }
        new
    }

    pub fn stamp(&self) -> Stamp {
        let (size, modified, writes) = self.was;
        Stamp { size, modified, writes }
    }

    pub fn set_stamp(&mut self, stamp: Stamp) {
        self.was = (stamp.size, stamp.modified, stamp.writes);
    }
}

#[derive(Serialize, Deserialize)]
enum Line {
    #[serde(rename = "start")]
    Start {
        format: u32,
        /// The folder that this is about.
        root: Identity,
    },
    #[serde(rename = "set")]
    Set(Box<Record>),
    #[serde(rename = "gone")]
    Gone(PathBuf),
}

pub struct Notes {
    file: PathBuf,
    root: Identity,
    out: File,
    /// How much of the file is known to be whole.
    len: u64,
    lines: usize,
    by_path: HashMap<PathBuf, Record>,
    by_id: HashMap<Uuid, PathBuf>,
    /// Not written yet.
    waiting: Vec<u8>,
}

fn sum(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex()[..16].to_string()
}

fn add_line(to: &mut Vec<u8>, line: &Line) {
    let text = serde_json::to_string(line).expect("paths in the notes are text");
    to.extend_from_slice(format!("{} {text}\n", sum(&text)).as_bytes());
}

fn open(path: &Path, fresh: bool) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(fresh).mode(0o600).open(path)
}

impl Notes {
    /// Those about another folder, such as one from before the disk was changed, are of no use.
    pub fn open(file: &Path, root: Identity) -> Result<Self> {
        let bytes = match fs::read(file) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err).context("could not read the notes about the folder"),
        };
        let mut notes = Self {
            file: file.to_path_buf(),
            root,
            out: open(file, false)?,
            len: 0,
            lines: 0,
            by_path: HashMap::new(),
            by_id: HashMap::new(),
            waiting: Vec::new(),
        };
        let mut lines = bytes.split_inclusive(|byte| *byte == b'\n').map(|line| {
            let (check, text) = std::str::from_utf8(line).ok()?.strip_suffix('\n')?.split_once(' ')?;
            (sum(text) == check).then(|| serde_json::from_str::<Line>(text).ok())?
        });
        let ours = matches!(lines.next(), Some(Some(Line::Start { format: FORMAT, root: of })) if of == root);
        let mut whole = ours;
        if ours {
            for line in lines {
                notes.lines += 1;
                match line {
                    Some(Line::Set(record)) => notes.insert(*record),
                    Some(Line::Gone(path)) => drop(notes.take(&path)),
                    Some(Line::Start { .. }) | None => whole = false,
                }
            }
        }
        if whole {
            notes.len = bytes.len() as u64;
        } else {
            notes.rewrite()?;
        }
        Ok(notes)
    }

    fn insert(&mut self, record: Record) {
        // An item is in one place only.
        if let Some(old) = self.by_id.insert(record.tag.id, record.path.clone())
            && old != record.path
        {
            self.by_path.remove(&old);
        }
        if let Some(old) = self.by_path.insert(record.path.clone(), record.clone())
            && old.tag.id != record.tag.id
        {
            self.by_id.remove(&old.tag.id);
        }
    }

    fn take(&mut self, path: &Path) -> Option<Record> {
        let old = self.by_path.remove(path)?;
        self.by_id.remove(&old.tag.id);
        Some(old)
    }

    pub fn get(&self, path: &Path) -> Option<&Record> {
        self.by_path.get(path)
    }

    pub fn path_of(&self, id: Uuid) -> Option<&Path> {
        self.by_id.get(&id).map(PathBuf::as_path)
    }

    pub fn all(&self) -> impl Iterator<Item = &Record> {
        self.by_path.values()
    }

    pub fn set(&mut self, record: Record) {
        let moved = self.by_id.get(&record.tag.id).filter(|old| **old != record.path).cloned();
        if let Some(old) = moved {
            self.forget(&old);
        }
        add_line(&mut self.waiting, &Line::Set(Box::new(record.clone())));
        self.lines += 1;
        self.insert(record);
    }

    pub fn forget(&mut self, path: &Path) -> Option<Record> {
        let old = self.take(path)?;
        add_line(&mut self.waiting, &Line::Gone(path.to_path_buf()));
        self.lines += 1;
        Some(old)
    }

    /// Forgets a folder and everything in it, and returns what was known.
    pub fn take_tree(&mut self, top: &Path) -> Vec<Record> {
        let inside: Vec<PathBuf> = self.by_path.keys().filter(|path| path.starts_with(top)).cloned().collect();
        inside.iter().filter_map(|path| self.forget(path)).collect()
    }

    /// A folder was renamed, with everything in it.
    pub fn move_tree(&mut self, from: &Path, to: &Path) {
        for mut record in self.take_tree(from) {
            let rest = record.path.strip_prefix(from).expect("it was inside").to_path_buf();
            record.path = if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) };
            self.set(record);
        }
    }

    /// Whatever these say about the folder has to be on its disk already. After a power cut, notes that
    /// know less than the folder do no harm, but the other way round they could take an old file for an
    /// edited one.
    pub fn save(&mut self) -> Result<()> {
        if self.lines > 4096 && self.lines > 3 * self.by_path.len() {
            return self.rewrite();
        }
        if self.waiting.is_empty() {
            return Ok(());
        }
        let written = (|| {
            self.out.seek(SeekFrom::Start(self.len))?;
            self.out.write_all(&self.waiting)?;
            self.out.sync_data()
        })();
        if let Err(err) = written {
            // Such as on a full disk. The next try starts at the same place.
            let _ = self.out.set_len(self.len);
            return Err(err).context("could not save the notes about the folder");
        }
        self.len += self.waiting.len() as u64;
        self.waiting.clear();
        Ok(())
    }

    fn rewrite(&mut self) -> Result<()> {
        let mut all = Vec::new();
        add_line(&mut all, &Line::Start { format: FORMAT, root: self.root });
        for record in self.by_path.values() {
            add_line(&mut all, &Line::Set(Box::new(record.clone())));
        }
        let new = self.file.with_extension("new");
        let result = (|| {
            let mut out = open(&new, true)?;
            out.write_all(&all)?;
            out.sync_all()?;
            fs::rename(&new, &self.file)?;
            File::open(self.file.parent().unwrap_or(Path::new("/")))?.sync_all()?;
            std::io::Result::Ok(out)
        })();
        self.out = result.context("could not save the notes about the folder")?;
        self.len = all.len() as u64;
        self.lines = self.by_path.len();
        self.waiting.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: Identity = Identity { inode: 1, born: 2 };

    fn record(path: &str, id: u128, version: u64) -> Record {
        Record {
            path: path.into(),
            is_dir: !path.contains('.'),
            identity: Identity { inode: id as u64, born: 7 },
            tag: Tag {
                id: Uuid::from_u128(id),
                version,
                content_version: version,
                parent: None,
                name: path.rsplit('/').next().unwrap().into(),
            },
            was: (3, 4, 5),
            hash: Some("abc".into()),
            was_open: false,
        }
    }

    fn paths(notes: &Notes) -> Vec<String> {
        let mut paths: Vec<_> = notes.all().map(|r| r.path.display().to_string()).collect();
        paths.sort();
        paths
    }

    #[test]
    fn what_was_saved_is_there_again() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes");
        let mut notes = Notes::open(&file, ROOT).unwrap();
        for new in [record("A", 1, 1), record("A/b.txt", 2, 1), record("ü\n.txt", 3, 1)] {
            notes.set(new);
        }
        notes.save().unwrap();
        notes.move_tree(Path::new("A"), Path::new("C"));
        notes.set(record("C/b.txt", 2, 9));
        notes.forget(Path::new("ü\n.txt"));
        notes.save().unwrap();
        notes.set(record("not saved.txt", 4, 1));
        drop(notes);

        let notes = Notes::open(&file, ROOT).unwrap();
        assert_eq!(paths(&notes), ["C", "C/b.txt"]);
        assert_eq!(notes.get(Path::new("C/b.txt")), Some(&record("C/b.txt", 2, 9)));
        assert_eq!(notes.path_of(Uuid::from_u128(2)), Some(Path::new("C/b.txt")));
        assert_eq!(notes.path_of(Uuid::from_u128(3)), None);
        drop(notes);
        // About another folder.
        let other = Identity { inode: 9, born: 9 };
        assert!(paths(&Notes::open(&file, other).unwrap()).is_empty());
    }

    #[test]
    fn an_item_is_in_one_place_and_a_place_has_one_item() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes");
        let mut notes = Notes::open(&file, ROOT).unwrap();
        notes.set(record("a.txt", 1, 1));
        notes.set(record("b.txt", 1, 2));
        assert_eq!(paths(&notes), ["b.txt"]);
        notes.set(record("b.txt", 2, 1));
        assert_eq!(notes.path_of(Uuid::from_u128(1)), None);
        notes.save().unwrap();
        let again = Notes::open(&file, ROOT).unwrap();
        assert_eq!((paths(&again), again.by_id.len()), (vec!["b.txt".to_string()], 1));
    }

    #[test]
    fn damage_costs_only_the_damaged_lines() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes");
        let mut notes = Notes::open(&file, ROOT).unwrap();
        for id in 1..=20 {
            notes.set(record(&format!("{id}.txt"), id, 1));
        }
        notes.save().unwrap();
        drop(notes);
        let good = fs::read(&file).unwrap();
        // Cut off anywhere, as by a power cut.
        for cut in (0..good.len()).step_by(37) {
            fs::write(&file, &good[..cut]).unwrap();
            let whole = good[..cut].iter().filter(|byte| **byte == b'\n').count();
            let mut notes = Notes::open(&file, ROOT).unwrap();
            assert_eq!(paths(&notes).len(), whole.saturating_sub(1), "{cut}");
            notes.set(record("new.txt", 99, 1));
            notes.save().unwrap();
            drop(notes);
            assert!(Notes::open(&file, ROOT).unwrap().get(Path::new("new.txt")).is_some());
        }
        // Damaged anywhere.
        for at in (80..good.len()).step_by(101) {
            let mut bad = good.clone();
            bad[at] ^= 1;
            fs::write(&file, &bad).unwrap();
            assert!(paths(&Notes::open(&file, ROOT).unwrap()).len() >= 18, "{at}");
        }
        fs::write(&file, vec![0; 5000]).unwrap();
        assert!(paths(&Notes::open(&file, ROOT).unwrap()).is_empty());
    }

    #[test]
    fn the_file_does_not_grow_for_ever() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes");
        let mut notes = Notes::open(&file, ROOT).unwrap();
        for round in 0..10_000 {
            notes.set(record("a.txt", 1, round));
            if round % 100 == 0 {
                notes.save().unwrap();
            }
        }
        notes.save().unwrap();
        assert!(fs::metadata(&file).unwrap().len() < 2_000_000);
        drop(notes);
        assert_eq!(Notes::open(&file, ROOT).unwrap().get(Path::new("a.txt")).unwrap().tag.version, 9999);
    }
}
