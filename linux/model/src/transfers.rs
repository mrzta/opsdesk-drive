//! Uploads and downloads of whole selections, with the folders in them.

use std::{
    collections::{HashMap, HashSet},
    fs,
    hash::{DefaultHasher, Hasher},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Condvar, Mutex, PoisonError,
    },
    time::Duration,
};

use drive_ffi::{DriveClient, DriveError, NodeSummary, TransferProgress, UploadResult};

use crate::library::Library;

/// A file to upload. `folders` are the names of the folders to put it in, below the chosen place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub from: PathBuf,
    pub folders: Vec<String>,
    pub name: String,
    pub bytes: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct UploadPlan {
    pub files: Vec<Upload>,
    /// All folders, the outer ones first, so that empty ones come along too.
    pub folders: Vec<Vec<String>>,
    /// What could not be read, and what is not a file, such as a link to somewhere else.
    pub skipped: usize,
}

/// What dropping or choosing these files and folders means.
/// `there` are the names in the chosen place already.
pub fn plan_upload(chosen: &[PathBuf], there: &[String]) -> UploadPlan {
    let mut plan = UploadPlan::default();
    for path in chosen {
        // The person pointed at this one, so a link counts as what it leads to.
        match fs::metadata(path) {
            Ok(about) => add(&mut plan, path, &about, &[]),
            Err(_) => plan.skipped += 1,
        }
    }
    tell_apart(&mut plan.files, there);
    plan
}

/// The first file of a name keeps it, and becomes the next version of what has it in the drive. The others
/// would replace the first one, so they get names that are free.
fn tell_apart(files: &mut [Upload], there: &[String]) {
    // The drive takes these for the same name, unlike Linux.
    let key = |name: &str| name.trim().to_lowercase();
    let there: HashSet<String> = there.iter().map(|name| key(name)).collect();
    let mut given: HashSet<(Vec<String>, String)> = HashSet::new();
    for file in files {
        let folders: Vec<String> = file.folders.iter().map(|name| key(name)).collect();
        let free = std::iter::once(file.name.clone()).chain(numbered(&file.name)).enumerate().find(|(at, name)| {
            let is_there = *at > 0 && folders.is_empty() && there.contains(&key(name));
            !is_there && !given.contains(&(folders.clone(), key(name)))
        });
        file.name = free.expect("there is always a next number").1;
        given.insert((folders, key(&file.name)));
    }
}

/// "report (2).pdf", "report (3).pdf" and so on.
fn numbered(name: &str) -> impl Iterator<Item = String> + use<'_> {
    let (stem, ending) = match name.rsplit_once('.') {
        Some((stem, ending)) if !stem.is_empty() => (stem, format!(".{ending}")),
        _ => (name, String::new()),
    };
    (2..).map(move |count| format!("{stem} ({count}){ending}"))
}

fn add(plan: &mut UploadPlan, path: &Path, about: &fs::Metadata, folders: &[String]) {
    let Some(name) = path.file_name().map(|name| name.to_string_lossy().into_owned()) else {
        plan.skipped += 1;
        return;
    };
    if about.is_file() {
        let folders = folders.to_vec();
        plan.files.push(Upload { from: path.to_path_buf(), folders, name, bytes: about.len() });
    } else if about.is_dir() {
        let mut inner = folders.to_vec();
        inner.push(name);
        plan.folders.push(inner.clone());
        let Ok(entries) = fs::read_dir(path) else {
            plan.skipped += 1;
            return;
        };
        let mut entries: Vec<_> = entries.collect();
        entries.sort_by_key(|entry| entry.as_ref().map(|entry| entry.file_name()).ok());
        for entry in entries {
            // Does not follow links, which could lead anywhere, even round in circles.
            match entry.and_then(|entry| Ok((entry.path(), entry.metadata()?))) {
                Ok((path, about)) => add(plan, &path, &about, &inner),
                Err(_) => plan.skipped += 1,
            }
        }
    } else {
        plan.skipped += 1;
    }
}

/// The folders of one upload, made as they are needed.
struct Folders {
    into: Option<String>,
    made: HashMap<Vec<String>, String>,
}

impl Folders {
    fn below(into: Option<String>) -> Self {
        Self { into, made: HashMap::new() }
    }

