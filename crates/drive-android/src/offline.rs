//! Encrypted Android offline copies and a size-limited plaintext viewer cache.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, LazyLock, Mutex, Once,
    },
    time::SystemTime,
};

use drive_ffi::{DriveClient, NodeSummary};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, StandardListViewItem, SharedString, VecModel};

use crate::{App, Offline};

type Client = Arc<Mutex<Option<Arc<DriveClient>>>>;
type Nodes = Arc<Mutex<Vec<NodeSummary>>>;
type Selected = Arc<Mutex<Option<String>>>;

const CACHE_LIMIT: u64 = 200 * 1024 * 1024;
const MARK: &str = "  [offline]";

static STORE_LOCK: Mutex<()> = Mutex::new(());
static KEPT: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
static SHOWN: Mutex<Vec<String>> = Mutex::new(Vec::new());
static EPOCH: AtomicU64 = AtomicU64::new(0);
static SYNCING: AtomicBool = AtomicBool::new(false);
static NEXT_STAGING: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Entry {
    node_id: String,
    version: u64,
    name: String,
    path: String,
    mime: String,
    #[serde(default)]
    missing: bool,
}

impl Entry {
    fn from_node(node: &NodeSummary) -> Self {
        Self {
            node_id: node.node_id.clone(),
            version: node.version,
            name: node.name.clone(),
            path: node.path.clone(),
            mime: node.mime_type.clone(),
            missing: false,
        }
    }
    fn file_name(&self) -> String {
        format!("{}-{}.sealed", self.node_id, self.version)
    }
    fn label(&self) -> String {
        format!("{}:{}", self.node_id, self.version)
    }
}

trait Sealer {
    fn seal(&self, src: &Path, dst: &Path, label: &str) -> Result<(), String>;
    fn open(&self, src: &Path, dst: &Path, label: &str) -> Result<(), String>;
    fn seal_text(&self, text: &str, dst: &Path, label: &str) -> Result<(), String>;
    fn open_text(&self, src: &Path, label: &str) -> Result<String, String>;
}

struct Store<'a> {
    dir: &'a Path,
    sealer: &'a dyn Sealer,
}

impl Store<'_> {
    fn load(&self) -> Result<Vec<Entry>, String> {
        let index = self.dir.join("index.sealed");
        if !index.exists() {
            return Ok(Vec::new());
        }
        let text = self.sealer.open_text(&index, "index")?;
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    fn save(&self, entries: &[Entry]) -> Result<(), String> {
        fs::create_dir_all(self.dir).map_err(|e| e.to_string())?;
        let text = serde_json::to_string(entries).map_err(|e| e.to_string())?;
        let tmp = self.dir.join("index.tmp");
        self.sealer.seal_text(&text, &tmp, "index")?;
        fs::rename(tmp, self.dir.join("index.sealed")).map_err(|e| e.to_string())
    }

    fn commit(&self, entry: Entry, plain: &Path, refresh: bool) -> Result<(), String> {
        let mut entries = self.load()?;
        let old = entries.iter().position(|e| e.node_id == entry.node_id);
        if refresh {
            match old {
                Some(i) if entries[i].version >= entry.version => return Ok(()),
                None => return Ok(()),
                _ => {}
            }
        }
        fs::create_dir_all(self.dir).map_err(|e| e.to_string())?;
        let file = self.dir.join(entry.file_name());
        let tmp = file.with_extension("tmp");
        self.sealer.seal(plain, &tmp, &entry.label())?;
        fs::rename(&tmp, &file).map_err(|e| e.to_string())?;
        let new_name = entry.file_name();
        let previous = old.map(|i| entries.remove(i).file_name());
        entries.push(entry);
        self.save(&entries)?;
        if let Some(previous) = previous.filter(|p| *p != new_name) {
            let _ = fs::remove_file(self.dir.join(previous));
        }
        Ok(())
    }

    fn remove(&self, node_id: &str) -> Result<(), String> {
        let mut entries = self.load()?;
        let Some(index) = entries.iter().position(|e| e.node_id == node_id) else {
            return Ok(());
        };
        let entry = entries.remove(index);
        self.save(&entries)?;
        let _ = fs::remove_file(self.dir.join(entry.file_name()));
        Ok(())
    }

    fn reconcile(&self, nodes: &[NodeSummary]) -> Result<Vec<NodeSummary>, String> {
        let mut entries = self.load()?;
        let before = entries.clone();
        let mut stale = Vec::new();
        for entry in &mut entries {
            let Some(node) = nodes.iter().find(|n| n.node_id == entry.node_id) else {
                entry.missing = true;
                continue;
            };
            entry.missing = false;
            entry.name = node.name.clone();
            entry.path = node.path.clone();
            entry.mime = node.mime_type.clone();
            if node.version > entry.version {
                stale.push(node.clone());
            }
        }
        if entries != before {
            self.save(&entries)?;
        }
        Ok(stale)
    }
}

