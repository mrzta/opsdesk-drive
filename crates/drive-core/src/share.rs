//! Public links. The link's own key opens a payload with the file's key, so the server that serves
//! the link learns neither.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};

use crate::{encode_b64, encrypt_bytes_with_aad, error::CoreError, generate_key, FileMetadata};

const PAYLOAD_AAD: &[u8] = b"opsdesk-share-payload-v1";

/// What the share page needs to decrypt the file. `static/share.html` reads the same fields.
#[derive(Serialize, Deserialize)]
struct SharePayload {
    file_key_b64: String,
    name: String,
    size_bytes: u64,
    mime_type: String,
    chunk_version: u64,
}

/// A file's payload for the server, and the key that goes into the link after the `#`.
pub struct SealedShare {
    pub encrypted_payload_b64: String,
    pub link_key: String,
}

pub fn seal_share(metadata: &FileMetadata, node_version: u64) -> Result<SealedShare, CoreError> {
    let key = generate_key();
    let payload = serde_json::to_vec(&SharePayload {
        file_key_b64: encode_b64(metadata.file_key.as_bytes()),
        name: metadata.name.clone(),
        size_bytes: metadata.size_bytes,
        mime_type: metadata.mime_type.clone(),
        chunk_version: metadata.chunk_version(node_version),
    })?;
    Ok(SealedShare {
        encrypted_payload_b64: encode_b64(&encrypt_bytes_with_aad(&key, &payload, PAYLOAD_AAD)?),
        link_key: URL_SAFE_NO_PAD.encode(key.as_bytes()),
    })
}
