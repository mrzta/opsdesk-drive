//! Rust side of `OpsDeskDocumentsProvider`, which puts the drive in the system Files app.
//!
//! Everything arrives as one JSON request and leaves as one JSON reply, so there is a single JNI
//! function. The provider often runs in a process with no activity, so nothing here may use
//! `ndk_context`; Java passes the directories and the decrypted session with each request.
//!
//! `drive-ffi` can create a file but cannot replace the contents of one. A new document is
//! therefore kept in app storage (ID `new:<uuid>`) until whoever writes it closes it, and is then
//! uploaded once. Its record stays behind as an alias, so the ID that apps hold keeps working.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, UNIX_EPOCH},
};

use drive_ffi::{DriveClient, NodeSummary};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

const ROOT: &str = "root";
const PENDING_PREFIX: &str = "new:";
const DIR_MIME: &str = "vnd.android.document/directory";
/// The Files app asks about one document at a time, and each answer needs the whole listing.
const LIST_TTL: Duration = Duration::from_secs(3);

/// The server calls the provider needs, so that tests can run without a server.
trait Remote {
    fn list(&self) -> Result<Vec<NodeSummary>, String>;
    fn download(&self, node_id: &str, dest: &str) -> Result<(), String>;
    fn create_folder(&self, name: &str, parent: Option<String>) -> Result<String, String>;
    fn delete(&self, node_id: &str) -> Result<(), String>;
    /// Returns the new node's ID.
    fn upload(
        &self,
        path: &str,
        name: &str,
        mime: &str,
        parent: Option<String>,
    ) -> Result<String, String>;
}

/// A document created on this device.
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    name: String,
    /// Folder node ID; `None` is the top of the drive.
    parent: Option<String>,
    mime: String,
    /// Which account created it, so it is never uploaded into another one.
    owner: String,
    /// The last writer finished cleanly, so the data is complete and may be uploaded.
    ready: bool,
    /// Set once uploaded.
    node_id: Option<String>,
}

#[derive(Default)]
struct Writer {
    open: u32,
    failed: bool,
}

/// Open writers by document ID. Its lock also serialises uploads and deletes of new documents.
type Writers = Mutex<HashMap<String, Writer>>;

struct Provider<'a> {
    remote: &'a dyn Remote,
    writers: &'a Writers,
    records: PathBuf,
    cache: PathBuf,
    owner: String,
}

