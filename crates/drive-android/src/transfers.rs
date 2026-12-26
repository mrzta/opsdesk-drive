//! In-memory transfer queue with one upload and one download worker.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
};

use drive_ffi::{
    DriveClient, DriveError, TransferProgress,
};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{platform, session, App, TransferRow, Transfers};

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Queued,
    Active,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone)]
enum Job {
    Upload { path: PathBuf, name: String, parent: Option<String> },
    Download { node_id: String, dest: PathBuf },
}

impl Job {
    fn lane(&self) -> usize {
        match self {
            Job::Upload { .. } => 0,
            Job::Download { .. } => 1,
        }
    }

    fn name(&self) -> String {
        match self {
            Job::Upload { name, .. } => name.clone(),
            Job::Download { dest, .. } => {
                dest.file_name().unwrap_or_default().to_string_lossy().into_owned()
            }
        }
    }
}

struct Item {
    id: i32,
    job: Job,
    drive: Arc<DriveClient>,
    state: State,
    done: u64,
    total: u64,
    error: String,
    cancel: Arc<AtomicBool>,
    staging: Option<PathBuf>,
}

impl Item {
    fn percent(&self) -> u64 {
        match (self.state, self.total) {
            (State::Done, _) => 100,
            (_, 0) => 0,
            (_, total) => (self.done.min(total) as u128 * 100 / total as u128) as u64,
        }
    }
}

struct Work {
    id: i32,
    job: Job,
    drive: Arc<DriveClient>,
    cancel: Arc<AtomicBool>,
}

struct Queue {
    items: Vec<Item>,
    next_id: i32,
    busy: [bool; 2],
}

impl Queue {
    const fn new() -> Self {
        Self { items: Vec::new(), next_id: 0, busy: [false; 2] }
    }

    fn push(&mut self, job: Job, drive: Arc<DriveClient>, total: u64, staging: Option<PathBuf>) {
        self.next_id += 1;
        self.items.push(Item {
            id: self.next_id,
            job,
            drive,
            state: State::Queued,
            done: 0,
            total,
            error: String::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            staging,
        });
    }

    fn item(&mut self, id: i32) -> Option<&mut Item> {
        self.items.iter_mut().find(|item| item.id == id)
    }

    fn take_next(&mut self, lane: usize) -> Option<Work> {
        let next = self.items.iter_mut().find(|item| {
            item.state == State::Queued && item.job.lane() == lane
        });
        let Some(item) = next else {
            self.busy[lane] = false;
            return None;
        };
        item.state = State::Active;
        Some(Work {
            id: item.id,
            job: item.job.clone(),
            drive: item.drive.clone(),
            cancel: item.cancel.clone(),
        })
    }

    fn finish(&mut self, id: i32, result: &Result<(), DriveError>) {
        let Some(item) = self.item(id) else { return };
        item.state = match result {
            Ok(()) => State::Done,
            Err(_) if item.cancel.load(Ordering::SeqCst) => State::Cancelled,
            Err(error) => {
                item.error = error.to_string();
                State::Failed
            }
        };
    }

    fn cancel(&mut self, id: i32) {
        let Some(item) = self.item(id) else { return };
        if matches!(item.state, State::Queued | State::Active) {
            item.cancel.store(true, Ordering::SeqCst);
        }
        if item.state == State::Queued {
            item.state = State::Cancelled;
        }
    }

    fn retry(&mut self, id: i32) -> Option<usize> {
        let item = self.item(id)?;
        if !matches!(item.state, State::Failed | State::Cancelled) {
            return None;
        }
        item.state = State::Queued;
        item.done = 0;
        item.error.clear();
        item.cancel = Arc::new(AtomicBool::new(false));
        Some(item.job.lane())
    }

    fn clear_finished(&mut self) {
        self.items.retain(|item| {
            let keep = matches!(item.state, State::Queued | State::Active);
            let downloaded = item.state == State::Done && matches!(item.job, Job::Download { .. });
            if !keep && !downloaded
                && let Some(dir) = &item.staging {
                    let _ = fs::remove_dir_all(dir);
                }
            keep || downloaded
        });
    }