#[derive(Clone, Deserialize)]
struct Dirs {
    store: PathBuf,
    cache: PathBuf,
}

fn dirs() -> Result<Dirs, String> {
    static WIPE: Once = Once::new();
    let dirs = platform_dirs()?;
    WIPE.call_once(|| {
        let _ = fs::remove_dir_all(dirs.cache.join("staging"));
        let _ = fs::remove_dir_all(dirs.cache.join("open"));
    });
    Ok(dirs)
}

fn with_store<T>(run: impl FnOnce(Store<'_>) -> Result<T, String>) -> Result<T, String> {
    let dirs = dirs()?;
    let _guard = STORE_LOCK.lock().unwrap();
    run(Store { dir: &dirs.store, sealer: &Keystore })
}

fn staging_path(dirs: &Dirs) -> Result<PathBuf, String> {
    let dir = dirs.cache.join("staging");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.join(NEXT_STAGING.fetch_add(1, Ordering::Relaxed).to_string()))
}

fn download(drive: &DriveClient, node_id: &str, dest: &Path) -> Result<(), String> {
    drive.download_file(node_id.to_string(), dest.to_string_lossy().into_owned()).map_err(|e| e.to_string())
}

fn keep_file(drive: &DriveClient, node: &NodeSummary, refresh: bool) -> Result<(), String> {
    let epoch = EPOCH.load(Ordering::SeqCst);
    let plain = staging_path(&dirs()?)?;
    let result = download(drive, &node.node_id, &plain).and_then(|()| {
        with_store(|store| {
            if EPOCH.load(Ordering::SeqCst) != epoch {
                return Ok(());
            }
            store.commit(Entry::from_node(node), &plain, refresh)
        })
    });
    let _ = fs::remove_file(&plain);
    result
}

fn cache_name(name: &str) -> String {
    let mut safe = String::new();
    for c in name.chars() {
        if safe.len() + c.len_utf8() > 180 {
            break;
        }
        safe.push(if c.is_control() || c == '/' || c == '\\' { '_' } else { c });
    }
    if matches!(safe.as_str(), "" | "." | "..") { "file".into() } else { safe }
}

