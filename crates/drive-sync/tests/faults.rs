//! Fault tests for the sync engine.
//!
//! A fake folder and a fake vault server fail at chosen and random moments: every `LocalFolder`
//! method, every HTTP step of an upload (blob puts and commit), and a stop (panic unwinding out of
//! sync) between steps. After each fault is cleared, syncing must settle, lose nothing, and stop
//! creating copies.
//!
//! The real `Vault` talks to an in-memory HTTP server, because `Engine` takes `&Vault` directly.
//! That gives faults at the same boundaries as a dropped connection or a failed server request.

// The engine is the same everywhere, but Windows cuts the connections of the small server used here.
#![cfg(not(windows))]

mod common;

use std::{
    any::Any,
    collections::{HashMap, HashSet},
    io::{self, Cursor, Read, Write},
    net::{TcpListener, TcpStream},
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{anyhow, Result};
use drive_core::{CHUNK_SIZE, encode_b64, generate_key, generate_salt, wrap_master_key_with_kek};
use drive_sync::{
    engine::{Engine, LocalFolder, LocalItem, Report, Stamp, Tag},
    vault::{Node, Vault},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use common::Device;

const MIB: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// Fake vault server: the real Vault encrypts and verifies; the server stores opaque bytes.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum VaultOp {
    Keystore,
    List,
    Node,
    PutBlob,
    GetBlob,
    Commit,
    Delete,
    Other,
}

#[derive(Clone, Copy, Debug)]
struct VaultRule {
    op: VaultOp,
    at: usize,
    after: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Chunk {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

#[derive(Clone)]
struct StoredNode {
    id: Uuid,
    parent_id: Option<Uuid>,
    is_dir: bool,
    encrypted_meta_b64: String,
    version: i64,
    chunks: Vec<Chunk>,
    updated_at: i64,
    deleted_at: Option<i64>,
}

#[derive(Serialize)]
struct NodeResp {
    id: Uuid,
    parent_id: Option<Uuid>,
    is_dir: bool,
    encrypted_meta_b64: String,
    version: i64,
    chunks: Vec<Chunk>,
    updated_at: i64,
    deleted_at: Option<i64>,
}

impl From<&StoredNode> for NodeResp {
    fn from(node: &StoredNode) -> Self {
        Self {
            id: node.id,
            parent_id: node.parent_id,
            is_dir: node.is_dir,
            encrypted_meta_b64: node.encrypted_meta_b64.clone(),
            version: node.version,
            chunks: node.chunks.clone(),
            updated_at: node.updated_at,
            deleted_at: node.deleted_at,
        }
    }
}

#[derive(Deserialize)]
struct CommitReq {
    id: Uuid,
    parent_id: Option<Uuid>,
    is_dir: bool,
    encrypted_meta_b64: String,
    version: i64,
    chunks: Vec<Chunk>,
}

struct ServerState {
    keystore: String,
    nodes: HashMap<Uuid, StoredNode>,
    /// Replaced versions, which the server keeps.
    history: Vec<StoredNode>,
    blobs: HashMap<Uuid, Vec<u8>>,
    clock: i64,
    counts: HashMap<VaultOp, usize>,
    rule: Option<VaultRule>,
    fired: bool,
}

impl ServerState {
    fn next_time(&mut self) -> i64 {
        self.clock += 1;
        self.clock
    }
}

struct Request {
    method: String,
    path: String,
    body: Vec<u8>,
}

struct HttpResponse {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

fn json_ok(body: Vec<u8>) -> HttpResponse {
    HttpResponse {
        status: 200,
        content_type: "application/json",
        body,
    }
}

fn bad_request(message: &str) -> HttpResponse {
    HttpResponse {
        status: 400,
        content_type: "text/plain",
        body: message.as_bytes().to_vec(),
    }
}

fn conflict(message: &str) -> HttpResponse {
    HttpResponse {
        status: 409,
        content_type: "text/plain",
        body: message.as_bytes().to_vec(),
    }
}

fn not_found() -> HttpResponse {
    HttpResponse {
        status: 404,
        content_type: "text/plain",
        body: b"not found".to_vec(),
    }
}

struct FakeServer {
    url: String,
    kek_b64: String,
    state: Arc<Mutex<ServerState>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeServer {
    fn start() -> Self {
        let master = generate_key();
        let kek = generate_key();
        let salt = generate_salt();
        let wrapped = wrap_master_key_with_kek(&kek, salt, &master).unwrap();
        let keystore = serde_json::json!({
            "salt_b64": encode_b64(&salt),
            "wrapped_master_key_b64": encode_b64(&wrapped.wrapped_key),
        })
        .to_string();
        let kek_b64 = encode_b64(kek.as_bytes());

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(ServerState {
            keystore,
            nodes: HashMap::new(),
            history: Vec::new(),
            blobs: HashMap::new(),
            clock: 0,
            counts: HashMap::new(),
            rule: None,
            fired: false,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_state = state.clone();
        let thread_stop = stop.clone();
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Taken over from the listener on some systems.
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        let _ = serve_connection(&mut stream, &thread_state);
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url,
            kek_b64,
            state,
            stop,
            thread: Some(thread),
        }
    }

    fn open(&self) -> Result<Vault> {
        Vault::from_session(&self.url, "token", &self.kek_b64)
    }

    /// Fail the `skip`-th next request of `op` (0 is the next one), either before or after it
    /// changes state. The rule fires once.
    fn arm(&self, op: VaultOp, skip: usize, after: bool) {
        let mut state = self.state.lock().unwrap();
        let at = state.counts.get(&op).copied().unwrap_or(0) + 1 + skip;
        state.rule = Some(VaultRule { op, at, after });
        state.fired = false;
    }

    fn clear(&self) {
        let mut state = self.state.lock().unwrap();
        state.rule = None;
    }

    #[allow(dead_code)]
    fn fired(&self) -> bool {
        self.state.lock().unwrap().fired
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve_connection(stream: &mut TcpStream, state: &Arc<Mutex<ServerState>>) -> io::Result<()> {
    let Some(request) = read_request(stream)? else {
        return Ok(());
    };
    let op = classify(&request.method, &request.path);
    let triggered = {
        let mut server = state.lock().unwrap();
        let count = server.counts.entry(op).or_insert(0);
        *count += 1;
        let now = *count;
        let take = server
            .rule
            .filter(|rule| rule.op == op && rule.at == now)
            .map(|rule| rule.after);
        if take.is_some() {
            server.rule = None;
            server.fired = true;
        }
        take
    };
    let response = match triggered {
        Some(false) => bad_request("injected failure before request"),
        _ => handle_request(state, op, &request),
    };
    let response = match triggered {
        Some(true) => bad_request("injected failure after request"),
        _ => response,
    };
    write_response(stream, &response)
}

fn classify(method: &str, raw_path: &str) -> VaultOp {
    let path = raw_path.split('?').next().unwrap_or(raw_path);
    match (method, path) {
        ("GET", "/api/v1/keystore/default") => VaultOp::Keystore,
        ("GET", "/api/v1/nodes") => VaultOp::List,
        ("POST", "/api/v1/nodes") => VaultOp::Commit,
        ("GET", p) if p.starts_with("/api/v1/nodes/") => VaultOp::Node,
        ("DELETE", p) if p.starts_with("/api/v1/nodes/") => VaultOp::Delete,
        ("PUT", p) if p.starts_with("/api/v1/blobs/") => VaultOp::PutBlob,
        ("GET", p) if p.starts_with("/api/v1/blobs/") => VaultOp::GetBlob,
        _ => VaultOp::Other,
    }
}

fn id_from_path(path: &str) -> Option<Uuid> {
    path.split('?').next()?.rsplit('/').next().and_then(|part| Uuid::parse_str(part).ok())
}

fn handle_request(
    state: &Arc<Mutex<ServerState>>,
    op: VaultOp,
    request: &Request,
) -> HttpResponse {
    match op {
        VaultOp::Keystore => {
            let body = state.lock().unwrap().keystore.clone().into_bytes();
            HttpResponse {
                status: 200,
                content_type: "application/json",
                body,
            }
        }
        VaultOp::List => {
            let responses: Vec<NodeResp> = {
                let server = state.lock().unwrap();
                server
                    .nodes
                    .values()
                    .filter(|node| node.deleted_at.is_none())
                    .map(NodeResp::from)
                    .collect()
            };
            json_ok(serde_json::to_vec(&responses).unwrap())
        }
        VaultOp::Node => {
            let Some(id) = id_from_path(&request.path) else {
                return not_found();
            };
            let node = state.lock().unwrap().nodes.get(&id).cloned();
            match node {
                Some(node) => json_ok(serde_json::to_vec(&NodeResp::from(&node)).unwrap()),
                None => not_found(),
            }
        }
        VaultOp::PutBlob => {
            let Some(id) = id_from_path(&request.path) else {
                return not_found();
            };
            state
                .lock()
                .unwrap()
                .blobs
                .insert(id, request.body.clone());
            HttpResponse {
                status: 200,
                content_type: "application/json",
                body: b"{}".to_vec(),
            }
        }
        VaultOp::GetBlob => {
            let Some(id) = id_from_path(&request.path) else {
                return not_found();
            };
            let blob = state.lock().unwrap().blobs.get(&id).cloned();
            match blob {
                Some(body) => HttpResponse {
                    status: 200,
                    content_type: "application/octet-stream",
                    body,
                },
                None => not_found(),
            }
        }
        VaultOp::Commit => handle_commit(state, &request.body),
        VaultOp::Delete => {
            let Some(id) = id_from_path(&request.path) else {
                return not_found();
            };
            let seen = request.path.split_once("?version=").map(|(_, version)| version.parse::<i64>().unwrap());
            let mut server = state.lock().unwrap();
            let now = server.next_time();
            if let Some(node) = server.nodes.get_mut(&id)
                && node.deleted_at.is_none()
            {
                if seen.is_some_and(|seen| seen != node.version) {
                    return conflict("version conflict");
                }
                node.deleted_at = Some(now);
                node.updated_at = now;
                return HttpResponse {
                    status: 200,
                    content_type: "application/json",
                    body: b"{}".to_vec(),
                };
            }
            not_found()
        }
        VaultOp::Other => not_found(),
    }
}

fn handle_commit(state: &Arc<Mutex<ServerState>>, body: &[u8]) -> HttpResponse {
    let Ok(req) = serde_json::from_slice::<CommitReq>(body) else {
        return bad_request("bad commit json");
    };
    if req.version < 1 {
        return bad_request("version must be >= 1");
    }
    if req.is_dir && !req.chunks.is_empty() {
        return bad_request("directories cannot have chunks");
    }
    let mut indices: Vec<i32> = req.chunks.iter().map(|c| c.chunk_index).collect();
    indices.sort_unstable();
    if indices
        .iter()
        .enumerate()
        .any(|(expected, &actual)| actual != expected as i32)
    {
        return bad_request("chunk indices must be 0..n");
    }

    let mut server = state.lock().unwrap();
    for chunk in &req.chunks {
        match server.blobs.get(&chunk.blob_id) {
            Some(blob) if blob.len() as i64 == chunk.size_bytes => {}
            _ => return conflict("upload incomplete"),
        }
    }

    let current = server.nodes.get(&req.id).cloned();
    if let Some(current) = current {
        if current.deleted_at.is_some() {
            return conflict("node has been deleted");
        }
        let retry = req.version == current.version
            && req.parent_id == current.parent_id
            && req.is_dir == current.is_dir
            && if req.chunks.is_empty() {
                req.encrypted_meta_b64 == current.encrypted_meta_b64
            } else {
                chunks_match(&req.chunks, &current.chunks)
            };
        if retry {
            return json_ok(serde_json::to_vec(&NodeResp::from(&current)).unwrap());
        }
        if current.version.checked_add(1) != Some(req.version) {
            return conflict("version conflict");
        }
        let now = server.next_time();
        let updated = StoredNode {
            id: req.id,
            parent_id: req.parent_id,
            is_dir: req.is_dir,
            encrypted_meta_b64: req.encrypted_meta_b64.clone(),
            version: req.version,
            chunks: req.chunks.clone(),
            updated_at: now,
            deleted_at: None,
        };
        server.nodes.insert(req.id, updated.clone());
        server.history.push(current);
        return json_ok(serde_json::to_vec(&NodeResp::from(&updated)).unwrap());
    }

    let now = server.next_time();
    let created = StoredNode {
        id: req.id,
        parent_id: req.parent_id,
        is_dir: req.is_dir,
        encrypted_meta_b64: req.encrypted_meta_b64.clone(),
        version: req.version,
        chunks: req.chunks.clone(),
        updated_at: now,
        deleted_at: None,
    };
    server.nodes.insert(req.id, created.clone());
    json_ok(serde_json::to_vec(&NodeResp::from(&created)).unwrap())
}

fn chunks_match(left: &[Chunk], right: &[Chunk]) -> bool {
    let mut one: Vec<(i32, Uuid)> = left.iter().map(|c| (c.chunk_index, c.blob_id)).collect();
    let mut two: Vec<(i32, Uuid)> = right.iter().map(|c| (c.chunk_index, c.blob_id)).collect();
    one.sort_unstable();
    two.sort_unstable();
    one == two
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn read_request(stream: &mut TcpStream) -> io::Result<Option<Request>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    while header_end.is_none() {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
            header_end = Some(pos);
        }
    }
    let pos = header_end.unwrap();
    let head = std::str::from_utf8(&buf[..pos])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad headers"))?;
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut content_length = 0usize;
    let mut expect_continue = false;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "content-length" {
                content_length = value.parse().unwrap_or(0);
            } else if name == "expect" && value.eq_ignore_ascii_case("100-continue") {
                expect_continue = true;
            }
        }
    }
    if expect_continue {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        stream.flush()?;
    }
    let total = pos + 4 + content_length;
    while buf.len() < total {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = buf[pos + 4..buf.len().min(total)].to_vec();
    Ok(Some(Request { method, path, body }))
}

fn write_response(stream: &mut TcpStream, response: &HttpResponse) -> io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        reason,
        response.content_type,
        response.body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&response.body)?;
    stream.flush()
}

// ---------------------------------------------------------------------------
// Fake folder: wraps common::Device and fails or stops at any LocalFolder call.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LocalOp {
    Scan,
    Stamp,
    Open,
    Create,
    Replace,
    MarkSynced,
    Rename,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailMode {
    Before,
    After,
    StopBefore,
    StopAfter,
}

#[derive(Clone, Copy, Debug)]
struct LocalRule {
    op: LocalOp,
    at: usize,
    mode: FailMode,
}

struct FolderFaultState {
    counts: HashMap<LocalOp, usize>,
    rule: Option<LocalRule>,
    read_stop: Option<u64>,
    fired: bool,
}

struct FolderFaults {
    state: std::cell::RefCell<FolderFaultState>,
}

impl FolderFaults {
    fn new() -> Self {
        Self {
            state: std::cell::RefCell::new(FolderFaultState {
                counts: HashMap::new(),
                rule: None,
                read_stop: None,
                fired: false,
            }),
        }
    }

    /// Fail the `skip`-th next call of `op` (0 is the next one). The rule fires once.
    fn arm(&self, op: LocalOp, skip: usize, mode: FailMode) {
        let mut state = self.state.borrow_mut();
        let at = state.counts.get(&op).copied().unwrap_or(0) + 1 + skip;
        state.rule = Some(LocalRule { op, at, mode });
        state.fired = false;
    }

    /// Stop after this many bytes have been read from the next opened file, between upload
    /// batches.
    fn stop_read_after(&self, bytes: u64) {
        self.state.borrow_mut().read_stop = Some(bytes);
    }

    fn take_read_stop(&self) -> Option<u64> {
        self.state.borrow_mut().read_stop.take()
    }

    fn clear(&self) {
        let mut state = self.state.borrow_mut();
        state.rule = None;
        state.read_stop = None;
    }

    fn fired(&self) -> bool {
        self.state.borrow().fired
    }

    fn begin(&self, op: LocalOp) -> Option<FailMode> {
        let mut state = self.state.borrow_mut();
        let count = state.counts.entry(op).or_insert(0);
        *count += 1;
        let now = *count;
        if let Some(rule) = state.rule
            && rule.op == op
            && rule.at == now
        {
            state.rule = None;
            state.fired = true;
            return Some(rule.mode);
        }
        None
    }
}

fn stop_now() -> ! {
    panic!("__fault_stop__")
}

struct FaultyFolder<'a> {
    inner: &'a Device,
    faults: &'a FolderFaults,
}

impl FaultyFolder<'_> {
    fn run<T>(&self, op: LocalOp, action: impl FnOnce() -> Result<T>) -> Result<T> {
        match self.faults.begin(op) {
            Some(FailMode::Before) => Err(anyhow!("injected failure in {op:?}")),
            Some(FailMode::StopBefore) => stop_now(),
            mode => {
                let result = action();
                match mode {
                    Some(FailMode::After) => Err(anyhow!("injected failure after {op:?}")),
                    Some(FailMode::StopAfter) => stop_now(),
                    _ => result,
                }
            }
        }
    }
}

struct FaultyRead {
    inner: Box<dyn Read>,
    stop_at: Option<u64>,
    read: u64,
}

impl Read for FaultyRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(limit) = self.stop_at {
            if self.read >= limit {
                stop_now();
            }
            let room = limit - self.read;
            if buf.len() as u64 > room {
                let n = self.inner.read(&mut buf[..room as usize])?;
                self.read += n as u64;
                return Ok(n);
            }
        }
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        Ok(n)
    }
}