impl Provider<'_> {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Writer>> {
        self.writers.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Only a well-formed UUID becomes part of a path.
    fn record_path(&self, id: &str, extension: &str) -> Option<PathBuf> {
        let uuid = Uuid::parse_str(id.strip_prefix(PENDING_PREFIX)?).ok()?;
        Some(self.records.join(format!("{uuid}.{extension}")))
    }

    fn record(&self, id: &str) -> Option<Record> {
        let raw = fs::read(self.record_path(id, "json")?).ok()?;
        let record: Record = serde_json::from_slice(&raw).ok()?;
        (record.owner == self.owner).then_some(record)
    }

    fn save(&self, id: &str, record: &Record) -> Result<(), String> {
        let path = self.record_path(id, "json").ok_or("invalid document")?;
        let tmp = path.with_extension("tmp");
        let raw = serde_json::to_vec(record).map_err(|e| e.to_string())?;
        fs::create_dir_all(&self.records).map_err(|e| e.to_string())?;
        fs::write(&tmp, raw).map_err(|e| e.to_string())?;
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    /// All records of this account, by document ID.
    fn all_records(&self) -> Vec<(String, Record)> {
        let Ok(entries) = fs::read_dir(&self.records) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if path.extension()? != "json" {
                    return None;
                }
                let id = format!("{PENDING_PREFIX}{}", path.file_stem()?.to_str()?);
                let record = self.record(&id)?;
                Some((id, record))
            })
            .collect()
    }

    /// The node behind a document ID; `None` for one that is not uploaded yet.
    fn node_id(&self, id: &str) -> Option<String> {
        if id.starts_with(PENDING_PREFIX) {
            self.record(id)?.node_id
        } else {
            Some(id.to_string())
        }
    }

    /// The folder a document ID names, as `drive-ffi` wants it.
    fn folder(&self, id: &str) -> Result<Option<String>, String> {
        if id == ROOT {
            return Ok(None);
        }
        self.remote
            .list()?
            .into_iter()
            .find(|n| n.node_id == id && n.is_dir)
            .map(|n| Some(n.node_id))
            .ok_or_else(|| "folder not found".to_string())
    }

    fn node_doc(node: &NodeSummary, id: &str) -> Value {
        json!({
            "id": id,
            "name": node.name,
            "mime": if node.is_dir { DIR_MIME } else { node.mime_type.as_str() },
            "size": node.size_bytes,
            "modified": node.updated_at.saturating_mul(1000),
            "dir": node.is_dir,
            "writable": false,
            "waiting": false,
        })
    }

    fn pending_doc(&self, id: &str, record: &Record) -> Value {
        let data = self.record_path(id, "data").and_then(|p| fs::metadata(p).ok());
        let modified = data
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
        json!({
            "id": id,
            "name": record.name,
            "mime": record.mime,
            "size": data.map_or(0, |m| m.len()),
            "modified": modified,
            "dir": false,
            "writable": true,
            "waiting": true,
        })
    }

    fn get(&self, id: &str) -> Result<Value, String> {
        if id == ROOT {
            return Ok(json!({
                "id": ROOT, "name": "OpsDesk Drive", "mime": DIR_MIME, "size": 0,
                "modified": 0, "dir": true, "writable": false, "waiting": false,
            }));
        }
        if let Some(record) = self.record(id)
            && record.node_id.is_none()
        {
            return Ok(self.pending_doc(id, &record));
        }
        let node_id = self.node_id(id).ok_or("document not found")?;
        self.remote
            .list()?
            .iter()
            .find(|n| n.node_id == node_id)
            .map(|n| Self::node_doc(n, id))
            .ok_or_else(|| "document not found".to_string())
    }

    fn children(&self, parent_id: &str) -> Result<Value, String> {
        let nodes = self.remote.list()?;
        let parent = (parent_id != ROOT).then(|| parent_id.to_string());
        let folders: HashSet<&str> = nodes
            .iter()
            .filter(|n| n.is_dir)
            .map(|n| n.node_id.as_str())
            .collect();
        let records = self.all_records();
        let aliases: HashMap<&str, &str> = records
            .iter()
            .filter_map(|(id, r)| Some((r.node_id.as_deref()?, id.as_str())))
            .collect();
        let mut docs: Vec<Value> = nodes
            .iter()
            .filter(|n| n.parent_id == parent)
            .map(|n| {
                let id = aliases.get(n.node_id.as_str()).copied();
                Self::node_doc(n, id.unwrap_or(&n.node_id))
            })
            .collect();
        for (id, record) in records.iter().filter(|(_, r)| r.node_id.is_none()) {
            // One whose folder has gone is shown at the top, which is also where it uploads to.
            let shown_in = record.parent.clone().filter(|p| folders.contains(p.as_str()));
            if shown_in == parent {
                docs.push(self.pending_doc(id, record));
            }
        }
        Ok(json!({ "docs": docs }))
    }

    fn is_child(&self, parent_id: &str, child_id: &str) -> Result<Value, String> {
        let nodes = self.remote.list()?;
        let parents: HashMap<&str, Option<&str>> = nodes
            .iter()
            .map(|n| (n.node_id.as_str(), n.parent_id.as_deref()))
            .collect();
        let above = |id: &str| -> Option<String> {
            match self.record(id) {
                Some(r) if r.node_id.is_none() => r.parent,
                Some(r) => parents.get(r.node_id?.as_str())?.map(str::to_string),
                None => parents.get(id)?.map(str::to_string),
            }
        };
        let exists = match self.record(child_id) {
            Some(r) => r.node_id.is_none_or(|n| parents.contains_key(n.as_str())),
            None => parents.contains_key(child_id),
        };
        // This decides what a folder grant covers, so anything unknown is not a child.
        let mut found = exists && parent_id == ROOT;
        let mut visited = HashSet::new();
        let mut current = above(child_id);
        while let Some(id) = current
            && !found
            && visited.insert(id.clone())
        {
            found = id == parent_id;
            current = above(&id);
        }
        Ok(json!({ "child": exists && found }))
    }

    /// Put a private copy of the contents in the cache. Java deletes it once it is open.
    fn fetch(&self, id: &str) -> Result<Value, String> {
        fs::create_dir_all(&self.cache).map_err(|e| e.to_string())?;
        let dest = self.cache.join(Uuid::new_v4().to_string());
        let path = dest.to_string_lossy().to_string();
        // Ordinary files must not wait behind an upload, which holds the lock.
        if id.starts_with(PENDING_PREFIX) {
            let _guard = self.lock();
            if self.record(id).is_some_and(|r| r.node_id.is_none()) {
                let data = self.record_path(id, "data").ok_or("invalid document")?;
                fs::copy(data, &dest).map_err(|e| e.to_string())?;
                return Ok(json!({ "path": path }));
            }
        }
        let node_id = self.node_id(id).ok_or("document not found")?;
        self.remote.download(&node_id, &path)?;
        Ok(json!({ "path": path }))
    }

    fn create(&self, parent_id: &str, name: &str, mime: &str) -> Result<Value, String> {
        if name.trim().is_empty() {
            return Err("name must not be empty".to_string());
        }
        let parent = self.folder(parent_id)?;
        if mime == DIR_MIME {
            return Ok(json!({ "id": self.remote.create_folder(name, parent)? }));
        }
        let id = format!("{PENDING_PREFIX}{}", Uuid::new_v4());
        let data = self.record_path(&id, "data").ok_or("invalid document")?;
        fs::create_dir_all(&self.records).map_err(|e| e.to_string())?;
        fs::write(data, []).map_err(|e| e.to_string())?;
        let record = Record {
            name: name.to_string(),
            parent,
            mime: mime.to_string(),
            owner: self.owner.clone(),
            ready: false,
            node_id: None,
        };
        self.save(&id, &record)?;
        Ok(json!({ "id": id }))
    }

    /// The file to write to. Only documents that are not uploaded yet can be written.
    fn edit(&self, id: &str) -> Result<Value, String> {
        let mut writers = self.lock();
        let mut record = self
            .record(id)
            .filter(|r| r.node_id.is_none())
            .ok_or("files already in the drive are read-only here; save a new copy instead")?;
        let data = self.record_path(id, "data").ok_or("invalid document")?;
        record.ready = false;
        self.save(id, &record)?;
        writers.entry(id.to_string()).or_default().open += 1;
        Ok(json!({ "path": data.to_string_lossy() }))
    }

    /// A writer is done. `ok` is false if it failed, and then the data is kept but not uploaded.
    fn close(&self, id: &str, ok: bool) -> Result<Value, String> {
        let mut writers = self.lock();
        let writer = writers.get_mut(id).ok_or("document is not open")?;
        writer.open = writer.open.saturating_sub(1);
        writer.failed |= !ok;
        if writer.open > 0 {
            return Ok(json!({}));
        }
        let failed = writer.failed;
        writers.remove(id);
        let Some(mut record) = self.record(id) else {
            return Ok(json!({})); // deleted while it was being written
        };
        if failed {
            return Ok(json!({}));
        }
        record.ready = true;
        self.save(id, &record)?;
        self.upload(id, record)?;
        Ok(json!({}))
    }

    /// The caller holds the lock. On failure the record and data stay for `retry`.
    fn upload(&self, id: &str, mut record: Record) -> Result<(), String> {
        let data = self.record_path(id, "data").ok_or("invalid document")?;
        let parent = match record.parent.take() {
            Some(folder) => self
                .remote
                .list()?
                .iter()
                .any(|n| n.is_dir && n.node_id == folder)
                .then_some(folder),
            None => None,
        };
        record.parent = parent.clone();
        record.node_id = Some(self.remote.upload(
            &data.to_string_lossy(),
            &record.name,
            &record.mime,
            parent,
        )?);
        self.save(id, &record)?;
        let _ = fs::remove_file(data);
        Ok(())
    }

    /// Upload what an earlier attempt could not.
    fn retry(&self) -> Result<Value, String> {
        let writers = self.lock();
        let mut uploaded = 0;
        for (id, record) in self.all_records() {
            if record.ready
                && record.node_id.is_none()
                && !writers.contains_key(&id)
                && self.upload(&id, record).is_ok()
            {
                uploaded += 1;
            }
        }
        Ok(json!({ "uploaded": uploaded }))
    }

    /// Move to the trash, or discard a document that was never uploaded.
    fn delete(&self, id: &str) -> Result<Value, String> {
        if id == ROOT {
            return Err("the drive itself cannot be deleted".to_string());
        }
        let _guard = self.lock();
        if self.record(id).is_some_and(|r| r.node_id.is_none()) {
            for extension in ["json", "data"] {
                let path = self.record_path(id, extension).ok_or("invalid document")?;
                fs::remove_file(path).map_err(|e| e.to_string())?;
            }
            return Ok(json!({}));
        }
        let node_id = self.node_id(id).ok_or("document not found")?;
        // The server trashes only the node it is given, so the contents of a folder go first.
        // Restoring the folder with its contents brings them all back.
        let nodes = self.remote.list()?;
        let mut doomed = vec![node_id];
        let mut seen: HashSet<String> = doomed.iter().cloned().collect();
        let mut next = 0;
        while next < doomed.len() {
            for node in &nodes {
                if node.parent_id.as_deref() == Some(doomed[next].as_str())
                    && seen.insert(node.node_id.clone())
                {
                    doomed.push(node.node_id.clone());
                }
            }
            next += 1;
        }
        for node in doomed.iter().rev() {
            self.remote.delete(node)?;
        }
        if id.starts_with(PENDING_PREFIX)
            && let Some(path) = self.record_path(id, "json")
        {
            let _ = fs::remove_file(path);
        }
        Ok(json!({}))
    }
}

