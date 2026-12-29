//! Reads any part of a file without the rest of it, for playing a video while it arrives. Nothing is
//! written to disk.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
};

use drive_core::{FileMetadata, CHUNK_SIZE};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    check_response, open_verified_file_metadata, parallel, parse_uuid, ChunkRefDto, DriveClient, DriveError,
    NodeResponse, NODE_REQUEST_TIMEOUT,
};

/// Decrypted pieces kept in memory.
const KEPT: usize = 8;
/// Pieces fetched at once while reading on from one place.
const AHEAD: u32 = 4;
/// Most bytes for one read.
const MAX_READ: u32 = 4 * 1024 * 1024;

type Piece = Arc<Zeroizing<Vec<u8>>>;

/// A file that is open for reading. Each piece is bound to its file, version and place, so the server
/// cannot change or swap one. The hash of the whole file is only checked by a download.
#[derive(uniffi::Object)]
pub struct OpenFile {
    client: Arc<DriveClient>,
    node_id: Uuid,
    version: u64,
    metadata: FileMetadata,
    blobs: Vec<Uuid>,
    pieces: Mutex<VecDeque<(u32, Piece)>>,
}

#[uniffi::export]
impl DriveClient {
    /// Opens a file to read parts of it.
    pub fn open_file(self: Arc<Self>, node_id: String) -> Result<Arc<OpenFile>, DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let url = format!("{}/api/v1/nodes/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).timeout(NODE_REQUEST_TIMEOUT).send()?;
        let node: NodeResponse = check_response(resp)?.json()?;
        if node.id != parsed_id || node.is_dir {
            return Err(damaged("the server returned something else than this file"));
        }
        let version =
            u64::try_from(node.version).map_err(|_| damaged("negative node version from server"))?;
        let metadata = open_verified_file_metadata(&vault, &node)?;
        let blobs = pieces_of(&metadata, node.chunks)?;
        Ok(Arc::new(OpenFile {
            client: self,
            node_id: parsed_id,
            version,
            metadata,
            blobs,
            pieces: Mutex::default(),
        }))
    }
}

impl OpenFile {
    pub(crate) fn name(&self) -> &str {
        &self.metadata.name
    }

    pub(crate) fn mime_type(&self) -> &str {
        &self.metadata.mime_type
    }
}

#[uniffi::export]
impl OpenFile {
    pub fn size_bytes(&self) -> u64 {
        self.metadata.size_bytes
    }

    /// Up to `length` bytes from `offset`. Fewer at the end of a piece, and none at the end of the file.
    pub fn read(&self, offset: u64, length: u32) -> Result<Vec<u8>, DriveError> {
        if offset >= self.metadata.size_bytes || length == 0 {
            return Ok(Vec::new());
        }
        let index = u32::try_from(offset / CHUNK_SIZE as u64)
            .map_err(|_| damaged("the file is too large for this device"))?;
        let piece = self.piece(index)?;
        let start = (offset % CHUNK_SIZE as u64) as usize;
        let end = piece.len().min(start + length.min(MAX_READ) as usize);
        Ok(piece[start..end].to_vec())
    }
}

impl OpenFile {
    fn kept(&self, index: u32) -> Option<Piece> {
        let pieces = self.pieces.lock().unwrap_or_else(PoisonError::into_inner);
        pieces.iter().find(|(at, _)| *at == index).map(|(_, piece)| Arc::clone(piece))
    }

    fn piece(&self, index: u32) -> Result<Piece, DriveError> {
        if let Some(piece) = self.kept(index) {
            return Ok(piece);
        }
        // Someone who jumps around only needs the one piece, and soon.
        let reading_on = index > 0 && self.kept(index - 1).is_some();
        let last = self.blobs.len() as u32;
        let mut wanted = index..last.min(index + if reading_on { AHEAD } else { 1 });
        let mut first = None;
        parallel::in_order(
            AHEAD as usize,
            || Ok(wanted.find(|at| self.kept(*at).is_none())),
            |at| {
                let sealed = self.client.get_blob(self.blobs[at as usize])?;
                open_piece(&self.metadata, self.node_id, self.version, at, &sealed).map(|piece| (at, piece))
            },
            |(at, piece)| {
                let piece = Arc::new(piece);
                if at == index {
                    first = Some(Arc::clone(&piece));
                }
                let mut pieces = self.pieces.lock().unwrap_or_else(PoisonError::into_inner);
                if pieces.len() >= KEPT {
                    pieces.pop_front();
                }
                pieces.push_back((at, piece));
                Ok::<(), DriveError>(())
            },
        )?;
        // Another thread may have fetched it in the meantime.
        first.or_else(|| self.kept(index)).ok_or_else(|| damaged("a piece of the file is missing"))
    }
}