    /// A folder that is there already is used, not made a second time.
    fn get(&mut self, drive: &DriveClient, names: &[String]) -> Result<Option<String>, DriveError> {
        let Some((name, above)) = names.split_last() else { return Ok(self.into.clone()) };
        if let Some(id) = self.made.get(names) {
            return Ok(Some(id.clone()));
        }
        let above = self.get(drive, above)?;
        let id = drive.create_folder(name.clone(), above)?;
        self.made.insert(names.to_vec(), id.clone());
        Ok(Some(id))
    }
}

/// The contents that are being uploaded right now, by any part of the app.
static BUSY: (Mutex<Option<HashSet<Contents>>>, Condvar) = (Mutex::new(None), Condvar::new());

/// Equal for equal contents. Different ones may be equal too, and then only wait for each other.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Contents(u64, u64);

impl Contents {
    fn of(path: &Path) -> std::io::Result<Self> {
        const SMALL: u64 = 4 << 20;
        let bytes = fs::metadata(path)?.len();
        let mut hasher = DefaultHasher::new();
        // Several large files of the very same size are rare, and reading them once more takes long.
        if bytes <= SMALL {
            hasher.write(&fs::read(path)?);
        }
        Ok(Self(bytes, hasher.finish()))
    }
}

/// Keeps files with the same contents from being uploaded at the same time. An upload that can go on
/// later has its id from the contents, so the server would take the second file for the first one sent
/// again, and only one of them would be in the drive.
struct Alone(Contents);

impl Alone {
    /// `None` when `is_stopped` said so.
    fn with(contents: Contents, is_stopped: impl Fn() -> bool) -> Option<Self> {
        let mut busy = BUSY.0.lock().unwrap_or_else(PoisonError::into_inner);
        while !busy.get_or_insert_default().insert(contents) {
            if is_stopped() {
                return None;
            }
            let wait = Duration::from_millis(200);
            busy = BUSY.1.wait_timeout(busy, wait).unwrap_or_else(PoisonError::into_inner).0;
        }
        Some(Self(contents))
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        let mut busy = BUSY.0.lock().unwrap_or_else(PoisonError::into_inner);
        busy.get_or_insert_default().remove(&self.0);
        BUSY.1.notify_all();
    }
}

/// Goes on where an earlier try stopped. That is refused when the same contents are already somewhere
/// else in the drive, and then they are stored once more, as the person chose this place.
fn upload(
    drive: &DriveClient,
    file: &Upload,
    into: Option<String>,
    progress: Arc<dyn TransferProgress>,
) -> Result<UploadResult, DriveError> {
    let send = |resume| {
        drive.upload_file_with_progress(
            file.from.to_string_lossy().into_owned(),
            file.name.clone(),
            String::new(),
            into.clone(),
            resume,
            Some(progress.clone()),
        )
    };
    let contents = Contents::of(&file.from).map_err(|e| DriveError::Io { message: e.to_string() })?;
    let _alone = Alone::with(contents, || !progress.on_progress(0, file.bytes)).ok_or(DriveError::Cancelled)?;
    match send(true) {
        Err(
            DriveError::InvalidArgument { .. }
            | DriveError::Integrity { .. }
            | DriveError::Server { status: 409, .. },
        ) => send(false),
        done => done,
    }
}

/// A file to save on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub node_id: String,
    pub name: String,
    pub to: PathBuf,
    pub bytes: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DownloadPlan {
    pub files: Vec<Download>,
    pub folders: Vec<PathBuf>,
}

/// Saves these with everything in them. Nothing that is already on the computer is replaced.
pub fn plan_download(library: &Library, chosen: &[String], into: &Path) -> DownloadPlan {
    let mut plan = DownloadPlan::default();
    let mut used = Vec::new();
    for id in chosen {
        save(&mut plan, library, id, into, &mut used, 0);
    }
    plan
}

/// Deeper than people make folders. Without an end, folders inside each other would go on for ever.
const DEEPEST: usize = 100;