#[derive(Deserialize)]
struct Request {
    op: String,
    files_dir: PathBuf,
    cache_dir: PathBuf,
    server: String,
    token: String,
    kek: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    parent: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    mime: String,
    #[serde(default)]
    ok: bool,
}

fn dispatch(provider: &Provider<'_>, request: &Request) -> Result<Value, String> {
    let id = request.id.as_str();
    match request.op.as_str() {
        "get" => provider.get(id),
        "children" => provider.children(&request.parent),
        "is_child" => provider.is_child(&request.parent, id),
        "fetch" => provider.fetch(id),
        "create" => provider.create(&request.parent, &request.name, &request.mime),
        "edit" => provider.edit(id),
        "close" => provider.close(id, request.ok),
        "retry" => provider.retry(),
        "delete" => provider.delete(id),
        _ => Err("unknown operation".to_string()),
    }
}

/// Server, account and listing state kept between requests.
struct Live {
    owner: String,
    client: Arc<DriveClient>,
    listing: Mutex<Option<(Instant, Vec<NodeSummary>)>>,
}

impl Live {
    fn forget_listing(&self) {
        *self.listing.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl Remote for Live {
    fn list(&self) -> Result<Vec<NodeSummary>, String> {
        let mut listing = self.listing.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, nodes)) = listing.as_ref()
            && at.elapsed() < LIST_TTL
        {
            return Ok(nodes.clone());
        }
        let nodes = self.client.list_nodes().map_err(|e| e.to_string())?;
        *listing = Some((Instant::now(), nodes.clone()));
        Ok(nodes)
    }