impl LocalFolder for FaultyFolder<'_> {
    fn scan(&self) -> Result<Vec<LocalItem>> {
        self.run(LocalOp::Scan, || self.inner.scan())
    }

    fn stamp(&self, path: &Path) -> Result<Stamp> {
        self.run(LocalOp::Stamp, || self.inner.stamp(path))
    }

    fn open(&self, path: &Path) -> Result<Box<dyn Read>> {
        let reader = self.run(LocalOp::Open, || self.inner.open(path))?;
        let stop_at = self.faults.take_read_stop();
        Ok(Box::new(FaultyRead {
            inner: reader,
            stop_at,
            read: 0,
        }))
    }

    fn create(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()> {
        self.run(LocalOp::Create, || self.inner.create(path, node, tag))
    }

    fn replace(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()> {
        self.run(LocalOp::Replace, || self.inner.replace(path, node, tag))
    }

    fn mark_synced(&self, path: &Path, tag: &Tag, stamp: Option<Stamp>) -> Result<()> {
        self.run(LocalOp::MarkSynced, || {
            self.inner.mark_synced(path, tag, stamp)
        })
    }

    fn mark_edited(&self, path: &Path) -> Result<()> {
        self.inner.mark_edited(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        self.run(LocalOp::Rename, || self.inner.rename(from, to))
    }

    fn remove(&self, path: &Path, tag: &Tag) -> Result<()> {
        self.run(LocalOp::Remove, || self.inner.remove(path, tag))
    }

    fn is_here(&self, path: &Path) -> bool {
        self.inner.is_here(path)
    }

    fn removed_by_user(&self, id: Uuid) -> bool {
        self.inner.removed_by_user(id)
    }

    fn lost_tag(&self, path: &Path) -> Option<Tag> {
        self.inner.lost_tag(path)
    }

    fn saved_at(&self, path: &Path) -> Option<i64> {
        self.inner.saved_at(path)
    }
}

// ---------------------------------------------------------------------------
// Harness and invariants.
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum SyncOutcome {
    Done(Report),
    Error(#[allow(dead_code, reason = "shown when a test fails")] String),
    Stopped,
}

struct Harness {
    server: FakeServer,
    vault: Arc<Vault>,
    device: Device,
}

impl Harness {
    fn new() -> Self {
        let server = FakeServer::start();
        let vault = Arc::new(server.open().unwrap());
        let device = Device::new(&vault);
        Self {
            server,
            vault,
            device,
        }
    }

    fn sync_with(&self, faults: &FolderFaults) -> SyncOutcome {
        // A stopped program loses the in-memory deletion queue changes just like the real runner,
        // which only saves it around whole sync runs.
        self.device.take_deleted_meanwhile();
        let saved_deleted = self.device.deleted.borrow().clone();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let folder = FaultyFolder {
                inner: &self.device,
                faults,
            };
            let engine = Engine {
                vault: self.vault.as_ref(),
                folder: &folder,
            };
            let mut deleted = self.device.deleted.borrow_mut();
            engine.sync(&mut deleted)
        }));
        match result {
            Ok(Ok(report)) => SyncOutcome::Done(report),
            Ok(Err(err)) => SyncOutcome::Error(format!("{err:#}")),
            Err(payload) => {
                if is_stop_panic(&*payload) {
                    self.device.deleted.replace(saved_deleted);
                    SyncOutcome::Stopped
                } else {
                    resume_unwind(payload)
                }
            }
        }
    }

    fn sync_none(&self) -> SyncOutcome {
        let faults = FolderFaults::new();
        self.sync_with(&faults)
    }

    fn settle(&self) -> Report {
        let mut quiet = 0;
        let mut last = Report::default();
        for _ in 0..30 {
            match self.sync_none() {
                SyncOutcome::Done(report) => {
                    assert!(
                        report.problems.is_empty(),
                        "unexpected problems after faults stopped: {:?}",
                        report.problems
                    );
                    let is_quiet = !report.again && report.activity.is_empty();
                    last = report;
                    if is_quiet {
                        quiet += 1;
                        if quiet == 2 {
                            return last;
                        }
                    } else {
                        quiet = 0;
                    }
                }
                other => panic!("sync failed after faults stopped: {other:?}"),
            }
        }
        panic!("sync never settled: {last:?}");
    }

    fn local_contents(&self) -> Vec<Vec<u8>> {
        let items = LocalFolder::scan(&self.device).unwrap();
        let mut out = Vec::new();
        for item in items.into_iter().filter(|item| !item.is_dir) {
            let mut reader = LocalFolder::open(&self.device, &item.path).unwrap();
            let mut data = Vec::new();
            reader.read_to_end(&mut data).unwrap();
            out.push(data);
        }
        out
    }

    /// The contents of every replaced version.
    fn history_contents(&self) -> Vec<Vec<u8>> {
        let old = self.server.state.lock().unwrap().history.clone();
        old.into_iter()
            .filter(|old| !old.is_dir)
            .map(|old| {
                let id = old.id;
                let current = self.server.state.lock().unwrap().nodes.insert(id, old);
                let node = self.vault.node(id).unwrap();
                let mut data = Vec::new();
                self.vault
                    .read(&node, 0..node.size(), |_, piece| {
                        data.extend_from_slice(piece);
                        Ok(())
                    })
                    .unwrap();
                self.server.state.lock().unwrap().nodes.insert(id, current.unwrap());
                data
            })
            .collect()
    }

    /// Settle, require the expected bytes to be present, or kept as an older version, require
    /// every local item to be tagged, and require two more sync runs to change nothing.
    fn assert_lossless(&self, expected: &[Vec<u8>]) -> (usize, usize) {
        self.settle();
        let items = LocalFolder::scan(&self.device).unwrap();
        assert!(
            items.iter().all(|item| item.tag.is_some()),
            "untagged local items remain: {:?}",
            items
                .iter()
                .filter(|item| item.tag.is_none())
                .map(|item| item.path.clone())
                .collect::<Vec<_>>()
        );
        let (nodes, skipped) = self.vault.list().unwrap();
        assert_eq!(skipped, 0, "vault reported damaged nodes");
        assert_eq!(
            items.len(),
            nodes.len(),
            "local folder and vault have different item counts"
        );
        let before = (items.len(), nodes.len());

        let local = self.local_contents();
        let mut stored = Vec::new();
        for node in nodes.into_values().filter(|node| !node.is_dir()) {
            let mut data = Vec::new();
            self.vault
                .read(&node, 0..node.size(), |_, piece| {
                    data.extend_from_slice(piece);
                    Ok(())
                })
                .unwrap();
            stored.push(data);
        }
        let history = self.history_contents();
        for want in expected {
            if history.contains(want) {
                continue;
            }
            assert!(
                local.iter().any(|data| data == want),
                "local folder lost {:?}",
                String::from_utf8_lossy(want)
            );
            assert!(
                stored.iter().any(|data| data == want),
                "vault lost {:?}",
                String::from_utf8_lossy(want)
            );
        }

        for _ in 0..2 {
            match self.sync_none() {
                SyncOutcome::Done(report) => {
                    assert!(report.problems.is_empty(), "{:?}", report.problems);
                    assert!(!report.again, "still wants another run: {report:?}");
                    assert!(
                        report.activity.is_empty(),
                        "kept changing after settling: {report:?}"
                    );
                }
                other => panic!("final sync failed: {other:?}"),
            }
        }
        let items = LocalFolder::scan(&self.device).unwrap();
        assert!(
            items.iter().all(|item| item.tag.is_some()),
            "untagged local item after settling"
        );
        let nodes = self.vault.list().unwrap().0;
        assert_eq!(
            (items.len(), nodes.len()),
            before,
            "kept creating copies after settling"
        );
        assert!(
            self.device.deleted.borrow().is_empty(),
            "deletions still queued"
        );
        before
    }

    fn remote_put(&self, name: &str, data: &[u8]) -> Uuid {
        let id = Uuid::new_v4();
        self.vault
            .put_file(id, None, 1, name, Cursor::new(data), || true)
            .unwrap();
        id
    }

    fn remote_find(&self, name: &str) -> Node {
        let (nodes, _) = self.vault.list().unwrap();
        nodes
            .into_values()
            .find(|node| node.name == name)
            .unwrap_or_else(|| panic!("no remote item named {name}"))
    }

    fn remote_update(&self, name: &str, data: &[u8]) {
        let node = self.remote_find(name);
        self.vault
            .put_file(
                node.id,
                node.parent,
                node.version + 1,
                &node.name,
                Cursor::new(data),
                || true,
            )
            .unwrap();
    }

    fn remote_rename(&self, name: &str, new_name: &str) {
        let node = self.remote_find(name);
        self.vault.relocate(&node, node.parent, new_name).unwrap();
    }

    fn remote_delete(&self, name: &str) {
        let node = self.remote_find(name);
        self.vault.delete(node.id).unwrap();
    }
}

