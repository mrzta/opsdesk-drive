use std::io::{self, Read, Write};

use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{chunk_aad, decrypt_bytes_with_aad, encrypt_bytes_with_aad, SecretKey},
    error::CoreError,
    piece_hashes::{PieceHasher, PieceHashes},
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
    pub piece_hashes: PieceHashes,
}

/// Output of [`encrypt_stream`]: ordered `(chunk_index, encrypted_bytes)` pairs plus
/// plaintext BLAKE3 digest and total byte count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedStream {
    pub chunks: Vec<(u32, Vec<u8>)>,
    pub blake3_hash: String,
    pub size_bytes: u64,
}

/// Fill `buf` up to `buf.len()` bytes from `reader`, retrying on `Interrupted` and short reads
/// until either the buffer is completely filled or EOF is reached.
///
/// Returns the number of bytes read (`0` indicates EOF).
pub fn read_chunk_into<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;

    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }

    Ok(filled)
}

/// Encrypt a single plaintext chunk using `file_key` with AAD bound to
/// `(node_id || chunk_index || file_version)`.
pub fn encrypt_chunk(
    file_key: &SecretKey,
    node_id: Uuid,
    chunk_index: u32,
    file_version: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let aad = chunk_aad(node_id, chunk_index, file_version);
    encrypt_bytes_with_aad(file_key, plaintext, &aad)
}

/// Decrypt a single chunk encrypted by [`encrypt_chunk`], verifying AAD binding to
/// `(node_id || chunk_index || file_version)`.
pub fn decrypt_chunk(
    file_key: &SecretKey,
    node_id: Uuid,
    chunk_index: u32,
    file_version: u64,
    encrypted: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let aad = chunk_aad(node_id, chunk_index, file_version);
    decrypt_bytes_with_aad(file_key, encrypted, &aad)
}

/// Decrypt a chunk of a stored file. Tries the version the metadata names, then older ones:
/// releases up to 0.1.15 renamed files without noting which version their chunks belong to.
pub fn decrypt_stored_chunk(
    file_key: &SecretKey,
    node_id: Uuid,
    chunk_index: u32,
    chunk_version: u64,
    encrypted: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let first = decrypt_chunk(file_key, node_id, chunk_index, chunk_version, encrypted);
    if first.is_ok() {
        return first;
    }
    // The key belongs to one file only, so an older version that fits is the same contents.
    (1..chunk_version)
        .rev()
        .take(100)
        .find_map(|older| decrypt_chunk(file_key, node_id, chunk_index, older, encrypted).ok())
        .map_or(first, Ok)
}

/// Compute the lowercase hex BLAKE3 digest of an in-memory byte slice.
pub fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// Bounded-memory streaming chunk encryptor operating on any [`Read`] source.
///
/// Allocates a single reusable `1 MiB` [`Zeroizing`] plaintext buffer so arbitrarily large streams
/// are encrypted in constant O(1 MiB) memory and wiped on drop.
pub struct ChunkEncryptor<R: Read> {
    reader: R,
    file_key: SecretKey,
    node_id: Uuid,
    file_version: u64,
    buf: Zeroizing<Vec<u8>>,
    hasher: PieceHasher,
    next_index: u32,
    size_bytes: u64,
}

impl<R: Read> ChunkEncryptor<R> {
    pub fn new(reader: R, file_key: SecretKey, node_id: Uuid, file_version: u64) -> Self {
        Self {
            reader,
            file_key,
            node_id,
            file_version,
            buf: Zeroizing::new(vec![0u8; CHUNK_SIZE]),
            hasher: PieceHasher::default(),
            next_index: 0,
            size_bytes: 0,
        }
    }

    /// Read and encrypt the next 1 MiB chunk into the reusable buffer, updating the running
    /// plaintext BLAKE3 hash.
    pub fn next_chunk(&mut self) -> Result<Option<EncryptedChunk>, CoreError> {
        let filled = read_chunk_into(&mut self.reader, self.buf.as_mut_slice())?;
        if filled == 0 {
            return Ok(None);
        }

        let plaintext = &self.buf[..filled];
        self.hasher.add(plaintext);
        self.size_bytes += filled as u64;

        let chunk_index = self.next_index;
        let ciphertext = encrypt_chunk(
            &self.file_key,
            self.node_id,
            chunk_index,
            self.file_version,
            plaintext,
        )?;

        self.next_index = self
            .next_index
            .checked_add(1)
            .ok_or(CoreError::EncryptionFailed)?;

        Ok(Some(EncryptedChunk {
            chunk_index,
            plaintext_len: filled,
            ciphertext,
        }))
    }