/// The blobs in order, if there are exactly as many as a file of this size has.
fn pieces_of(metadata: &FileMetadata, mut chunks: Vec<ChunkRefDto>) -> Result<Vec<Uuid>, DriveError> {
    chunks.sort_by_key(|chunk| chunk.chunk_index);
    let complete = chunks.len() as u64 == metadata.size_bytes.div_ceil(CHUNK_SIZE as u64)
        && chunks.iter().enumerate().all(|(at, chunk)| i64::from(chunk.chunk_index) == at as i64);
    if !complete {
        return Err(damaged("the server does not have the whole file"));
    }
    Ok(chunks.into_iter().map(|chunk| chunk.blob_id).collect())
}

fn open_piece(
    metadata: &FileMetadata,
    node_id: Uuid,
    version: u64,
    index: u32,
    sealed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, DriveError> {
    let piece = Zeroizing::new(metadata.open_piece(node_id, version, index, sealed)?);
    let left = metadata.size_bytes - u64::from(index) * CHUNK_SIZE as u64;
    if piece.len() as u64 != left.min(CHUNK_SIZE as u64) {
        return Err(damaged("a piece of the file has the wrong size"));
    }
    Ok(piece)
}

fn damaged(message: &str) -> DriveError {
    DriveError::Integrity { message: message.to_string() }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        io::{Read, Write},
        net::TcpListener,
    };

    use drive_core::{encrypt_chunk, generate_key};

    use super::*;

    fn metadata(size: usize) -> FileMetadata {
        FileMetadata {
            name: "film.mp4".to_string(),
            size_bytes: size as u64,
            mime_type: "video/mp4".to_string(),
            file_key: generate_key(),
            blake3_hash: String::new(),
            content_version: None,
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            other: Default::default(),
        }
    }

    /// Answers each request for a blob, as the server does.
    fn serve(blobs: HashMap<String, Vec<u8>>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    request.push(byte[0]);
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let Some(id) = request.split(' ').nth(1).and_then(|path| path.rsplit('/').next()) else {
                    continue;
                };
                log.lock().unwrap().push(id.to_string());
                let body = &blobs[id];
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(body));
            }
        });
        (address, asked)
    }

    fn open(contents: &[u8]) -> (OpenFile, Arc<Mutex<Vec<String>>>) {
        let (metadata, node_id) = (metadata(contents.len()), Uuid::new_v4());
        let mut stored = HashMap::new();
        let mut blobs = Vec::new();
        for (at, part) in contents.chunks(CHUNK_SIZE).enumerate() {
            let id = Uuid::new_v4();
            let sealed = encrypt_chunk(&metadata.file_key, node_id, at as u32, 3, part).unwrap();
            stored.insert(id.to_string(), sealed);
            blobs.push(id);
        }
        let (address, asked) = serve(stored);
        let client = DriveClient::new(address, None, "password".into()).unwrap();
        (OpenFile { client, node_id, version: 3, metadata, blobs, pieces: Mutex::default() }, asked)
    }

    #[test]
    fn reads_any_part_and_fetches_only_what_it_needs() {
        let contents: Vec<u8> = (0..12 * CHUNK_SIZE + 77).map(|i| (i % 251) as u8).collect();
        let (file, asked) = open(&contents);

        // Jumping around: one piece each, and a second look at it is free.
        let near_end = 11 * CHUNK_SIZE as u64 + 10;
        for _ in 0..2 {
            assert_eq!(file.read(near_end, 100).unwrap(), contents[near_end as usize..][..100]);
        }
        assert_eq!(asked.lock().unwrap().len(), 1);

        // From start to end, as a player does.
        let mut read = Vec::new();
        loop {
            let part = file.read(read.len() as u64, 300_000).unwrap();
            if part.is_empty() {
                break;
            }
            read.extend(part);
        }
        assert!(read == contents);
        assert!(file.pieces.lock().unwrap().len() <= KEPT);
        assert!(asked.lock().unwrap().len() <= 15);
        assert!(file.read(contents.len() as u64 + 5, 10).unwrap().is_empty());
    }

    #[test]
    fn refuses_swapped_cut_and_missing_pieces() {
        let contents = vec![7; 2 * CHUNK_SIZE + 5];
        let (mut file, _) = open(&contents);
        file.blobs.swap(0, 1);
        assert!(matches!(file.read(0, 10), Err(DriveError::Crypto { .. })));

        let (metadata, id) = (metadata(CHUNK_SIZE + 5), Uuid::new_v4());
        let short = encrypt_chunk(&metadata.file_key, id, 0, 1, b"short").unwrap();
        assert!(matches!(open_piece(&metadata, id, 1, 0, &short), Err(DriveError::Integrity { .. })));

        let chunk = |chunk_index| ChunkRefDto { chunk_index, blob_id: Uuid::new_v4(), size_bytes: 1 };
        assert_eq!(pieces_of(&metadata, vec![chunk(1), chunk(0)]).unwrap().len(), 2);
        for wrong in [vec![chunk(0)], vec![chunk(0), chunk(2)], vec![chunk(0), chunk(0)]] {
            assert!(pieces_of(&metadata, wrong).is_err());
        }
    }
}