    fn notice(&self) -> String {
        let mut pending = self.items.iter().filter(|item| {
            matches!(item.state, State::Queued | State::Active)
        });
        let Some(first) = pending.next() else { return String::new() };
        let verb = if first.job.lane() == 0 { "Uploading" } else { "Downloading" };
        match pending.count() {
            0 => format!("{verb} a file: {}%", first.percent()),
            more => format!("{verb} a file: {}% ({more} more)", first.percent()),
        }
    }

    fn rows(&self) -> Vec<TransferRow> {
        self.items.iter().map(|item| {
            let stopping = item.cancel.load(Ordering::SeqCst);
            let detail = match item.state {
                State::Queued => "Waiting".into(),
                State::Active if stopping => "Cancelling...".into(),
                State::Active => format!(
                    "{} {}%",
                    if item.job.lane() == 0 { "Uploading" } else { "Downloading" },
                    item.percent()
                ).into(),
                State::Done => if item.job.lane() == 0 { "Uploaded" } else { "Downloaded" }.into(),
                State::Failed => format!("Failed: {}", item.error).into(),
                State::Cancelled => "Cancelled".into(),
            };
            TransferRow {
                id: item.id,
                name: item.job.name().into(),
                detail,
                progress: item.percent() as f32 / 100.0,
                can_cancel: matches!(item.state, State::Queued | State::Active) && !stopping,
                can_retry: matches!(item.state, State::Failed | State::Cancelled),
            }
        }).collect()
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static APP: OnceLock<slint::Weak<App>> = OnceLock::new();
static NOTICE: Mutex<String> = Mutex::new(String::new());

fn queue() -> std::sync::MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap()
}

fn root() -> PathBuf {
    session::cache_dir().join("opsdesk-transfers")
}

fn new_dir() -> PathBuf {
    root().join(uuid::Uuid::new_v4().to_string())
}

pub(crate) fn init(app: &App) {
    let _ = APP.set(app.as_weak());
    let screen = app.global::<Transfers>();
    screen.on_cancel(|id| {
        queue().cancel(id);
        publish();
    });
    screen.on_retry(|id| {
        if let Some(lane) = queue().retry(id) {
            start(lane);
        }
    });
    screen.on_clear_finished(|| {
        queue().clear_finished();
        publish();
    });
}

pub(crate) fn upload(drive: Arc<DriveClient>, path: String, parent: Option<String>) {
    let mut path = PathBuf::from(path);
    let mut staging = None;
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if cfg!(target_os = "android") {
        let dir = new_dir();
        let moved = dir.join(session::safe_name(&name));
        if fs::create_dir_all(&dir).is_ok() && fs::rename(&path, &moved).is_ok() {
            path = moved;
            staging = Some(dir);
        }
    }
    let total = fs::metadata(&path).map(|metadata| metadata.len()).unwrap_or(0);
    queue().push(Job::Upload { path, name, parent }, drive, total, staging);
    start(0);
}

pub(crate) fn download(drive: Arc<DriveClient>, node_id: String, name: &str, size: u64) {
    let dir = new_dir();
    let dest = dir.join(session::safe_name(name));
    queue().push(Job::Download { node_id, dest }, drive, size, Some(dir));
    start(1);
}

pub(crate) fn cancel_all() {
    {
        let mut queue = queue();
        for item in &queue.items {
            item.cancel.store(true, Ordering::SeqCst);
        }
        queue.items.clear();
    }
    let _ = fs::remove_dir_all(root());
    publish();
}

fn start(lane: usize) {
    let spawn = {
        let mut queue = queue();
        if queue.busy[lane] { false } else { queue.busy[lane] = true; true }
    };
    publish();
    if spawn {
        std::thread::spawn(move || {
            loop {
                let next = queue().take_next(lane);
                let Some(work) = next else { break };
                publish();
                run(work);
                publish();
            }
        });
    }
}

struct Reporter {
    id: i32,
    cancel: Arc<AtomicBool>,
}

impl TransferProgress for Reporter {
    fn on_progress(&self, done: u64, total: u64) -> bool {
        let changed = queue().item(self.id).is_some_and(|item| {
            let before = item.percent();
            item.done = done;
            item.total = total;
            item.percent() != before
        });
        if changed { publish(); }
        !self.cancel.load(Ordering::SeqCst)
    }
}

fn run(work: Work) {
    let progress: Arc<dyn TransferProgress> =
        Arc::new(Reporter { id: work.id, cancel: work.cancel.clone() });
    let result = match &work.job {
        Job::Upload { path, name, parent } => send(&work.drive, path, name, parent.clone(), progress),
        Job::Download { node_id, dest } => work.drive.download_file_with_progress(
            node_id.clone(),
            dest.to_string_lossy().into_owned(),
            Some(progress),
        ),
    };
    let exists = {
        let mut queue = queue();
        queue.finish(work.id, &result);
        queue.item(work.id).is_some()
    };
    if !exists { return; }
    if let Some(app) = APP.get() {
        let job = work.job;
        let _ = app.upgrade_in_event_loop(move |app| match job {
            Job::Upload { name, .. } => {
                app.set_status(format!("Uploaded {name}").into());
                app.invoke_refresh();
            }
            Job::Download { dest, .. } => {
                app.set_status("Download complete".into());
                let _ = platform::open_file(&dest);
            }
        });
    }
}

fn send(
    drive: &DriveClient,
    path: &Path,
    name: &str,
    parent: Option<String>,
    progress: Arc<dyn TransferProgress>,
) -> Result<(), DriveError> {
    let attempt = |resume| drive.upload_file_with_progress(
        path.to_string_lossy().into_owned(),
        name.to_string(),
        String::new(),
        parent.clone(),
        resume,
        Some(progress.clone()),
    );
    match attempt(true) {
        Err(DriveError::InvalidArgument { .. }
            | DriveError::Integrity { .. }
            | DriveError::Server { status: 409, .. }) => attempt(false).map(drop),
        other => other.map(drop),
    }
}

fn publish() {
    let notice = queue().notice();
    {
        let mut last = NOTICE.lock().unwrap();
        if *last != notice && platform::transfer_notice(&notice).is_ok() {
            *last = notice;
        }
    }
    if let Some(app) = APP.get() {
        let _ = app.upgrade_in_event_loop(|app| {
            app.set_transfers(queue().items.iter().filter(|item| {
                matches!(item.state, State::Queued | State::Active)
            }).count() as i32);
            app.global::<Transfers>().set_rows(
                ModelRc::new(VecModel::from(queue().rows()))
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive() -> Arc<DriveClient> {
        let kek = format!("{}=", "A".repeat(43));
        DriveClient::from_session("http://127.0.0.1:1".into(), "token".into(), kek).unwrap()
    }

    fn queue_with_uploads(count: usize) -> Queue {
        let mut queue = Queue::new();
        for n in 0..count {
            let name = format!("secret-{n}.txt");
            queue.push(Job::Upload { path: name.clone().into(), name, parent: None }, drive(), 10, None);
        }
        queue
    }

    #[test]
    fn queued_cancel_is_skipped_until_retried() {
        let mut queue = queue_with_uploads(2);
        queue.cancel(1);
        assert_eq!(queue.take_next(0).unwrap().id, 2);
        assert_eq!(queue.retry(1), Some(0));
        assert_eq!(queue.take_next(0).unwrap().id, 1);
    }

    #[test]
    fn active_cancel_waits_for_the_worker() {
        let mut queue = queue_with_uploads(1);
        let work = queue.take_next(0).unwrap();
        queue.cancel(work.id);
        assert!(work.cancel.load(Ordering::SeqCst));
        assert_eq!(queue.items[0].state, State::Active);
        assert_eq!(queue.retry(work.id), None);
        queue.finish(work.id, &Err(DriveError::Cancelled));
        assert_eq!(queue.items[0].state, State::Cancelled);
    }
}