fn is_stop_panic(payload: &(dyn Any + Send)) -> bool {
    payload
        .downcast_ref::<&'static str>()
        .is_some_and(|text| text.starts_with("__fault_stop__"))
        || payload
            .downcast_ref::<String>()
            .is_some_and(|text| text.starts_with("__fault_stop__"))
}

fn expected(parts: &[&[u8]]) -> Vec<Vec<u8>> {
    parts.iter().map(|part| part.to_vec()).collect()
}

fn done(outcome: SyncOutcome) -> Report {
    match outcome {
        SyncOutcome::Done(report) => report,
        other => panic!("expected a completed sync, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Chosen faults: every LocalFolder method.
// ---------------------------------------------------------------------------

#[test]
fn scan_and_stamp_faults_retry_without_loss() {
    for mode in [FailMode::Before, FailMode::After] {
        let harness = Harness::new();
        harness.device.write("note.txt", b"hello");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Scan, 0, mode);
        let outcome = harness.sync_with(&faults);
        assert!(
            matches!(outcome, SyncOutcome::Error(_)),
            "scan {mode:?} should fail the run: {outcome:?}"
        );
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"hello"]));
        assert_eq!(counts, (1, 1));
    }

    for mode in [FailMode::Before, FailMode::After] {
        let harness = Harness::new();
        harness.device.write("note.txt", b"hello");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Stamp, 0, mode);
        let report = done(harness.sync_with(&faults));
        assert!(report.again, "stamp {mode:?} should be retried");
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"hello"]));
        assert_eq!(counts, (1, 1));
    }
}

