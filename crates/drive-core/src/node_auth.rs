//! Authentication of node metadata against the storage server.
//!
//! Metadata is sealed to the vault's *public* PQ key, which the server stores. Sealing therefore
//! hides metadata from the server but does not stop it from creating its own. The tag added here is
//! keyed from the master key, which the server never has.

use uuid::Uuid;

use crate::{
    crypto::{node_metadata_aad, SecretKey},
    error::CoreError,
    tree::NodeKind,
};

/// Prefix of an authenticated metadata envelope: `[b"AU01"][32-byte BLAKE3 tag][sealed metadata]`.
pub const AUTH_ENVELOPE_MAGIC: &[u8; 4] = b"AU01";

const TAG_LEN: usize = blake3::OUT_LEN;
const KEY_CONTEXT: &str = "opsdesk-drive 2026-12 node metadata authentication v1";

/// Cleartext node fields the server could otherwise alter without detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeBinding {
    pub node_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub version: u64,
    pub kind: NodeKind,
}

/// Sealed metadata, labelled by whether it is proven to come from a holder of the master key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealedMetadata<'a> {
    Verified(&'a [u8]),
    /// No tag: written by a client that predates authentication, or forged by the server.
    /// These cases cannot be told apart.
    Unverified(&'a [u8]),
}

/// Prefix `sealed` with a tag binding it to `binding` under a key derived from `master_key`.
pub fn authenticate_metadata(
    master_key: &SecretKey,
    binding: &NodeBinding,
    sealed: &[u8],
) -> Vec<u8> {
    let tag = compute_tag(master_key, binding, sealed);
    let mut out = Vec::with_capacity(AUTH_ENVELOPE_MAGIC.len() + TAG_LEN + sealed.len());
    out.extend_from_slice(AUTH_ENVELOPE_MAGIC);
    out.extend_from_slice(tag.as_bytes());
    out.extend_from_slice(sealed);
    out
}

/// Check the tag on `raw` and return the sealed metadata inside.
///
/// Fails with [`CoreError::AuthenticationFailed`] if a tag is present but wrong. Callers must not
/// treat [`SealedMetadata::Unverified`] as genuine: the server can always strip the tag.
pub fn verify_metadata<'a>(
    master_key: &SecretKey,
    binding: &NodeBinding,
    raw: &'a [u8],
) -> Result<SealedMetadata<'a>, CoreError> {
    let Some(rest) = raw.strip_prefix(AUTH_ENVELOPE_MAGIC.as_slice()) else {
        return Ok(SealedMetadata::Unverified(raw));
    };
    let (tag, sealed) = rest
        .split_first_chunk::<TAG_LEN>()
        .ok_or(CoreError::AuthenticationFailed)?;
    // `blake3::Hash` equality is constant-time.
    if compute_tag(master_key, binding, sealed) != blake3::Hash::from_bytes(*tag) {
        return Err(CoreError::AuthenticationFailed);
    }
    Ok(SealedMetadata::Verified(sealed))
}

/// Every field before `sealed` has a fixed length, so the encoding is unambiguous.
fn compute_tag(master_key: &SecretKey, binding: &NodeBinding, sealed: &[u8]) -> blake3::Hash {
    let key = SecretKey::from_bytes(blake3::derive_key(KEY_CONTEXT, master_key.as_bytes()));
    let mut hasher = blake3::Hasher::new_keyed(key.as_bytes());
    hasher.update(&node_metadata_aad(
        binding.node_id,
        binding.version,
        binding.kind.as_u8(),
    ));
    hasher.update(&[u8::from(binding.parent_id.is_some())]);
    hasher.update(binding.parent_id.unwrap_or(Uuid::nil()).as_bytes());
    hasher.update(sealed);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::generate_key;

    #[test]
    fn tag_covers_every_field_and_needs_the_master_key() {
        let key = generate_key();
        let binding = NodeBinding {
            node_id: Uuid::new_v4(),
            parent_id: None,
            version: 1,
            kind: NodeKind::File,
        };
        let raw = authenticate_metadata(&key, &binding, b"sealed");
        assert_eq!(
            verify_metadata(&key, &binding, &raw).unwrap(),
            SealedMetadata::Verified(b"sealed")
        );

        let rejected = |key: &SecretKey, binding: &NodeBinding, raw: &[u8]| {
            matches!(
                verify_metadata(key, binding, raw),
                Err(CoreError::AuthenticationFailed)
            )
        };
        assert!(rejected(&generate_key(), &binding, &raw));
        for altered in [
            NodeBinding { node_id: Uuid::new_v4(), ..binding },
            NodeBinding { parent_id: Some(Uuid::new_v4()), ..binding },
            NodeBinding { parent_id: Some(Uuid::nil()), ..binding },
            NodeBinding { version: 2, ..binding },
            NodeBinding { kind: NodeKind::Directory, ..binding },
        ] {
            assert!(rejected(&key, &altered, &raw), "accepted {altered:?}");
        }
        for i in AUTH_ENVELOPE_MAGIC.len()..raw.len() {
            let mut flipped = raw.clone();
            flipped[i] ^= 1;
            assert!(rejected(&key, &binding, &flipped), "accepted flip at {i}");
        }
        assert!(rejected(&key, &binding, &raw[..AUTH_ENVELOPE_MAGIC.len() + 5]));

        // A stripped tag is never reported as verified.
        assert_eq!(
            verify_metadata(&key, &binding, b"sealed").unwrap(),
            SealedMetadata::Unverified(b"sealed")
        );
    }
}