fn trim(root: &Path, limit: u64, keep: &Path) {
    fn walk(dir: &Path, files: &mut Vec<(SystemTime, u64, PathBuf)>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                walk(&entry.path(), files);
            } else {
                files.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len(), entry.path()));
            }
        }
    }
    let mut files = Vec::new();
    walk(&root.join("files"), &mut files);
    walk(&root.join("open"), &mut files);
    files.sort();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (_, size, path) in files {
        if total <= limit {
            break;
        }
        if path != keep && fs::remove_file(&path).is_ok() {
            total -= size;
            if let Some(parent) = path.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
}

fn touch(path: &Path) {
    if let Ok(file) = fs::File::options().append(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn unseal_for_view(dirs: &Dirs, entry: &Entry) -> Result<PathBuf, String> {
    let dest = dirs.cache.join("open").join(&entry.node_id).join(cache_name(&entry.name));
    with_store(|store| {
        fs::create_dir_all(dest.parent().ok_or("no folder")?).map_err(|e| e.to_string())?;
        let plain = staging_path(dirs)?;
        let result = store.sealer.open(&store.dir.join(entry.file_name()), &plain, &entry.label())
            .and_then(|()| fs::rename(&plain, &dest).map_err(|e| e.to_string()));
        let _ = fs::remove_file(&plain);
        result
    })?;
    Ok(dest)
}

fn fetch(drive: Option<Arc<DriveClient>>, node: &NodeSummary) -> Result<(PathBuf, bool), String> {
    let dirs = dirs()?;
    let epoch = EPOCH.load(Ordering::SeqCst);
    let kept = with_store(|store| store.load()).unwrap_or_default().into_iter()
        .find(|e| e.node_id == node.node_id);
    if let Some(entry) = kept.as_ref().filter(|e| e.version >= node.version) {
        if EPOCH.load(Ordering::SeqCst) != epoch {
            return Err("Signed out".into());
        }
        return Ok((unseal_for_view(&dirs, entry)?, false));
    }
    let dest = dirs.cache.join("files").join(&node.node_id).join(node.version.to_string())
        .join(cache_name(&node.name));
    if dest.exists() {
        if EPOCH.load(Ordering::SeqCst) != epoch {
            return Err("Signed out".into());
        }
        touch(&dest);
        return Ok((dest, false));
    }
    let plain = staging_path(&dirs)?;
    let downloaded = drive.ok_or_else(|| "Not signed in".to_string())
        .and_then(|drive| download(&drive, &node.node_id, &plain));
    if let Err(e) = downloaded {
        if EPOCH.load(Ordering::SeqCst) != epoch {
            let _ = fs::remove_file(&plain);
            return Err("Signed out".into());
        }
        return match kept {
            Some(entry) => Ok((unseal_for_view(&dirs, &entry)?, true)),
            None => Err(e),
        };
    }
    if EPOCH.load(Ordering::SeqCst) != epoch {
        let _ = fs::remove_file(&plain);
        return Err("Signed out".into());
    }
    fs::create_dir_all(dest.parent().ok_or("no folder")?).map_err(|e| e.to_string())?;
    fs::rename(&plain, &dest).map_err(|e| e.to_string())?;
    trim(&dirs.cache, CACHE_LIMIT, &dest);
    Ok((dest, false))
}

fn mark(text: &str, kept: bool) -> String {
    let base = text.strip_suffix(MARK).unwrap_or(text);
    if kept { format!("{base}{MARK}") } else { base.to_string() }
}

pub(crate) fn label(node_id: &str, text: String) -> SharedString {
    mark(&text, KEPT.lock().unwrap().contains(node_id)).into()
}

fn publish(weak: &slint::Weak<App>) {
    let entries = match with_store(|store| store.load()) {
        Ok(mut entries) => { entries.sort_by(|a, b| a.path.cmp(&b.path)); entries }
        Err(e) => return status(weak, format!("Offline files unavailable: {e}")),
    };
    let _ = weak.upgrade_in_event_loop(move |app| {
        *KEPT.lock().unwrap() = entries.iter().map(|e| e.node_id.clone()).collect();
        *SHOWN.lock().unwrap() = entries.iter().map(|e| e.node_id.clone()).collect();
        let rows: Vec<StandardListViewItem> = entries.iter().map(|e| {
            let note = if e.missing { "  (no longer in Drive)" } else { "" };
            StandardListViewItem::from(SharedString::from(format!("{}{note}", e.path)))
        }).collect();
        app.global::<Offline>().set_files(ModelRc::new(VecModel::from(rows)));
        app.global::<Offline>().set_selected(-1);
    });
}

fn status(weak: &slint::Weak<App>, text: String) {
    let _ = weak.upgrade_in_event_loop(move |app| app.set_status(text.into()));
}

fn view(weak: &slint::Weak<App>, result: Result<(PathBuf, bool), String>, mime: &str) {
    let opened = result.and_then(|(path, outdated)| {
        platform_view(&path, mime)?;
        Ok(outdated)
    });
    let text = match opened {
        Ok(false) => String::new(),
        Ok(true) => "Opened the offline copy; it may be out of date".into(),
        Err(e) => format!("Could not open file: {e}"),
    };
    status(weak, text);
}

pub(crate) fn open(weak: slint::Weak<App>, client: Client, node: NodeSummary) {
    std::thread::spawn(move || {
        let drive = client.lock().unwrap().clone();
        view(&weak, fetch(drive, &node), &node.mime_type);
    });
}

pub(crate) fn sync(weak: &slint::Weak<App>, drive: &Arc<DriveClient>, listing: &[NodeSummary]) {
    if SYNCING.swap(true, Ordering::SeqCst) {
        return;
    }
    let (weak, drive, listing) = (weak.clone(), drive.clone(), listing.to_vec());
    std::thread::spawn(move || {
        match with_store(|store| store.reconcile(&listing)) {
            Ok(stale) => {
                for node in stale {
                    if let Err(e) = keep_file(&drive, &node, true) {
                        status(&weak, format!("Could not update offline copy of {}: {e}", node.name));
                    }
                }
                publish(&weak);
            }
            Err(e) => status(&weak, format!("Offline files unavailable: {e}")),
        }
        SYNCING.store(false, Ordering::SeqCst);
    });
}

pub(crate) fn forget(app: &App) {
    EPOCH.fetch_add(1, Ordering::SeqCst);
    KEPT.lock().unwrap().clear();
    SHOWN.lock().unwrap().clear();
    let screen = app.global::<Offline>();
    screen.set_shown(false);
    screen.set_files(ModelRc::default());
    screen.set_selected(-1);
    std::thread::spawn(|| {
        if let Ok(dirs) = dirs() {
            let _guard = STORE_LOCK.lock().unwrap();
            let _ = fs::remove_dir_all(&dirs.store);
            let _ = fs::remove_dir_all(&dirs.cache);
        }
    });
}

pub(crate) fn install(app: &App, client: Client, nodes: Nodes, selected: Selected) {
    let screen = app.global::<Offline>();
    let weak = app.as_weak();
    let (client_keep, nodes_keep, selected_keep) = (client.clone(), nodes.clone(), selected.clone());
    screen.on_keep(move || {
        let id = selected_keep.lock().unwrap().clone();
        let node = id.and_then(|id| nodes_keep.lock().unwrap().iter().find(|n| n.node_id == id).cloned());
        let Some(node) = node.filter(|n| !n.is_dir) else {
            status(&weak, "Select a file first".into());
            return;
        };
        let Some(drive) = client_keep.lock().unwrap().clone() else { return };
        status(&weak, format!("Saving {} for offline use...", node.name));
        let weak = weak.clone();
        std::thread::spawn(move || match keep_file(&drive, &node, false) {
            Ok(()) => { publish(&weak); status(&weak, format!("{} is available offline", node.name)); }
            Err(e) => status(&weak, format!("Could not keep offline: {e}")),
        });
    });

    let weak = app.as_weak();
    screen.on_open(move |index| {
        let Some(id) = SHOWN.lock().unwrap().get(index as usize).cloned() else { return };
        let weak = weak.clone();
        std::thread::spawn(move || {
            let found = with_store(|store| store.load()).and_then(|entries| {
                entries.into_iter().find(|e| e.node_id == id).ok_or_else(|| "Not kept".into())
            });
            match found {
                Ok(entry) => {
                    let path = dirs().and_then(|dirs| unseal_for_view(&dirs, &entry));
                    view(&weak, path.map(|p| (p, false)), &entry.mime);
                }
                Err(e) => status(&weak, format!("Could not open file: {e}")),
            }
        });
    });

    let weak = app.as_weak();
    screen.on_remove(move |index| {
        let Some(id) = SHOWN.lock().unwrap().get(index as usize).cloned() else { return };
        let weak = weak.clone();
        std::thread::spawn(move || match with_store(|store| store.remove(&id)) {
            Ok(()) => publish(&weak),
            Err(e) => status(&weak, format!("Could not remove offline copy: {e}")),
        });
    });
    if cfg!(target_os = "android") {
        let weak = app.as_weak();
        std::thread::spawn(move || publish(&weak));
    }
}

struct Keystore;

impl Sealer for Keystore {
    fn seal(&self, src: &Path, dst: &Path, label: &str) -> Result<(), String> {
        bridge(serde_json::json!({"op":"seal","src":src,"dst":dst,"aad":label})).map(drop)
    }
    fn open(&self, src: &Path, dst: &Path, label: &str) -> Result<(), String> {
        bridge(serde_json::json!({"op":"open","src":src,"dst":dst,"aad":label})).map(drop)
    }
    fn seal_text(&self, text: &str, dst: &Path, label: &str) -> Result<(), String> {
        bridge(serde_json::json!({"op":"sealText","text":text,"dst":dst,"aad":label})).map(drop)
    }
    fn open_text(&self, src: &Path, label: &str) -> Result<String, String> {
        bridge(serde_json::json!({"op":"openText","src":src,"aad":label}))
    }
}

#[cfg(target_os = "android")]
fn platform_dirs() -> Result<Dirs, String> {
    let reply = bridge(serde_json::json!({"op":"dirs"}))?;
    serde_json::from_str(&reply).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "android"))]
fn platform_dirs() -> Result<Dirs, String> {
    let root = std::env::temp_dir().join("opsdesk-drive");
    Ok(Dirs { store: root.join("offline"), cache: root.join("cache") })
}

fn platform_view(path: &Path, mime: &str) -> Result<(), String> {
    if cfg!(target_os = "android") {
        bridge(serde_json::json!({"op":"view","path":path,"mime":mime}))?;
    }
    Ok(())
}

#[cfg(not(target_os = "android"))]
fn bridge(_request: serde_json::Value) -> Result<String, String> {
    Err("Offline files are only available on Android".into())
}

#[cfg(target_os = "android")]
fn bridge(request: serde_json::Value) -> Result<String, String> {
    use jni::{
        JavaVM, jni_sig, jni_str,
        objects::{JClass, JObject, JString, JValue},
    };
    let context = ndk_context::android_context();
    let vm = unsafe { JavaVM::from_raw(context.vm().cast()) };
    let reply = vm.attach_current_thread(|env| -> jni::errors::Result<String> {
        let activity = unsafe { JObject::from_raw(env, context.context().cast()) };
        let loader = env.call_method(&activity, jni_str!("getClassLoader"),
            jni_sig!("()Ljava/lang/ClassLoader;"), &[])?.l()?;
        let name = env.new_string("com.opsdesk.drive.OfflineFiles")?;
        let class = env.call_method(&loader, jni_str!("loadClass"),
            jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
            &[JValue::Object(&name)])?.l()?;
        let class = env.cast_local::<JClass>(class)?;
        let request = env.new_string(request.to_string())?;
        let reply = env.call_static_method(&class, jni_str!("handle"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;"),
            &[JValue::Object(&activity), JValue::Object(&request)])?.l()?;
        env.cast_local::<JString>(reply)?.try_to_string(env)
    }).map_err(|e| format!("JNI: {e}"))?;
    let reply: serde_json::Value = serde_json::from_str(&reply).map_err(|e| e.to_string())?;
    match reply["ok"].as_str() {
        Some(value) => Ok(value.to_string()),
        None => Err(reply["error"].as_str().unwrap_or("offline bridge failed").to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Copy;
    impl Sealer for Copy {
        fn seal(&self, src: &Path, dst: &Path, _: &str) -> Result<(), String> {
            fs::copy(src, dst).map(drop).map_err(|e| e.to_string())
        }
        fn open(&self, src: &Path, dst: &Path, _: &str) -> Result<(), String> {
            fs::copy(src, dst).map(drop).map_err(|e| e.to_string())
        }
        fn seal_text(&self, text: &str, dst: &Path, _: &str) -> Result<(), String> {
            fs::write(dst, text).map_err(|e| e.to_string())
        }
        fn open_text(&self, src: &Path, _: &str) -> Result<String, String> {
            fs::read_to_string(src).map_err(|e| e.to_string())
        }
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("offline-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn node(version: u64) -> NodeSummary {
        NodeSummary {
            node_id: "a".into(), parent_id: None, is_dir: false,
            name: "report.pdf".into(), path: "/report.pdf".into(),
            size_bytes: 3, mime_type: "application/pdf".into(),
            version, updated_at: 0,
        }
    }

    #[test]
    fn refresh_replaces_but_removed_copy_is_not_revived() {
        let root = scratch();
        let plain = root.join("plain");
        fs::write(&plain, "one").unwrap();
        let store = Store { dir: &root.join("store"), sealer: &Copy };
        store.commit(Entry::from_node(&node(1)), &plain, false).unwrap();
        store.reconcile(&[node(2)]).unwrap();
        store.commit(Entry::from_node(&node(2)), &plain, true).unwrap();
        assert!(!root.join("store/a-1.sealed").exists());
        store.remove("a").unwrap();
        store.commit(Entry::from_node(&node(3)), &plain, true).unwrap();
        assert!(store.load().unwrap().is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn missing_listing_copy_is_kept() {
        let root = scratch();
        let plain = root.join("plain");
        fs::write(&plain, "one").unwrap();
        let store = Store { dir: &root, sealer: &Copy };
        store.commit(Entry::from_node(&node(1)), &plain, false).unwrap();
        store.reconcile(&[]).unwrap();
        assert!(store.load().unwrap()[0].missing);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cache_names_stay_inside_their_folder() {
        assert_eq!(cache_name(".."), "file");
        assert_eq!(cache_name("a/b"), "a_b");
        assert!(cache_name(&"é".repeat(300)).len() <= 180);
    }

    #[test]
    fn marking_twice_marks_once() {
        assert_eq!(mark(&mark("a", true), true), format!("a{MARK}"));
        assert_eq!(mark(&mark("a", true), false), "a");
    }
}