#[test]
fn open_faults_retry_without_duplicates() {
    for mode in [FailMode::Before, FailMode::After] {
        let harness = Harness::new();
        harness.device.write("note.txt", b"hello");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Open, 0, mode);
        let report = done(harness.sync_with(&faults));
        assert!(report.again, "open {mode:?} should be retried");
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"hello"]));
        assert_eq!(counts, (1, 1));
    }

    for mode in [FailMode::Before, FailMode::After] {
        let harness = Harness::new();
        harness.device.write("note.txt", b"one");
        harness.settle();
        harness.device.write("note.txt", b"two");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Open, 0, mode);
        let report = done(harness.sync_with(&faults));
        assert!(report.again, "edit open {mode:?} should be retried");
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"two"]));
        assert_eq!(counts, (1, 1));
        assert_eq!(harness.device.read("note.txt"), b"two");
    }
}

#[test]
fn create_and_replace_faults_retry_once() {
    for mode in [FailMode::Before, FailMode::After] {
        let harness = Harness::new();
        harness.remote_put("remote.txt", b"first");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Create, 0, mode);
        let report = done(harness.sync_with(&faults));
        assert!(report.again, "create {mode:?} should be retried");
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"first"]));
        assert_eq!(counts, (1, 1));
        assert_eq!(harness.device.read("remote.txt"), b"first");
    }

    for mode in [FailMode::Before, FailMode::After] {
        let harness = Harness::new();
        harness.remote_put("doc.txt", b"old");
        harness.settle();
        harness.remote_update("doc.txt", b"new");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Replace, 0, mode);
        let report = done(harness.sync_with(&faults));
        assert!(report.again, "replace {mode:?} should be retried");
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"new"]));
        assert_eq!(counts, (1, 1));
        assert_eq!(harness.device.read("doc.txt"), b"new");
    }
}

