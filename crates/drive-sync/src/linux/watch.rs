//! Notices changes in the folder. It only says that something changed; what it was is found by looking.

use std::{
    io,
    mem::MaybeUninit,
    os::fd::{AsRawFd, OwnedFd},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

use rustix::{
    event::{poll, PollFd, PollFlags, Timespec},
    fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags},
    io::Errno,
};

pub struct Watcher {
    notes: Arc<OwnedFd>,
    /// Linux watches a limited number of folders for each person.
    is_full: AtomicBool,
    stop: Arc<AtomicBool>,
}

impl Watcher {
    pub fn start(changed: impl Fn() + Send + 'static) -> io::Result<Self> {
        let notes = Arc::new(inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?);
        let stop = Arc::new(AtomicBool::new(false));
        let (from, stopped) = (notes.clone(), stop.clone());
        thread::Builder::new().name("watch".into()).spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                if wait_for(&from) {
                    changed();
                    // One look covers many changes in a row.
                    thread::sleep(Duration::from_millis(50));
                }
            }
        })?;
        Ok(Self { notes, is_full: AtomicBool::new(false), stop })
    }

    /// From now on, also for changes in this folder. Asking twice does no harm.
    pub fn add(&self, dir: &OwnedFd) {
        let wanted = WatchFlags::CREATE
            | WatchFlags::CLOSE_WRITE
            | WatchFlags::DELETE
            | WatchFlags::MOVED_FROM
            | WatchFlags::MOVED_TO
            | WatchFlags::DELETE_SELF
            | WatchFlags::MOVE_SELF
            | WatchFlags::ONLYDIR
            | WatchFlags::EXCL_UNLINK;
        // The way to exactly the folder that is open, wherever it has been moved to.
        let path = format!("/proc/self/fd/{}", dir.as_raw_fd());
        match inotify::add_watch(&self.notes, path, wanted) {
            Ok(_) => {}
            Err(Errno::NOSPC | Errno::NOMEM) => self.is_full.store(true, Ordering::Release),
            // It was removed just now, which its parent tells about.
            Err(_) => {}
        }
    }

    /// Whether some folders are not watched, and have to be looked at more often instead.
    pub fn misses_some(&self) -> bool {
        self.is_full.load(Ordering::Acquire)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Whether something happened within a second.
fn wait_for(notes: &OwnedFd) -> bool {
    let second = Timespec { tv_sec: 1, tv_nsec: 0 };
    if !matches!(poll(&mut [PollFd::new(notes, PollFlags::IN)], Some(&second)), Ok(ready) if ready > 0) {
        return false;
    }
    let mut buffer = [MaybeUninit::<u8>::uninit(); 16 * 1024];
    let mut reader = inotify::Reader::new(notes, &mut buffer);
    let mut any = false;
    loop {
        match reader.next() {
            // Also if there were so many that Linux dropped some.
            Ok(event) => any |= !event.events().contains(ReadFlags::IGNORED),
            Err(Errno::INTR) => {}
            Err(_) => return any,
        }
    }
}
