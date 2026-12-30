//! Fetches files in the background, beside the folder. The engine puts one in its place once it is
//! complete, on the disk, and has the hash that was stored with it.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::FileExt,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use drive_core::CHUNK_SIZE;
use rustix::fs::{fallocate, futimens, FallocateFlags, Timespec, Timestamps};
use uuid::Uuid;

use super::{
    files::{Look, Root},
    folder::HIDDEN,
};
use crate::vault::{Node, ServerStatus, Unauthorized, Vault};

const AT_ONCE: usize = 6;
/// How soon a file is tried again that did not work, and how long at most that is put off.
const SOON: Duration = Duration::from_secs(10);
const LATER: Duration = Duration::from_secs(60);
const LATEST: Duration = Duration::from_secs(6 * 60 * 60);

/// One version of the contents of one item.
type Key = (Uuid, u64);

fn key(node: &Node) -> Key {
    (node.id, node.content_version())
}

fn incoming_dir() -> PathBuf {
    Path::new(HIDDEN).join("incoming")
}

fn file_name(key: Key) -> String {
    format!("{}-{}", key.0, key.1)
}

pub fn incoming(node: &Node) -> PathBuf {
    path_of(key(node))
}

fn path_of(key: Key) -> PathBuf {
    incoming_dir().join(file_name(key))
}

struct Failure {
    times: u32,
    again: Instant,
    /// For the person, or `None` if it only waits for the connection.
    problem: Option<String>,
}

#[derive(Default)]
struct Inner {
    queue: VecDeque<Node>,
    /// Those that the last run of the engine asked for.
    wanted: HashSet<Key>,
    busy: HashMap<Key, u64>,
    has_large: bool,
    ready: HashMap<Key, Look>,
    failed: HashMap<Key, Failure>,
    paused: bool,
    stopped: bool,
}

/// What is still to come.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Left {
    pub files: usize,
    pub bytes: u64,
}

pub struct Downloads {
    vault: Arc<Vault>,
    root: Root,
    inner: Mutex<Inner>,
    wake: Condvar,
    /// Of the files that are being fetched now.
    done_bytes: AtomicU64,
    /// Some more files are complete, or nothing is left to do.
    news: Box<dyn Fn() + Send + Sync>,
}

#[derive(Debug)]
struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the download was stopped")
    }
}

impl std::error::Error for Stopped {}