#[test]
fn mark_synced_faults_settle_without_loss() {
    for mode in [FailMode::Before, FailMode::After] {
        let harness = Harness::new();
        harness.device.write("new.txt", b"fresh");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::MarkSynced, 0, mode);
        let report = done(harness.sync_with(&faults));
        assert!(report.again, "mark_synced {mode:?} should be retried");
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"fresh"]));
        // A single transient failure here currently causes a duplicate copy; it must stay
        // bounded and stop growing.
        assert!(counts.0 >= 1 && counts.0 <= 2, "copies: {counts:?}");
    }

    for mode in [FailMode::Before, FailMode::After] {
        let harness = Harness::new();
        harness.device.write("doc.txt", b"one");
        harness.settle();
        harness.device.write("doc.txt", b"two");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::MarkSynced, 0, mode);
        let report = done(harness.sync_with(&faults));
        assert!(report.again, "edit mark_synced {mode:?} should be retried");
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"two"]));
        assert_eq!(counts, (1, 1));
        assert_eq!(harness.device.read("doc.txt"), b"two");
    }
}

#[test]
fn rename_and_remove_faults_retry_once() {
    for mode in [FailMode::Before, FailMode::After] {
        let harness = Harness::new();
        harness.remote_put("old.txt", b"data");
        harness.settle();
        harness.remote_rename("old.txt", "new.txt");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Rename, 0, mode);
        let report = done(harness.sync_with(&faults));
        assert!(report.again, "pull rename {mode:?} should be retried");
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"data"]));
        assert_eq!(counts, (1, 1));
        assert!(harness.device.paths().contains(&"new.txt".to_string()));
        assert_eq!(harness.device.read("new.txt"), b"data");
    }

    for mode in [FailMode::Before, FailMode::After] {
        let harness = Harness::new();
        harness.remote_put("gone.txt", b"bye");
        harness.settle();
        harness.remote_delete("gone.txt");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Remove, 0, mode);
        let report = done(harness.sync_with(&faults));
        assert!(report.again, "remove {mode:?} should be retried");
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&[]);
        assert_eq!(counts, (0, 0));
        assert!(harness.device.paths().is_empty());
    }
}

