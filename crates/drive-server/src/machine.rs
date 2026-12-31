//! What the machine of a copy of the server is good at.
//!
//! Rented machines are never all alike: some have hard disks, others NVMe, some have one processor and
//! others many. So each copy tries its machine out when it starts, which takes a few seconds. The strongest
//! one gets the work in the background, and the owner sees the results.

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{health::Machine, usage::disk};

const MIB: usize = 1 << 20;
const GIB: u64 = 1 << 30;
/// Large enough that a hard disk has to move its arm, and small enough for any disk.
const FILE: usize = 128 * MIB;
/// For each part of the test, however slow the disk is.
const AT_MOST: Duration = Duration::from_millis(1500);
/// Only tried on a disk with far more room than the test takes.
const ROOM: u64 = 4 * FILE as u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disk {
    /// As a hard disk.
    Slow,
    /// As an ordinary SSD, or a disk over the network.
    Medium,
    /// As NVMe.
    Fast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    Small,
    Medium,
    Strong,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tested {
    pub strength: Strength,
    /// `None` where it could not be tried, as on a disk that is nearly full.
    pub disk: Option<Disk>,
    /// How long a small file takes until it is safe.
    pub disk_sync_ms: Option<f64>,
    pub disk_write_mb_s: Option<f64>,
    pub disk_read_mb_s: Option<f64>,
    /// How much all processors together can hash.
    pub processor_mb_s: f64,
    pub tested_at: i64,
}

impl Tested {
    /// To compare machines with. Only clear differences count, so that the numbers of two that are alike,
    /// which are never the same, do not make them take turns.
    pub fn rank(&self) -> i16 {
        self.strength as i16 * 10 + self.disk.map_or(1, |disk| disk as i16)
    }
}

pub(crate) fn processors() -> u64 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u64)
}

/// How many connections to the database a machine like this one is worth, for the admin's drive and once
/// more for those of everybody else.
pub fn connections() -> u32 {
    u32::try_from(4 + 2 * processors()).unwrap_or(u32::MAX).clamp(6, 12)
}

/// Tries out the machine, with the disk that `dir` is on if the server keeps files there. Blocks for some
/// seconds.
pub fn try_out(dir: Option<&Path>, memory: Option<u64>) -> Tested {
    let on_disk = dir.and_then(|dir| {
        try_disk(dir)
            .inspect_err(|err| tracing::warn!(error = %err, "the disk could not be tried out"))
            .unwrap_or_default()
    });
    let kind = on_disk.as_ref().map(|found| kind_of(found.sync_ms, found.seek_ms));
    Tested {
        strength: strength(processors(), memory, kind),
        disk: kind,
        disk_sync_ms: on_disk.as_ref().map(|found| found.sync_ms),
        disk_write_mb_s: on_disk.as_ref().map(|found| found.write_mb_s),
        disk_read_mb_s: on_disk.as_ref().map(|found| found.read_mb_s),
        processor_mb_s: try_processors(),
        tested_at: chrono::Utc::now().timestamp_millis(),
    }
}

/// The same for a machine where the server does not run, or not yet.
pub fn try_out_this_one(dir: Option<&Path>) -> Tested {
    try_out(dir, Machine::look().memory_total)
}

struct OnDisk {
    sync_ms: f64,
    seek_ms: f64,
    write_mb_s: f64,
    read_mb_s: f64,
}

/// The arm of a hard disk takes milliseconds to get anywhere. How quickly a file is safe says less about the
/// disk itself, as some promise that before it is true, but it is what storing files waits for.
fn kind_of(sync_ms: f64, seek_ms: f64) -> Disk {
    if seek_ms > 2.0 || sync_ms > 15.0 {
        Disk::Slow
    } else if seek_ms < 0.3 && sync_ms < 2.0 {
        Disk::Fast
    } else {
        Disk::Medium
    }
}

fn strength(processors: u64, memory: Option<u64>, disk: Option<Disk>) -> Strength {
    // What is sold as 4 or 8 GB says a little less.
    let memory = memory.unwrap_or(4 * GIB);
    if processors < 2 || memory < 3 * GIB {
        Strength::Small
    } else if processors >= 4 && memory >= 7 * GIB && disk != Some(Disk::Slow) {
        Strength::Strong
    } else {
        Strength::Medium
    }
}

fn mb_s(bytes: usize, took: Duration) -> f64 {
    bytes as f64 / 1e6 / took.as_secs_f64().max(1e-6)
}

fn middle(mut all: Vec<Duration>) -> f64 {
    all.sort_unstable();
    all.get(all.len() / 2).map_or(0.0, |took| took.as_secs_f64() * 1000.0)
}

/// Deleted whatever happens.
struct Scratch<'a>(&'a Path);

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