    fn download(&self, node_id: &str, dest: &str) -> Result<(), String> {
        self.client
            .download_file(node_id.to_string(), dest.to_string())
            .map_err(|e| e.to_string())
    }

    fn create_folder(&self, name: &str, parent: Option<String>) -> Result<String, String> {
        let result = self.client.create_folder(name.to_string(), parent);
        self.forget_listing();
        result.map_err(|e| e.to_string())
    }

    fn delete(&self, node_id: &str) -> Result<(), String> {
        let result = self.client.delete_node(node_id.to_string());
        self.forget_listing();
        result.map_err(|e| e.to_string())
    }

    fn upload(
        &self,
        path: &str,
        name: &str,
        mime: &str,
        parent: Option<String>,
    ) -> Result<String, String> {
        let result = self.client.upload_file(
            path.to_string(),
            name.to_string(),
            mime.to_string(),
            parent,
            false,
        );
        self.forget_listing();
        result.map(|r| r.node_id).map_err(|e| e.to_string())
    }
}

/// Identifies an account without storing anything that could open it.
fn account_tag(server: &str, kek: &str) -> String {
    blake3::Hasher::new_derive_key("opsdesk-drive android documents owner v1")
        .update(server.as_bytes())
        .update(&[0])
        .update(kek.as_bytes())
        .finalize()
        .to_hex()
        .to_string()
}