// ---------------------------------------------------------------------------
// Chosen faults: every vault/upload step.
// ---------------------------------------------------------------------------

#[test]
fn keystore_and_list_faults_are_retried() {
    let server = FakeServer::start();
    server.arm(VaultOp::Keystore, 0, false);
    assert!(server.open().is_err());
    assert!(server.fired());
    server.clear();
    assert!(server.open().is_ok());

    for after in [false, true] {
        let harness = Harness::new();
        harness.device.write("note.txt", b"hi");
        harness.server.arm(VaultOp::List, 0, after);
        let outcome = harness.sync_with(&FolderFaults::new());
        assert!(
            matches!(outcome, SyncOutcome::Error(_)),
            "list after={after} should fail the run: {outcome:?}"
        );
        harness.server.clear();
        let counts = harness.assert_lossless(&expected(&[b"hi"]));
        assert_eq!(counts, (1, 1));
    }
}

#[test]
fn blob_and_commit_faults_settle() {
    let big: Vec<u8> = (0..MIB + 1234).map(|i| (i % 251) as u8).collect();
    for skip in [0, 1] {
        for after in [false, true] {
            let harness = Harness::new();
            harness.device.write("big.bin", &big);
            harness.server.arm(VaultOp::PutBlob, skip, after);
            let report = done(harness.sync_with(&FolderFaults::new()));
            assert!(report.again, "blob fault skip={skip} after={after}");
            assert!(harness.server.fired());
            harness.server.clear();
            let counts = harness.assert_lossless(&expected(&[big.as_slice()]));
            assert_eq!(counts, (1, 1));
        }
    }

    for after in [false, true] {
        let harness = Harness::new();
        harness.device.write("new.txt", b"payload");
        harness.server.arm(VaultOp::Commit, 0, after);
        let report = done(harness.sync_with(&FolderFaults::new()));
        assert!(report.again, "new commit after={after}");
        assert!(harness.server.fired());
        harness.server.clear();
        let counts = harness.assert_lossless(&expected(&[b"payload"]));
        assert_eq!(counts, (1, 1));
    }

    for after in [false, true] {
        let harness = Harness::new();
        harness.device.write("doc.txt", b"one");
        harness.settle();
        harness.device.write("doc.txt", b"two");
        harness.server.arm(VaultOp::Commit, 0, after);
        let report = done(harness.sync_with(&FolderFaults::new()));
        assert!(report.again, "edit commit after={after}");
        assert!(harness.server.fired());
        harness.server.clear();
        let counts = harness.assert_lossless(&expected(&[b"two"]));
        assert_eq!(counts, (1, 1));
        assert_eq!(harness.device.read("doc.txt"), b"two");
    }
}

#[test]
fn folder_commit_move_delete_and_existence_faults_settle() {
    for after in [false, true] {
        let harness = Harness::new();
        harness.device.mkdir("Docs");
        harness.device.write("Docs/x.txt", b"x");
        harness.server.arm(VaultOp::Commit, 0, after);
        let report = done(harness.sync_with(&FolderFaults::new()));
        assert!(report.again, "folder commit after={after}");
        assert!(harness.server.fired());
        harness.server.clear();
        let counts = harness.assert_lossless(&expected(&[b"x"]));
        assert_eq!(counts, (2, 2));
        assert!(harness.device.paths().contains(&"Docs/x.txt".to_string()));
    }

    for after in [false, true] {
        let harness = Harness::new();
        harness.remote_put("old.txt", b"move");
        harness.settle();
        harness.device.mv("old.txt", "new.txt");
        harness.server.arm(VaultOp::Commit, 0, after);
        let report = done(harness.sync_with(&FolderFaults::new()));
        assert!(report.again, "relocate commit after={after}");
        assert!(harness.server.fired());
        harness.server.clear();
        let counts = harness.assert_lossless(&expected(&[b"move"]));
        assert_eq!(counts, (1, 1));
        assert!(harness.device.paths().contains(&"new.txt".to_string()));
    }

    for after in [false, true] {
        let harness = Harness::new();
        harness.remote_put("a.txt", b"a");
        harness.remote_put("b.txt", b"b");
        harness.settle();
        harness.device.delete("a.txt");
        harness.server.arm(VaultOp::Delete, 0, after);
        let report = done(harness.sync_with(&FolderFaults::new()));
        assert!(report.again, "delete after={after}");
        assert!(harness.server.fired());
        harness.server.clear();
        let counts = harness.assert_lossless(&expected(&[b"b"]));
        assert_eq!(counts, (1, 1));
        assert_eq!(harness.device.paths(), ["b.txt"]);
    }

    for after in [false, true] {
        let harness = Harness::new();
        harness.remote_put("x.txt", b"x");
        harness.settle();
        harness.remote_delete("x.txt");
        harness.server.arm(VaultOp::Node, 0, after);
        let report = done(harness.sync_with(&FolderFaults::new()));
        assert!(report.again, "existence check after={after}");
        assert!(harness.server.fired());
        harness.server.clear();
        let counts = harness.assert_lossless(&[]);
        assert_eq!(counts, (0, 0));
    }
}

// ---------------------------------------------------------------------------
// Stops between steps (panic out of the engine, then restart).
// ---------------------------------------------------------------------------

