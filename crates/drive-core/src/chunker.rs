use std::io::{self, Read, Write};

use crate::{
    crypto::{decrypt_bytes, encrypt_bytes, KEY_LEN},
    error::CoreError,
};

/// Fixed plaintext chunk size: 1 MiB.
pub const CHUNK_SIZE: usize = 1024 * 1024;

/// A single encrypted chunk produced by streaming a reader through [`ChunkEncryptor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedChunk {
    pub chunk_index: u32,
    pub plaintext_len: usize,
    pub ciphertext: Vec<u8>,
}

/// Summary produced once a plaintext stream has been chunked and encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkStreamSummary {
    pub size_bytes: u64,
    pub chunk_count: u32,
    pub blake3_hash: String,
}

/// Output of [`encrypt_stream`]: ordered `(chunk_index, encrypted_bytes)` pairs plus
/// plaintext BLAKE3 digest and total byte count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedStream {
    pub chunks: Vec<(u32, Vec<u8>)>,
    pub blake3_hash: String,
    pub size_bytes: u64,
}

/// Read up to [`CHUNK_SIZE`] bytes from `reader`, retrying short reads until either
/// a full 1 MiB chunk is accumulated or EOF is reached.
///
/// Returns `Ok(None)` when at EOF with zero bytes read.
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

/// Encrypt a single plaintext chunk using `file_key` and a fresh random 12-byte nonce.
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

/// Streaming chunk encryptor operating on any [`Read`] source without buffering the entire input.
///
/// Splits input into fixed 1 MiB chunks, encrypts each with `file_key` + fresh 12-byte nonce,
/// and incrementally hashes the plaintext with BLAKE3.
pub struct ChunkEncryptor<R: Read> {
    reader: R,
    file_key: [u8; KEY_LEN],
    hasher: blake3::Hasher,
    next_index: u32,
    size_bytes: u64,
}

impl<R: Read> ChunkEncryptor<R> {
    pub fn new(reader: R, file_key: [u8; KEY_LEN]) -> Self {
        Self {
            reader,
            file_key,
            hasher: blake3::Hasher::new(),
            next_index: 0,
            size_bytes: 0,
        }
    }

    /// Read and encrypt the next 1 MiB chunk, updating the running plaintext BLAKE3 hash.
    pub fn next_chunk(&mut self) -> Result<Option<EncryptedChunk>, CoreError> {
        let Some(plaintext) = read_next_chunk(&mut self.reader)? else {
            return Ok(None);
        };

        self.hasher.update(&plaintext);
        let plaintext_len = plaintext.len();
        self.size_bytes += plaintext_len as u64;

        let ciphertext = encrypt_chunk(&self.file_key, &plaintext)?;
        let chunk_index = self.next_index;
        self.next_index = self
            .next_index
            .checked_add(1)
            .ok_or(CoreError::EncryptionFailed)?;

        Ok(Some(EncryptedChunk {
            chunk_index,
            plaintext_len,
            ciphertext,
        }))
    }

    /// Finalize the stream and return total plaintext bytes, chunk count, and hex BLAKE3 hash.
    pub fn finish(self) -> ChunkStreamSummary {
        ChunkStreamSummary {
            size_bytes: self.size_bytes,
            chunk_count: self.next_index,
            blake3_hash: self.hasher.finalize().to_hex().to_string(),
        }
    }
}

/// Encrypt a [`Read`] stream into an ordered sequence of `(chunk_index, encrypted_bytes)` while
/// computing the plaintext BLAKE3 hash and total byte count.
pub fn encrypt_stream<R: Read>(
    reader: R,
    file_key: &[u8; KEY_LEN],
) -> Result<EncryptedStream, CoreError> {
    let mut encryptor = ChunkEncryptor::new(reader, *file_key);
    let mut chunks = Vec::new();

    while let Some(chunk) = encryptor.next_chunk()? {
        chunks.push((chunk.chunk_index, chunk.ciphertext));
    }

    let summary = encryptor.finish();
    Ok(EncryptedStream {
        chunks,
        blake3_hash: summary.blake3_hash,
        size_bytes: summary.size_bytes,
    })
}

/// Decrypt an ordered iterator of encrypted chunks into `writer` while verifying that the
/// reconstructed plaintext BLAKE3 digest matches `expected_blake3_hash`.
///
/// Returns the total plaintext byte count written on success, or [`CoreError::IntegrityMismatch`]
/// if the computed BLAKE3 digest does not match `expected_blake3_hash`.
pub fn decrypt_stream<I, B, W>(
    chunks: I,
    file_key: &[u8; KEY_LEN],
    expected_blake3_hash: &str,
    writer: &mut W,
) -> Result<u64, CoreError>
where
    I: IntoIterator<Item = B>,
    B: AsRef<[u8]>,
    W: Write,
{
    let mut hasher = blake3::Hasher::new();
    let mut total_bytes: u64 = 0;

    for chunk in chunks {
        let plaintext = decrypt_chunk(file_key, chunk.as_ref())?;
        hasher.update(&plaintext);
        writer.write_all(&plaintext)?;
        total_bytes += plaintext.len() as u64;
    }

    writer.flush()?;

    let actual_hash = hasher.finalize().to_hex().to_string();
    if actual_hash != expected_blake3_hash {
        return Err(CoreError::IntegrityMismatch {
            expected: expected_blake3_hash.to_string(),
            actual: actual_hash,
        });
    }

    Ok(total_bytes)
}