impl Downloads {
    pub fn start(vault: Arc<Vault>, root: Root, news: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        let this = Arc::new(Self {
            vault,
            root,
            inner: Mutex::default(),
            wake: Condvar::new(),
            done_bytes: AtomicU64::new(0),
            news: Box::new(news),
        });
        for _ in 0..AT_ONCE {
            let this = this.clone();
            thread::spawn(move || this.work());
        }
        this
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn stop(&self) {
        self.lock().stopped = true;
        self.wake.notify_all();
    }

    pub fn pause(&self, on: bool) {
        self.lock().paused = on;
        self.wake.notify_all();
    }

    /// Try everything again now that did not work before.
    pub fn forget_failures(&self) {
        self.lock().failed.clear();
    }

    /// Everything that the folder still lacks. What was asked for before and is not in here is dropped.
    pub fn want(&self, nodes: Vec<Node>) {
        let mut inner = self.lock();
        let wanted: HashSet<Key> = nodes.iter().map(key).collect();
        inner.ready.retain(|key, _| wanted.contains(key));
        inner.failed.retain(|key, _| wanted.contains(key));
        // Also from before this program was started.
        let useful: HashSet<String> = wanted.iter().chain(inner.busy.keys()).copied().map(file_name).collect();
        let there = self.root.open_dir(&incoming_dir()).and_then(|dir| self.root.list(&dir)).unwrap_or_default();
        for (name, _) in there {
            if !name.to_str().is_some_and(|name| useful.contains(name)) {
                let _ = self.root.remove_file(&incoming_dir().join(name));
            }
        }
        let now = Instant::now();
        let queue = nodes
            .into_iter()
            .filter(|node| {
                let key = key(node);
                !inner.ready.contains_key(&key)
                    && !inner.busy.contains_key(&key)
                    && inner.failed.get(&key).is_none_or(|failure| failure.again <= now)
            })
            .collect();
        inner.queue = queue;
        inner.wanted = wanted;
        drop(inner);
        self.wake.notify_all();
    }

    /// A complete file at [`incoming`], which is no longer looked after here.
    pub fn take_ready(&self, node: &Node) -> Option<Look> {
        self.lock().ready.remove(&key(node))
    }

    pub fn left(&self) -> Left {
        let inner = self.lock();
        let waiting: u64 = inner.queue.iter().map(Node::size).sum();
        let busy: u64 = inner.busy.values().sum();
        Left {
            files: inner.queue.len() + inner.busy.len(),
            bytes: waiting + busy.saturating_sub(self.done_bytes.load(Ordering::Relaxed)),
        }
    }

    /// What could not be fetched, and why.
    pub fn problems(&self) -> Vec<String> {
        let inner = self.lock();
        let mut problems: Vec<String> = inner.failed.values().filter_map(|it| it.problem.clone()).collect();
        problems.sort();
        problems.dedup();
        problems
    }

    /// When something that did not work is due again.
    pub fn next_try(&self) -> Option<Instant> {
        self.lock().failed.values().map(|failure| failure.again).min()
    }

    fn work(&self) {
        while let Some(node) = self.next() {
            let key = key(&node);
            let done = AtomicU64::new(0);
            // Linux can refuse another thread, for one. Then it is tried again, and not waited for in vain.
            let result = catch_unwind(AssertUnwindSafe(|| self.fetch(&node, &done)))
                .unwrap_or_else(|_| Err(io::Error::from(io::ErrorKind::Interrupted).into()));
            let mut inner = self.lock();
            inner.busy.remove(&key);
            self.done_bytes.fetch_sub(done.into_inner(), Ordering::Relaxed);
            if is_large(&node) {
                inner.has_large = false;
            }
            let is_wanted = inner.wanted.contains(&key);
            match result {
                Ok(look) if is_wanted => {
                    inner.failed.remove(&key);
                    inner.ready.insert(key, look);
                }
                Err(err) if is_wanted && !err.is::<Stopped>() => {
                    let times = inner.failed.get(&key).map_or(0, |failure| failure.times) + 1;
                    let (wait, problem) = put_off(&node, &err, times);
                    inner.failed.insert(key, Failure { times, again: Instant::now() + wait, problem });
                }
                Err(_) if is_wanted => inner.queue.push_front(node),
                _ => _ = self.root.remove_file(&path_of(key)),
            }
            let idle = inner.queue.is_empty() && inner.busy.is_empty();
            let enough = !inner.ready.is_empty();
            drop(inner);
            self.wake.notify_all();
            if idle || enough {
                (self.news)();
            }
        }
    }

    /// Small files several at once. Of large ones only one, which already comes in many pieces at once.
    fn next(&self) -> Option<Node> {
        let mut inner = self.lock();
        loop {
            if inner.stopped {
                return None;
            }
            let has_large = inner.has_large;
            let next = inner.queue.iter().position(|node| !has_large || !is_large(node));
            if let Some(at) = next.filter(|_| !inner.paused) {
                let node = inner.queue.remove(at).expect("it was found there");
                inner.has_large |= is_large(&node);
                inner.busy.insert(key(&node), node.size());
                return Some(node);
            }
            inner = self.wake.wait(inner).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn goes_on(&self, key: Key) -> bool {
        let inner = self.lock();
        !inner.stopped && !inner.paused && inner.wanted.contains(&key)
    }

    fn fetch(&self, node: &Node, done: &AtomicU64) -> Result<Look> {
        let path = incoming(node);
        let count = |bytes: u64| {
            done.fetch_add(bytes, Ordering::Relaxed);
            self.done_bytes.fetch_add(bytes, Ordering::Relaxed);
        };
        let mut file = self.root.create_file(&path)?;
        let size = node.size();
        // Go on after what an earlier try has fetched. Whatever was there before, the hash decides.
        let there = file.metadata()?.len().min(size) / CHUNK_SIZE as u64 * CHUNK_SIZE as u64;
        file.set_len(there)?;
        ensure_space(&self.root, size - there)?;
        if size > there {
            // So that a disk that fills up is noticed now and not at the end.
            fallocate(&file, FallocateFlags::KEEP_SIZE, there, size - there)
                .or_else(|err| if err == rustix::io::Errno::OPNOTSUPP { Ok(()) } else { Err(err) })?;
        }
        let mut hasher = blake3::Hasher::new();
        read_into(&mut file, there, &mut hasher, &count)?;
        self.vault.read(node, there..size, |offset, piece| {
            if !self.goes_on(key(node)) {
                bail!(Stopped);
            }
            file.write_all_at(piece, offset)?;
            hasher.update(piece);
            count(piece.len() as u64);
            Ok(())
        })?;
        let whole = file.metadata()?.len() == size;
        if !whole || Some(hasher.finalize().to_hex().as_str()) != node.blake3_hash() {
            // Perhaps only what was there from before is wrong.
            self.root.remove_file(&path)?;
            ensure!(there == 0, io::Error::new(io::ErrorKind::Interrupted, "what was there does not fit"));
            bail!("the contents are not what was stored");
        }
        let saved = Timespec { tv_sec: node.updated_at, tv_nsec: 0 };
        futimens(&file, &Timestamps { last_access: saved, last_modification: saved })?;
        file.sync_all()?;
        Ok(self.root.look_at(&file)?)
    }
}

fn is_large(node: &Node) -> bool {
    node.size() > CHUNK_SIZE as u64
}

fn read_into(file: &mut File, len: u64, hasher: &mut blake3::Hasher, count: &impl Fn(u64)) -> Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let mut buffer = vec![0; 1 << 20];
    let mut left = len;
    while left > 0 {
        let part = buffer.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        file.read_exact(&mut buffer[..part])?;
        hasher.update(&buffer[..part]);
        count(part as u64);
        left -= part as u64;
    }
    Ok(())
}

/// What is left free on a disk of this size.
pub fn reserve(all: u64) -> u64 {
    (all / 50).min(200 << 20)
}

/// Leaves some space for everything else on this disk.
fn ensure_space(root: &Root, bytes: u64) -> Result<()> {
    let (free, all) = root.space().context("could not ask for the free space")?;
    ensure!(
        bytes == 0 || free >= bytes.saturating_add(reserve(all)),
        io::Error::new(io::ErrorKind::StorageFull, "there is not enough space on this computer")
    );
    Ok(())
}

fn put_off(node: &Node, err: &anyhow::Error, times: u32) -> (Duration, Option<String>) {
    let kind = err.chain().find_map(|cause| cause.downcast_ref::<io::Error>()).map(io::Error::kind);
    let no_answer = err.chain().any(|cause| {
        cause.is::<reqwest::Error>()
            || cause.is::<Unauthorized>()
            || cause.downcast_ref::<ServerStatus>().is_some_and(|answer| answer.status >= 500)
    });
    if no_answer || kind == Some(io::ErrorKind::Interrupted) {
        return (SOON, None);
    }
    if matches!(kind, Some(io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded)) {
        return (LATER, Some("There is not enough space on this computer for all files.".into()));
    }
    // Such as a damaged file, which should not be fetched again and again.
    let wait = LATER.saturating_mul(4u32.saturating_pow(times - 1)).min(LATEST);
    (wait, Some(format!("could not add {}: {err:#}", node.name)))
}