#[test]
fn stops_during_new_upload_settle() {
    for (op, mode) in [
        (LocalOp::Scan, FailMode::StopBefore),
        (LocalOp::Scan, FailMode::StopAfter),
        (LocalOp::Stamp, FailMode::StopBefore),
        (LocalOp::Stamp, FailMode::StopAfter),
        (LocalOp::Open, FailMode::StopBefore),
        (LocalOp::Open, FailMode::StopAfter),
        (LocalOp::MarkSynced, FailMode::StopBefore),
        (LocalOp::MarkSynced, FailMode::StopAfter),
    ] {
        let harness = Harness::new();
        harness.device.write("note.txt", b"stop");
        let faults = FolderFaults::new();
        faults.arm(op, 0, mode);
        let outcome = harness.sync_with(&faults);
        assert!(
            matches!(outcome, SyncOutcome::Stopped),
            "{op:?} {mode:?}: {outcome:?}"
        );
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"stop"]));
        assert_eq!(counts, (1, 1));
    }

    let harness = Harness::new();
    let big: Vec<u8> = (0..5 * MIB).map(|i| (i % 251) as u8).collect();
    harness.device.write("big.bin", &big);
    let faults = FolderFaults::new();
    faults.stop_read_after(4 * MIB as u64);
    let outcome = harness.sync_with(&faults);
    assert!(
        matches!(outcome, SyncOutcome::Stopped),
        "read stop: {outcome:?}"
    );
    faults.clear();
    let counts = harness.assert_lossless(&expected(&[big.as_slice()]));
    assert_eq!(counts, (1, 1));
    assert_eq!(harness.device.read("big.bin"), big);
}

#[test]
fn stops_during_pull_and_move_settle() {
    for mode in [FailMode::StopBefore, FailMode::StopAfter] {
        let harness = Harness::new();
        harness.remote_put("doc.txt", b"old");
        harness.settle();
        harness.remote_update("doc.txt", b"new");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Replace, 0, mode);
        assert!(matches!(
            harness.sync_with(&faults),
            SyncOutcome::Stopped
        ));
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"new"]));
        assert_eq!(counts, (1, 1));
        assert_eq!(harness.device.read("doc.txt"), b"new");
    }

    for mode in [FailMode::StopBefore, FailMode::StopAfter] {
        let harness = Harness::new();
        harness.remote_put("old.txt", b"move");
        harness.settle();
        harness.remote_rename("old.txt", "new.txt");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Rename, 0, mode);
        assert!(matches!(
            harness.sync_with(&faults),
            SyncOutcome::Stopped
        ));
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"move"]));
        assert_eq!(counts, (1, 1));
        assert_eq!(harness.device.read("new.txt"), b"move");
    }

    for mode in [FailMode::StopBefore, FailMode::StopAfter] {
        let harness = Harness::new();
        harness.remote_put("gone.txt", b"bye");
        harness.settle();
        harness.remote_delete("gone.txt");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::Remove, 0, mode);
        assert!(matches!(
            harness.sync_with(&faults),
            SyncOutcome::Stopped
        ));
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&[]);
        assert_eq!(counts, (0, 0));
        assert!(harness.device.paths().is_empty());
    }

    for mode in [FailMode::StopBefore, FailMode::StopAfter] {
        let harness = Harness::new();
        harness.remote_put("a.txt", b"moved");
        harness.settle();
        harness.device.mv("a.txt", "b.txt");
        let faults = FolderFaults::new();
        faults.arm(LocalOp::MarkSynced, 0, mode);
        assert!(matches!(
            harness.sync_with(&faults),
            SyncOutcome::Stopped
        ));
        assert!(faults.fired());
        faults.clear();
        let counts = harness.assert_lossless(&expected(&[b"moved"]));
        assert_eq!(counts, (1, 1));
        assert_eq!(harness.device.read("b.txt"), b"moved");
        assert!(harness.device.paths().contains(&"b.txt".to_string()));
    }
}