fn save(
    plan: &mut DownloadPlan,
    library: &Library,
    id: &str,
    into: &Path,
    used: &mut Vec<PathBuf>,
    depth: usize,
) {
    let Some(node) = library.get(id).filter(|_| depth < DEEPEST) else { return };
    let to = free_path(into, &safe_name(&node.name), used);
    used.push(to.clone());
    if node.is_dir {
        plan.folders.push(to.clone());
        for inner in library.inside(Some(id)) {
            save(plan, library, &inner.node_id, &to, used, depth + 1);
        }
    } else {
        let bytes = node.size_bytes;
        plan.files.push(Download { node_id: id.to_string(), name: node.name.clone(), to, bytes });
    }
}

/// "report.pdf", or "report (2).pdf" if that is there already.
fn free_path(folder: &Path, name: &str, used: &[PathBuf]) -> PathBuf {
    let is_free = |path: &PathBuf| !used.contains(path) && fs::symlink_metadata(path).is_err();
    std::iter::once(folder.join(name))
        .chain(numbered(name).map(|name| folder.join(name)))
        .find(is_free)
        .expect("there is always a next number")
}

/// A name from another device as one name on this disk: no way out of the folder, not hidden, and not
/// too long.
pub fn safe_name(name: &str) -> String {
    /// Linux allows 255 bytes. This leaves room for a number and for the ending while it downloads.
    const LONGEST: usize = 200;
    let clean: String =
        name.chars().map(|letter| if letter == '/' || letter == '\\' || letter.is_control() { '_' } else { letter }).collect();
    let clean = clean.trim_start_matches('.').trim();
    if clean.is_empty() {
        return "file".to_string();
    }
    if clean.len() <= LONGEST {
        return clean.to_string();
    }
    let (stem, ending) = match clean.rsplit_once('.') {
        Some((stem, ending)) if ending.len() <= 20 => (stem, format!(".{ending}")),
        _ => (clean, String::new()),
    };
    let mut end = LONGEST - ending.len();
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ending}", &stem[..end])
}

/// How far a batch is. The threads that do the work write it, and the window reads it.
#[derive(Debug, Default)]
pub struct Meter {
    begun: AtomicUsize,
    bytes: AtomicU64,
    stopped: AtomicBool,
}

