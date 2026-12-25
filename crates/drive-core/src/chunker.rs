use std::io::{self, Read};

use crate::{
    crypto::{decrypt_bytes, encrypt_bytes, KEY_LEN},
    error::CoreError,
};

/// Fixed plaintext chunk size: 1 MiB.
pub const CHUNK_SIZE: usize = 1024 * 1024;

/// A single encrypted chunk produced by streaming a file through [`ChunkEncryptor`].
#[derive(Debug, Clone)]
pub struct EncryptedChunk {
    pub chunk_index: i32,
    pub plaintext_len: usize,
    pub ciphertext: Vec<u8>,
}

/// Summary returned after finishing a [`ChunkEncryptor`] stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkStreamSummary {
    pub total_plaintext_bytes: u64,
    pub chunk_count: i32,
    pub blake3_hash: String,
}

/// Read up to [`CHUNK_SIZE`] bytes from `reader`, looping on short reads until either
/// a full 1 MiB chunk is accumulated or EOF is reached.
///
/// Returns `Ok(None)` when already at EOF with zero bytes read.
pub fn read_next_chunk<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut filled = 0;

    while filled < CHUNK_SIZE {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }

    if filled == 0 {
        return Ok(None);
    }

    buf.truncate(filled);
    Ok(Some(buf))
}

/// Encrypt a single plaintext chunk with `file_key` and a fresh random 12-byte nonce.
pub fn encrypt_chunk(file_key: &[u8; KEY_LEN], plaintext: &[u8]) -> Result<Vec<u8>, CoreError> {
    encrypt_bytes(file_key, plaintext)
}

/// Decrypt a single chunk encrypted by [`encrypt_chunk`].
pub fn decrypt_chunk(file_key: &[u8; KEY_LEN], encrypted: &[u8]) -> Result<Vec<u8>, CoreError> {
    decrypt_bytes(file_key, encrypted)
}

/// Compute the lowercase hex BLAKE3 digest of an in-memory byte slice.
pub fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// Streaming chunker that splits a [`Read`] source into fixed 1 MiB chunks, encrypts each chunk
/// with a per-file key and fresh nonce, and incrementally computes a plaintext BLAKE3 digest.
pub struct ChunkEncryptor<R: Read> {
    reader: R,
    file_key: [u8; KEY_LEN],
    hasher: blake3::Hasher,
    next_index: i32,
    total_plaintext_bytes: u64,
}

impl<R: Read> ChunkEncryptor<R> {
    pub fn new(reader: R, file_key: [u8; KEY_LEN]) -> Self {
        Self {
            reader,
            file_key,
            hasher: blake3::Hasher::new(),
            next_index: 0,
            total_plaintext_bytes: 0,
        }
    }

    /// Read and encrypt the next 1 MiB chunk, updating the running plaintext BLAKE3 hash.
    pub fn next_chunk(&mut self) -> Result<Option<EncryptedChunk>, CoreError> {
        let Some(plaintext) = read_next_chunk(&mut self.reader)? else {
            return Ok(None);
        };

        self.hasher.update(&plaintext);
        let plaintext_len = plaintext.len();
        self.total_plaintext_bytes += plaintext_len as u64;

        let ciphertext = encrypt_chunk(&self.file_key, &plaintext)?;
        let chunk_index = self.next_index;
        self.next_index = self
            .next_index
            .checked_add(1)
            .ok_or_else(|| CoreError::EncryptionFailed)?;

        Ok(Some(EncryptedChunk {
            chunk_index,
            plaintext_len,
            ciphertext,
        }))
    }

    /// Finalize the stream and return total plaintext bytes, chunk count, and hex BLAKE3 digest.
    pub fn finish(self) -> ChunkStreamSummary {
        ChunkStreamSummary {
            total_plaintext_bytes: self.total_plaintext_bytes,
            chunk_count: self.next_index,
            blake3_hash: self.hasher.finalize().to_hex().to_string(),
        }
    }
}