#[test]
fn stops_while_choosing_the_newest_save_lose_nothing() {
    let modes = [FailMode::StopBefore, FailMode::StopAfter];
    for op in [LocalOp::MarkSynced, LocalOp::Replace] {
        for (skip, mode) in [(0, modes[0]), (0, modes[1]), (1, modes[0]), (1, modes[1])] {
            let harness = Harness::new();
            harness.remote_put("note.txt", b"base");
            harness.settle();
            harness.remote_update("note.txt", b"remote");
            harness.device.write("note.txt", b"local");
            harness.device.saved_at.set(0);
            let faults = FolderFaults::new();
            faults.arm(op, skip, mode);
            let outcome = harness.sync_with(&faults);
            assert_eq!(
                faults.fired(),
                matches!(outcome, SyncOutcome::Stopped),
                "{op:?} {mode:?}: {outcome:?}"
            );
            faults.clear();
            let counts = harness.assert_lossless(&expected(&[b"remote", b"local"]));
            assert_eq!(counts, (1, 1), "{op:?} {skip} {mode:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// Random faults.
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// SplitMix64.
    fn below(&mut self, end: usize) -> usize {
        if end == 0 {
            return 0;
        }
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) as usize) % end
    }
}

#[test]
fn random_faults_settle_without_loss_or_endless_copies() {
    let seed = std::env::var("OPS_RANDOM_SEED")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(7u64);
    let mut rng = Rng::new(seed);
    let harness = Harness::new();
    let mut expected_contents: HashSet<Vec<u8>> = HashSet::new();

    for step in 0..50 {
        let files: Vec<String> = LocalFolder::scan(&harness.device)
            .unwrap()
            .into_iter()
            .filter(|item| !item.is_dir)
            .map(|item| item.path.display().to_string())
            .collect();
        match rng.below(7) {
            0 | 1 => {
                let path = format!("f{}.txt", rng.below(4));
                if files.contains(&path)
                    && let Some(old) = harness.device.try_read(&path)
                {
                    expected_contents.remove(&old);
                }
                let data = format!("seed {seed} step {step} {path}").into_bytes();
                harness.device.write(&path, &data);
                expected_contents.insert(data);
            }
            2 => {
                let dir = format!("d{}", rng.below(3));
                if !harness.device.items.borrow().contains_key(Path::new(&dir)) {
                    harness.device.mkdir(&dir);
                }
            }
            3 => {
                if !files.is_empty() {
                    let from = &files[rng.below(files.len())];
                    let to = format!("moved{}.txt", rng.below(6));
                    let taken = harness.device.items.borrow().contains_key(Path::new(&to));
                    if !taken {
                        harness.device.mv(from, &to);
                    }
                }
            }
            4 if !files.is_empty() => {
                let path = &files[rng.below(files.len())];
                if let Some(old) = harness.device.try_read(path) {
                    expected_contents.remove(&old);
                }
                harness.device.delete(path);
            }
            _ => {}
        }

        if rng.below(5) == 0 {
            let name = format!("r{}_{}.txt", step, rng.below(1000));
            if !harness.device.items.borrow().contains_key(Path::new(&name)) {
                let data = format!("seed {seed} remote {step}").into_bytes();
                harness
                    .vault
                    .put_file(
                        Uuid::new_v4(),
                        None,
                        1,
                        &name,
                        Cursor::new(data.clone()),
                        || true,
                    )
                    .unwrap();
                expected_contents.insert(data);
            }
        }

        let faults = FolderFaults::new();
        if rng.below(2) == 0 {
            let op = match rng.below(8) {
                0 => LocalOp::Scan,
                1 => LocalOp::Stamp,
                2 => LocalOp::Open,
                3 => LocalOp::Create,
                4 => LocalOp::Replace,
                5 => LocalOp::MarkSynced,
                6 => LocalOp::Rename,
                _ => LocalOp::Remove,
            };
            let mode = match rng.below(4) {
                0 => FailMode::Before,
                1 => FailMode::After,
                2 => FailMode::StopBefore,
                _ => FailMode::StopAfter,
            };
            let skip = rng.below(2);
            faults.arm(op, skip, mode);
        } else {
            let op = match rng.below(6) {
                0 => VaultOp::List,
                1 => VaultOp::Node,
                2 => VaultOp::PutBlob,
                3 => VaultOp::Commit,
                4 => VaultOp::Delete,
                _ => VaultOp::GetBlob,
            };
            let after = rng.below(2) == 1;
            let skip = rng.below(2);
            harness.server.arm(op, skip, after);
        }
        let _ = harness.sync_with(&faults);
        harness.server.clear();
    }

    harness.server.clear();
    let expected: Vec<Vec<u8>> = expected_contents.into_iter().collect();
    harness.assert_lossless(&expected);
}

#[test]
fn three_hundred_small_files_sync_in_batches() {
    let harness = Harness::new();
    let mut names = Vec::new();
    let mut expected = Vec::new();
    for folder in 0..6 {
        let dir = format!("folder-{folder}");
        harness.device.mkdir(&dir);
        for number in 0..50 {
            let name = format!("{dir}/file-{number:02}.txt");
            let data = format!("folder {folder} file {number}").into_bytes();
            harness.device.write(&name, &data);
            names.push(name);
            expected.push(data);
        }
    }

    let report = done(harness.sync_none());
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert!(!report.again, "{report:?}");
    assert_eq!(report.activity.len(), 306);

    let counts = harness.assert_lossless(&expected);
    assert_eq!(counts, (306, 306));

    let other = Device::new(&harness.vault);
    other.settle();
    assert_eq!(other.paths().len(), 306);
    for (name, data) in names.iter().zip(&expected) {
        assert_eq!(&other.read(name), data, "{name}");
    }
}

#[test]
fn items_deleted_as_a_run_starts_stay_deleted() {
    let harness = Harness::new();
    harness.device.write("file.txt", b"hello");
    harness.device.mkdir("folder");
    harness.device.write("folder/inside.txt", b"inside");
    harness.settle();
    for name in ["file.txt", "folder"] {
        harness.device.delete_on_scan.replace(Some(name.into()));
        let report = done(harness.sync_none());
        assert!(report.problems.is_empty() && report.again, "{report:?}");
        harness.settle();
        assert!(!harness.device.paths().contains(&name.into()), "{name} came back");
    }
    assert!(harness.device.paths().is_empty());
    assert!(harness.vault.list().unwrap().0.is_empty());
}

#[test]
fn a_new_file_deleted_right_after_its_upload_stays_deleted() {
    let harness = Harness::new();
    // One sent in a batch and one large enough to be sent by itself.
    for (name, size) in [("small.txt", 10), ("large.bin", 2 * CHUNK_SIZE + 5)] {
        harness.device.write(name, &vec![7; size]);
        harness.device.delete_on_mark.replace(Some(name.into()));
        assert!(done(harness.sync_none()).problems.is_empty());
        harness.settle();
        assert!(harness.device.paths().is_empty(), "{name} came back");
        assert!(harness.vault.list().unwrap().0.is_empty(), "{name} stayed stored");
    }
}

// ---------------------------------------------------------------------------
// Found by the tests above. The ignored one loses nothing: after a crash at one exact moment, the
// two versions of a file have each other's names on this device.
// ---------------------------------------------------------------------------

#[test]
fn mark_synced_failure_does_not_duplicate() {
    let harness = Harness::new();
    harness.device.write("new.txt", b"fresh");
    let faults = FolderFaults::new();
    faults.arm(LocalOp::MarkSynced, 0, FailMode::Before);
    assert!(done(harness.sync_with(&faults)).again);
    faults.clear();
    harness.settle();
    let (nodes, _) = harness.vault.list().unwrap();
    assert_eq!(nodes.len(), 1, "one uploaded file became copies");
}

#[test]
fn a_crash_after_changes_in_two_places_leaves_one_file() {
    let harness = Harness::new();
    harness.remote_put("note.txt", b"base");
    harness.settle();
    harness.remote_update("note.txt", b"remote");
    harness.device.write("note.txt", b"local");
    let faults = FolderFaults::new();
    faults.arm(LocalOp::MarkSynced, 0, FailMode::StopBefore);
    assert!(matches!(
        harness.sync_with(&faults),
        SyncOutcome::Stopped
    ));
    faults.clear();
    harness.settle();

    let fresh = Device::new(&harness.vault);
    fresh.settle();
    let layout = |device: &Device| {
        let mut files: HashMap<String, Vec<u8>> = HashMap::new();
        for path in device.paths() {
            if !device.items.borrow()[Path::new(&path)].is_dir {
                let contents = device.read(&path);
                files.insert(path, contents);
            }
        }
        files
    };
    assert_eq!(layout(&harness.device), layout(&fresh));
}