fn try_disk(dir: &Path) -> io::Result<Option<OnDisk>> {
    std::fs::create_dir_all(dir)?;
    let (free, total) = disk(dir)?;
    if total > 0 && (free < ROOM || free < total / 20) {
        return Ok(None);
    }
    let path = dir.join(format!("{}.tmp", Uuid::new_v4().simple()));
    let _scratch = Scratch(&path);
    let mut file = OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
    // Some disks and file systems make little of zeros.
    let mut block = vec![0u8; MIB];
    blake3::Hasher::new().finalize_xof().fill(&mut block);

    let sync_ms = timed(30, |_| {
        file.write_all(&block[..4096])?;
        file.sync_data()
    })?;

    file.seek(SeekFrom::Start(0))?;
    let (started, mut written) = (Instant::now(), 0);
    while written < FILE && started.elapsed() < AT_MOST {
        file.write_all(&block)?;
        written += MIB;
    }
    file.sync_data()?;
    let write_mb_s = mb_s(written, started.elapsed());

    forget(&file);
    let places = (written / 4096) as u128;
    let mut page = [0u8; 4096];
    let seek_ms = timed(60, |_| {
        let anywhere = Uuid::new_v4().as_u128() % places;
        file.seek(SeekFrom::Start(anywhere as u64 * 4096))?;
        file.read_exact(&mut page)
    })?;

    forget(&file);
    file.seek(SeekFrom::Start(0))?;
    let (started, mut read) = (Instant::now(), 0);
    while read < written && started.elapsed() < AT_MOST {
        file.read_exact(&mut block)?;
        read += MIB;
    }
    let read_mb_s = mb_s(read, started.elapsed());
    Ok(Some(OnDisk { sync_ms, seek_ms, write_mb_s, read_mb_s }))
}

/// How long one of them takes, in the middle.
fn timed(times: usize, mut step: impl FnMut(usize) -> io::Result<()>) -> io::Result<f64> {
    let (started, mut all) = (Instant::now(), Vec::with_capacity(times));
    for n in 0..times {
        let before = Instant::now();
        step(n)?;
        all.push(before.elapsed());
        if started.elapsed() > AT_MOST {
            break;
        }
    }
    Ok(middle(all))
}

/// Reading should ask the disk, and not the memory that still has what was just written.
#[cfg(target_os = "linux")]
fn forget(file: &File) {
    let _ = rustix::fs::fadvise(file, 0, None, rustix::fs::Advice::DontNeed);
}

/// The server only runs elsewhere for tests.
#[cfg(not(target_os = "linux"))]
fn forget(_: &File) {}

fn try_processors() -> f64 {
    const LONG: Duration = Duration::from_millis(250);
    let started = Instant::now();
    let hashed: usize = std::thread::scope(|scope| {
        let all: Vec<_> = (0..processors())
            .map(|n| {
                scope.spawn(move || {
                    let block = vec![n as u8; MIB / 4];
                    let mut hashed = 0;
                    while started.elapsed() < LONG {
                        std::hint::black_box(blake3::hash(&block));
                        hashed += block.len();
                    }
                    hashed
                })
            })
            .collect();
        all.into_iter().filter_map(|thread| thread.join().ok()).sum()
    });
    mb_s(hashed, started.elapsed())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disks_are_told_apart() {
        // What such disks take: until a small file is safe, and to get to another place.
        for (what, sync_ms, seek_ms, kind) in [
            ("NVMe", 0.05, 0.09, Disk::Fast),
            ("NVMe without a battery", 1.2, 0.09, Disk::Fast),
            ("SATA SSD", 2.5, 0.2, Disk::Medium),
            ("disk over the network", 1.5, 0.9, Disk::Medium),
            ("hard disk", 25.0, 6.0, Disk::Slow),
            ("hard disk that promises too much", 0.2, 5.0, Disk::Slow),
        ] {
            assert_eq!(kind_of(sync_ms, seek_ms), kind, "{what}");
        }
    }

    #[test]
    fn machines_are_ranked() {
        use {Disk::*, Strength::*};
        assert_eq!(strength(1, Some(2 * GIB), Some(Fast)), Small);
        assert_eq!(strength(8, Some(2 * GIB), Some(Fast)), Small);
        assert_eq!(strength(2, Some(4 * GIB), Some(Fast)), Strength::Medium);
        assert_eq!(strength(8, Some(16 * GIB), Some(Slow)), Strength::Medium);
        assert_eq!(strength(4, Some(8 * GIB - GIB / 4), Some(Fast)), Strong);
        assert_eq!(strength(4, None, None), Strength::Medium);

        let rank = |strength, disk| {
            Tested {
                strength,
                disk,
                disk_sync_ms: None,
                disk_write_mb_s: None,
                disk_read_mb_s: None,
                processor_mb_s: 1.0,
                tested_at: 0,
            }
            .rank()
        };
        let ranks = [
            rank(Small, Some(Slow)),
            rank(Small, Some(Fast)),
            rank(Strength::Medium, Some(Slow)),
            rank(Strength::Medium, None),
            rank(Strong, Some(Disk::Medium)),
            rank(Strong, Some(Fast)),
        ];
        assert!(ranks.is_sorted_by(|a, b| a < b), "{ranks:?}");
    }

    #[test]
    fn trying_out_leaves_nothing_behind() {
        let dir = std::env::temp_dir().join(format!("opsdesk-machine-{}", Uuid::new_v4()));
        let started = Instant::now();
        let tested = try_out(Some(&dir), Some(8 * GIB));
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
        assert!(tested.processor_mb_s > 1.0, "{tested:?}");
        assert!(tested.disk.is_none() || tested.disk_write_mb_s.unwrap() > 0.0, "{tested:?}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