fn handle(request: &str) -> String {
    static LIVE: Mutex<Option<(String, Arc<Live>)>> = Mutex::new(None);
    static WRITERS: std::sync::LazyLock<Writers> = std::sync::LazyLock::new(Default::default);

    let run = || -> Result<Value, String> {
        let request: Request =
            serde_json::from_str(request).map_err(|_| "invalid request".to_string())?;
        let owner = account_tag(&request.server, &request.kek);
        let live = {
            let mut slot = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            match slot.as_ref() {
                // A new sign-in has a new token, so it gets a new client.
                Some((token, live)) if *token == request.token && live.owner == owner => {
                    live.clone()
                }
                _ => {
                    let client = DriveClient::from_session(
                        request.server.clone(),
                        request.token.clone(),
                        request.kek.clone(),
                    )
                    .map_err(|e| e.to_string())?;
                    let live = Arc::new(Live {
                        owner,
                        client,
                        listing: Mutex::new(None),
                    });
                    *slot = Some((request.token.clone(), live.clone()));
                    live
                }
            }
        };
        let provider = Provider {
            remote: &*live,
            writers: &WRITERS,
            records: Path::new(&request.files_dir).join("documents"),
            cache: Path::new(&request.cache_dir).join("documents"),
            owner: live.owner.clone(),
        };
        dispatch(&provider, &request)
    };
    match run() {
        Ok(value) => json!({ "ok": value }),
        Err(message) => json!({ "error": message }),
    }
    .to_string()
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_opsdesk_drive_OpsDeskDocumentsProvider_nativeCall<'local>(
    mut env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    request: jni::objects::JString<'local>,
) -> jni::objects::JString<'local> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let request = request.try_to_string(env)?;
        env.new_string(handle(&request))
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct Fake {
        nodes: RefCell<Vec<NodeSummary>>,
        #[allow(clippy::type_complexity)]
        uploads: RefCell<Vec<(String, Vec<u8>, Option<String>)>>,
        deleted: RefCell<Vec<String>>,
        offline: Cell<bool>,
    }

    fn node(id: &str, parent: Option<&str>, is_dir: bool) -> NodeSummary {
        NodeSummary {
            node_id: id.to_string(),
            parent_id: parent.map(str::to_string),
            is_dir,
            name: id.to_string(),
            path: format!("/{id}"),
            size_bytes: 0,
            mime_type: "text/plain".to_string(),
            version: 1,
            updated_at: 0,
        }
    }

    impl Remote for Fake {
        fn list(&self) -> Result<Vec<NodeSummary>, String> {
            Ok(self.nodes.borrow().clone())
        }
        fn download(&self, _: &str, dest: &str) -> Result<(), String> {
            fs::write(dest, b"remote").map_err(|e| e.to_string())
        }
        fn create_folder(&self, name: &str, parent: Option<String>) -> Result<String, String> {
            self.nodes
                .borrow_mut()
                .push(node(name, parent.as_deref(), true));
            Ok(name.to_string())
        }
        fn delete(&self, node_id: &str) -> Result<(), String> {
            self.deleted.borrow_mut().push(node_id.to_string());
            Ok(())
        }
        fn upload(
            &self,
            path: &str,
            name: &str,
            _: &str,
            parent: Option<String>,
        ) -> Result<String, String> {
            if self.offline.get() {
                return Err("offline".to_string());
            }
            let data = fs::read(path).map_err(|e| e.to_string())?;
            self.uploads
                .borrow_mut()
                .push((name.to_string(), data, parent.clone()));
            let id = format!("uploaded-{name}");
            self.nodes
                .borrow_mut()
                .push(node(&id, parent.as_deref(), false));
            Ok(id)
        }
    }

    fn provider<'a>(remote: &'a Fake, writers: &'a Writers, dir: &Path) -> Provider<'a> {
        Provider {
            remote,
            writers,
            records: dir.join("records"),
            cache: dir.join("cache"),
            owner: "me".to_string(),
        }
    }

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("opsdesk-documents-{}", Uuid::new_v4()))
    }

    fn text(value: &Value, key: &str) -> String {
        value[key].as_str().unwrap().to_string()
    }

    fn child_ids(provider: &Provider<'_>, parent: &str) -> Vec<String> {
        let listing = provider.children(parent).unwrap();
        let docs = listing["docs"].as_array().unwrap();
        docs.iter().map(|d| text(d, "id")).collect()
    }

    #[test]
    fn a_new_file_is_uploaded_on_close_and_keeps_its_id() {
        let (fake, writers, dir) = (Fake::default(), Writers::default(), temp_dir());
        let p = provider(&fake, &writers, &dir);
        let id = text(&p.create(ROOT, "a.txt", "text/plain").unwrap(), "id");
        let path = text(&p.edit(&id).unwrap(), "path");
        fs::write(path, b"hello").unwrap();
        assert!(fake.uploads.borrow().is_empty());
        p.close(&id, true).unwrap();

        assert_eq!(fake.uploads.borrow()[0].1, b"hello");
        assert_eq!(child_ids(&p, ROOT), vec![id.clone()]);
        assert!(p.edit(&id).is_err(), "there is no way to replace contents");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn data_survives_a_failed_upload_and_is_sent_later() {
        let (fake, writers, dir) = (Fake::default(), Writers::default(), temp_dir());
        let p = provider(&fake, &writers, &dir);
        fake.offline.set(true);
        let id = text(&p.create(ROOT, "a.txt", "text/plain").unwrap(), "id");
        fs::write(text(&p.edit(&id).unwrap(), "path"), b"keep").unwrap();
        assert!(p.close(&id, true).is_err());
        assert_eq!(child_ids(&p, ROOT), vec![id.clone()]);
        let copy = text(&p.fetch(&id).unwrap(), "path");
        assert_eq!(fs::read(copy).unwrap(), b"keep");

        fake.offline.set(false);
        assert_eq!(p.retry().unwrap()["uploaded"], 1);
        assert_eq!(p.retry().unwrap()["uploaded"], 0);
        assert_eq!(fake.uploads.borrow().len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_partial_write_is_never_uploaded() {
        let (fake, writers, dir) = (Fake::default(), Writers::default(), temp_dir());
        let p = provider(&fake, &writers, &dir);
        let id = text(&p.create(ROOT, "a.txt", "text/plain").unwrap(), "id");
        p.edit(&id).unwrap();
        p.edit(&id).unwrap();
        p.close(&id, false).unwrap();
        p.close(&id, true).unwrap();
        p.retry().unwrap();
        assert!(fake.uploads.borrow().is_empty());
        assert_eq!(child_ids(&p, ROOT), vec![id]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn another_account_does_not_see_or_upload_new_files() {
        let (fake, writers, dir) = (Fake::default(), Writers::default(), temp_dir());
        let mut p = provider(&fake, &writers, &dir);
        fake.offline.set(true);
        let id = text(&p.create(ROOT, "a.txt", "text/plain").unwrap(), "id");
        p.edit(&id).unwrap();
        assert!(p.close(&id, true).is_err());

        fake.offline.set(false);
        p.owner = "someone else".to_string();
        assert!(child_ids(&p, ROOT).is_empty());
        assert_eq!(p.retry().unwrap()["uploaded"], 0);
        assert!(p.fetch("new:../../session").is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn folder_grants_and_folder_deletion_cover_only_descendants() {
        let (fake, writers, dir) = (Fake::default(), Writers::default(), temp_dir());
        fake.nodes.borrow_mut().extend([
            node("top", None, true),
            node("sub", Some("top"), true),
            node("file", Some("sub"), false),
            node("other", None, false),
        ]);
        let p = provider(&fake, &writers, &dir);
        let is_child = |parent, child| p.is_child(parent, child).unwrap()["child"] == true;
        assert!(is_child("top", "file"));
        assert!(is_child(ROOT, "other"));
        assert!(!is_child("top", "other"));
        assert!(!is_child("sub", "top"));
        assert!(!is_child(ROOT, "missing"));

        p.delete("top").unwrap();
        assert_eq!(*fake.deleted.borrow(), ["file", "sub", "top"]);
        let _ = fs::remove_dir_all(dir);
    }
}