impl Meter {
    /// The place in the batch of the file that began last.
    pub fn file(&self) -> usize {
        self.begun.load(Ordering::Relaxed).saturating_sub(1)
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

/// For one file. Only this knows the meter while the client library works.
struct Watch {
    meter: Arc<Meter>,
    /// Another file had a problem that all have.
    given_up: Arc<AtomicBool>,
    told: AtomicU64,
}

impl Watch {
    /// A second try begins at nothing again, and does not count twice.
    fn tell(&self, done_bytes: u64) {
        let told = self.told.fetch_max(done_bytes, Ordering::Relaxed);
        self.meter.bytes.fetch_add(done_bytes.saturating_sub(told), Ordering::Relaxed);
    }
}

impl TransferProgress for Watch {
    fn on_progress(&self, done_bytes: u64, _total_bytes: u64) -> bool {
        self.tell(done_bytes);
        !self.meter.is_stopped() && !self.given_up.load(Ordering::Relaxed)
    }
}

/// Does the same with several items, some at the same time, as a server far away takes its time for each.
pub fn at_once<T: Send, R: Send>(items: Vec<T>, work: impl Fn(&T) -> R + Sync) -> Vec<(T, R)> {
    const AT_ONCE: usize = 6;
    let threads = AT_ONCE.min(items.len());
    let waiting = Mutex::new(items.into_iter().enumerate());
    let done = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let next = waiting.lock().unwrap_or_else(PoisonError::into_inner).next();
                    let Some((at, item)) = next else { break };
                    let result = work(&item);
                    done.lock().unwrap_or_else(PoisonError::into_inner).push((at, item, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    done.sort_by_key(|(at, ..)| *at);
    done.into_iter().map(|(_, item, result)| (item, result)).collect()
}

/// What became of a batch.
#[derive(Debug, Default)]
pub struct Outcome {
    pub done: usize,
    /// How many of these took the place of a file of the same name, which is an earlier version now.
    pub replaced: usize,
    /// The names of what did not work, and why.
    pub problems: Vec<(String, DriveError)>,
}

/// Several files at the same time, as each small one spends most of its time waiting for the server.
/// Stops at a problem that all others would have too, such as a lost connection.
fn each<T: Sync>(
    meter: &Arc<Meter>,
    files: &[T],
    about: impl Fn(&T) -> (&str, u64) + Sync,
    work: impl Fn(&T, Arc<dyn TransferProgress>) -> Result<(), DriveError> + Sync,
) -> Outcome {
    let given_up = Arc::new(AtomicBool::new(false));
    let results = at_once((0..files.len()).collect(), |&at| {
        if meter.is_stopped() || given_up.load(Ordering::Relaxed) {
            return Err(DriveError::Cancelled);
        }
        meter.begun.fetch_max(at + 1, Ordering::Relaxed);
        let (meter, given_up) = (meter.clone(), given_up.clone());
        let watch = Arc::new(Watch { meter, given_up: given_up.clone(), told: AtomicU64::new(0) });
        let result = work(&files[at], watch.clone());
        match &result {
            Err(
                DriveError::Network { .. }
                | DriveError::Unauthorized { .. }
                | DriveError::OlderCopy
                | DriveError::Server { status: 507, .. },
            ) => given_up.store(true, Ordering::Relaxed),
            Err(DriveError::Cancelled) => {}
            // Also what was there already, or did not work, is behind us.
            _ => watch.tell(about(&files[at]).1),
        }
        result
    });
    let mut outcome = Outcome::default();
    for (at, result) in results {
        match result {
            Ok(()) => outcome.done += 1,
            Err(DriveError::Cancelled) if meter.is_stopped() => {}
            Err(error) => outcome.problems.push((about(&files[at]).0.to_string(), error)),
        }
    }
    // The reason comes first, not a file that was only left out because of it.
    outcome.problems.sort_by_key(|(_, error)| matches!(error, DriveError::Cancelled));
    outcome
}

/// Uploads everything of a plan below `into`. `stored` hears of each file, with its id in the drive.
pub fn run_upload(
    drive: &DriveClient,
    plan: &UploadPlan,
    into: Option<String>,
    meter: &Arc<Meter>,
    stored: impl Fn(&Upload, &str) + Sync,
) -> Outcome {
    // Held while a folder is made, so that two files do not both make it.
    let folders = Mutex::new(Folders::below(into));
    let folder_for = |names: &[String]| {
        folders.lock().unwrap_or_else(PoisonError::into_inner).get(drive, names)
    };
    let replaced = AtomicUsize::new(0);
    let mut empty = Outcome::default();
    // Those with files in them are made on the way.
    for folder in &plan.folders {
        if !meter.is_stopped() && !plan.files.iter().any(|file| file.folders.starts_with(folder)) {
            match folder_for(folder) {
                Ok(_) => empty.done += 1,
                Err(error) => empty.problems.push((folder.join("/"), error)),
            }
        }
    }
    let mut outcome = each(
        meter,
        &plan.files,
        |file| (&file.name, file.bytes),
        |file, progress| {
            let into = folder_for(&file.folders)?;
            let made = upload(drive, file, into, progress)?;
            stored(file, &made.node_id);
            replaced.fetch_add(usize::from(made.replaced), Ordering::Relaxed);
            Ok(())
        },
    );
    outcome.done += empty.done;
    outcome.replaced = replaced.into_inner();
    outcome.problems.append(&mut empty.problems);
    outcome
}

/// Stores files a second time, each next to the first one. `stored` hears the id of each copy.
pub fn run_copy(
    drive: &DriveClient,
    files: &[NodeSummary],
    meter: &Arc<Meter>,
    stored: impl Fn(&str) + Sync,
) -> Outcome {
    each(
        meter,
        files,
        |file| (&file.name, file.size_bytes),
        |file, progress| {
            let made = drive.copy_file(file.node_id.clone(), Some(progress))?;
            stored(&made.node_id);
            Ok(())
        },
    )
}

/// Makes a shared folder of one in the own drive. `bytes` is how much is in it, and `made` hears the new id.
pub fn run_share(
    drive: &DriveClient,
    folder: &NodeSummary,
    bytes: u64,
    my_name: &str,
    meter: &Arc<Meter>,
    made: impl Fn(String) + Sync,
) -> Outcome {
    each(
        meter,
        std::slice::from_ref(folder),
        |folder| (&folder.name, bytes),
        |folder, progress| {
            made(drive.share_existing_folder(folder.node_id.clone(), my_name.to_string(), Some(progress))?);
            Ok(())
        },
    )
}

/// Small pictures of photos that were just uploaded, for the other devices. The client library takes them
/// only for files that it has listed, so they wait for the next look at the list, some at a time.
#[derive(Default)]
pub struct SmallPictures(Mutex<Vec<(String, Vec<u8>)>>);

impl SmallPictures {
    pub fn add(&self, drive: &DriveClient, id: &str, picture: Vec<u8>) {
        const TOGETHER: usize = 24;
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.push((id.to_string(), picture));
        if waiting.len() >= TOGETHER {
            drop(waiting);
            self.store(drive);
        }
    }

    /// All that still wait. One that cannot be stored is only missed for speed, and is made again later.
    /// Gives back how many the drive took.
    pub fn store(&self, drive: &DriveClient) -> usize {
        let some = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        if some.is_empty() || drive.list_nodes().is_err() {
            return 0;
        }
        some.into_iter().filter(|(id, picture)| drive.store_photo_preview(id.clone(), picture.clone()).is_ok()).count()
    }
}

/// Saves everything of a plan on this computer.
pub fn run_download(drive: &DriveClient, plan: &DownloadPlan, meter: &Arc<Meter>) -> Outcome {
    let mut made = Outcome::default();
    for folder in &plan.folders {
        match fs::create_dir_all(folder) {
            Ok(()) => made.done += 1,
            Err(error) => made.problems.push((folder.display().to_string(), error.into())),
        }
    }
    let mut outcome = each(
        meter,
        &plan.files,
        |file| (&file.name, file.bytes),
        |file, progress| {
            let to = file.to.to_string_lossy().into_owned();
            drive.download_file_with_progress(file.node_id.clone(), to, Some(progress))
        },
    );
    outcome.problems.append(&mut made.problems);
    if plan.files.is_empty() {
        outcome.done = made.done;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{library, node};

    #[test]
    fn files_with_the_same_contents_wait_for_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let contents = |name: &str, text: &str| {
            fs::write(dir.path().join(name), text).unwrap();
            Contents::of(&dir.path().join(name)).unwrap()
        };
        let (one, same, other) = (contents("one", "words"), contents("same", "words"), contents("other", "wordy"));
        let first = Alone::with(one, || false).unwrap();
        assert!(Alone::with(same, || true).is_none());
        assert!(Alone::with(other, || true).is_some());
        std::thread::scope(|scope| {
            let second = scope.spawn(|| Alone::with(same, || false).is_some());
            drop(first);
            assert!(second.join().unwrap());
        });
        assert!(Alone::with(one, || true).is_some());
    }

    #[test]
    fn a_dropped_folder_comes_with_everything_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let trip = dir.path().join("Trip");
        fs::create_dir_all(trip.join("Day 1")).unwrap();
        fs::create_dir_all(trip.join("Empty")).unwrap();
        fs::write(trip.join("Day 1/map.txt"), "12345").unwrap();
        fs::write(dir.path().join("list.txt"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&trip, trip.join("Day 1/round")).unwrap();

        let plan = plan_upload(&[dir.path().join("list.txt"), trip.clone(), dir.path().join("missing")], &[]);
        let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert_eq!(plan.folders, [names(&["Trip"]), names(&["Trip", "Day 1"]), names(&["Trip", "Empty"])]);
        assert_eq!(plan.files.len(), 2);
        assert_eq!(plan.files[0], Upload { from: dir.path().join("list.txt"), folders: vec![], name: "list.txt".into(), bytes: 0 });
        assert_eq!((plan.files[1].folders.clone(), plan.files[1].bytes), (names(&["Trip", "Day 1"]), 5));
        assert_eq!(plan.skipped, if cfg!(unix) { 2 } else { 1 });
    }

    #[test]
    fn files_of_one_name_do_not_replace_each_other() {
        let file = |folders: &[&str], name: &str| Upload {
            from: PathBuf::new(),
            folders: folders.iter().map(|name| name.to_string()).collect(),
            name: name.into(),
            bytes: 1,
        };
        let mut files = [
            file(&[], "scan.pdf"),
            file(&[], "Scan.pdf"),
            file(&[], "scan.pdf"),
            file(&["Trip"], "scan.pdf"),
            file(&["trip"], "scan.pdf"),
            file(&[], "notes"),
        ];
        tell_apart(&mut files, &["scan.pdf".into(), "scan (2).pdf".into(), "notes".into()]);
        let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
        // The first is meant to become the next version of what is there.
        assert_eq!(names, ["scan.pdf", "Scan (3).pdf", "scan (4).pdf", "scan.pdf", "scan (2).pdf", "notes"]);
    }

    #[test]
    fn saving_a_folder_keeps_its_shape_and_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("Work")).unwrap();
        let plan = plan_download(&library(), &["work".into(), "note".into(), "gone".into()], dir.path());
        let work = dir.path().join("Work (2)");
        assert_eq!(plan.folders, [work.clone(), work.join("Taxes 2026")]);
        assert_eq!(plan.files[0].to, work.join("Taxes 2026/Electricity Bill.pdf"));
        assert_eq!(plan.files[1].to, dir.path().join("*note.txt"));
        assert_eq!(plan.files.len(), 2);
    }

    #[test]
    fn two_files_of_one_name_both_arrive() {
        let dir = tempfile::tempdir().unwrap();
        let two = Library::new(vec![node("a", None, "a.tar.gz", false), node("b", None, "a.tar.gz", false)]);
        let plan = plan_download(&two, &["a".into(), "b".into()], dir.path());
        assert_eq!(plan.files[1].to, dir.path().join("a.tar (2).gz"));
    }

    #[test]
    fn a_batch_goes_on_after_one_bad_file_but_not_without_a_connection() {
        let files: Vec<(String, u64)> = (0..100).map(|number| (number.to_string(), 5)).collect();
        let run = |fail: &(dyn Fn(&str) -> Result<(), DriveError> + Sync)| {
            let meter = Arc::new(Meter::default());
            let outcome = each(&meter, &files, |file| (&file.0, file.1), |file, progress| {
                // Twice, as after a first try that did not work.
                for done in [1, 3, 0, 2] {
                    progress.on_progress(done, file.1);
                }
                fail(&file.0)
            });
            (outcome, meter)
        };
        let (all, meter) = run(&|_| Ok(()));
        assert_eq!((all.done, all.problems.len(), meter.bytes(), meter.file()), (100, 0, 500, 99));

        let broken = || DriveError::Integrity { message: String::new() };
        let (most, meter) = run(&|name| if name == "7" { Err(broken()) } else { Ok(()) });
        assert_eq!((most.done, meter.bytes()), (99, 500));
        assert_eq!(most.problems[0].0, "7");

        let offline = || DriveError::Network { message: String::new() };
        let (few, _) = run(&|name| {
            std::thread::sleep(std::time::Duration::from_millis(1));
            if name == "7" { Err(offline()) } else { Ok(()) }
        });
        assert_eq!(few.done + few.problems.len(), 100);
        assert!(few.done < 50, "{} went on without a connection", few.done);
        assert_eq!(few.problems[0].0, "7");

        let meter = Arc::new(Meter::default());
        meter.stop();
        let stopped = each(&meter, &files, |file| (&file.0, file.1), |_, _| Ok(()));
        assert_eq!((stopped.done, stopped.problems.len()), (0, 0));
    }

    #[test]
    fn several_at_once_come_back_in_order() {
        let doubled = at_once((0..50).collect(), |number| number * 2);
        assert_eq!(doubled, (0..50).map(|number| (number, number * 2)).collect::<Vec<_>>());
        assert!(at_once(Vec::<u8>::new(), |_| ()).is_empty());
    }

    #[test]
    fn folders_inside_each_other_come_to_an_end() {
        let round = Library::new(vec![node("a", Some("b"), "a", true), node("b", Some("a"), "b", true)]);
        assert_eq!(plan_download(&round, &["a".into()], Path::new("/nowhere")).folders.len(), DEEPEST);
    }

    #[test]
    fn names_cannot_lead_out_of_the_folder() {
        assert_eq!(safe_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_name("a\nb\\c"), "a_b_c");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name(" "), "file");
        let long = safe_name(&format!("{}.jpeg", "ö".repeat(300)));
        assert!(long.len() <= 200 && long.ends_with("ö.jpeg"));
        assert!(safe_name(&"ö".repeat(300)).len() <= 200);
    }
}