    /// Finalize the stream and return total plaintext bytes, chunk count, and hex BLAKE3 hash.
    pub fn finish(self) -> ChunkStreamSummary {
        ChunkStreamSummary {
            size_bytes: self.size_bytes,
            chunk_count: self.next_index,
            blake3_hash: self.hasher.hash().to_hex().to_string(),
            piece_hashes: self.hasher.finish(),
        }
    }
}

/// Stream-encrypt a [`Read`] source using a single reusable 1 MiB buffer, invoking `on_chunk` for
/// each encrypted chunk without buffering the full file in RAM.
pub fn encrypt_stream_each<R, F>(
    reader: R,
    file_key: &SecretKey,
    node_id: Uuid,
    file_version: u64,
    mut on_chunk: F,
) -> Result<ChunkStreamSummary, CoreError>
where
    R: Read,
    F: FnMut(EncryptedChunk) -> Result<(), CoreError>,
{
    let mut encryptor = ChunkEncryptor::new(reader, file_key.clone(), node_id, file_version);
    while let Some(chunk) = encryptor.next_chunk()? {
        on_chunk(chunk)?;
    }
    Ok(encryptor.finish())
}

/// Encrypt a [`Read`] stream into an ordered sequence of `(chunk_index, encrypted_bytes)` while
/// computing the plaintext BLAKE3 hash and total byte count.
pub fn encrypt_stream<R: Read>(
    reader: R,
    file_key: &SecretKey,
    node_id: Uuid,
    file_version: u64,
) -> Result<EncryptedStream, CoreError> {
    let mut chunks = Vec::new();
    let summary = encrypt_stream_each(reader, file_key, node_id, file_version, |chunk| {
        chunks.push((chunk.chunk_index, chunk.ciphertext));
        Ok(())
    })?;

    Ok(EncryptedStream {
        chunks,
        blake3_hash: summary.blake3_hash,
        size_bytes: summary.size_bytes,
    })
}

/// Decrypt an ordered iterator of encrypted chunks into `writer` one chunk at a time, verifying
/// per-chunk AAD `(node_id || chunk_index || file_version)` and full plaintext BLAKE3 integrity.
///
/// Each decrypted chunk buffer is zeroized immediately after writing so plaintext does not linger
/// in memory.
pub fn decrypt_stream<I, B, W>(
    chunks: I,
    file_key: &SecretKey,
    node_id: Uuid,
    file_version: u64,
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

    for (idx, chunk) in chunks.into_iter().enumerate() {
        let chunk_index = u32::try_from(idx).map_err(|_| CoreError::AuthenticationFailed)?;
        let plaintext = Zeroizing::new(decrypt_chunk(
            file_key,
            node_id,
            chunk_index,
            file_version,
            chunk.as_ref(),
        )?);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_renamed_by_an_older_release_still_opens() {
        let (key, other) = (crate::generate_key(), crate::generate_key());
        let id = Uuid::new_v4();
        let sealed = encrypt_chunk(&key, id, 0, 2, b"kept").unwrap();
        assert!(decrypt_chunk(&key, id, 0, 5, &sealed).is_err());
        assert_eq!(decrypt_stored_chunk(&key, id, 0, 5, &sealed).unwrap(), b"kept");
        // Never a newer version, another place in the file, another file or another key.
        assert!(decrypt_stored_chunk(&key, id, 0, 1, &sealed).is_err());
        assert!(decrypt_stored_chunk(&key, id, 1, 5, &sealed).is_err());
        assert!(decrypt_stored_chunk(&key, Uuid::new_v4(), 0, 5, &sealed).is_err());
        assert!(decrypt_stored_chunk(&other, id, 0, 5, &sealed).is_err());
    }
}
