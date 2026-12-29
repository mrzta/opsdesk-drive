//! Small pictures of photos and videos, sealed for the owner's other devices.
//!
//! The key comes from the file's own key and what is in the file, so a preview opens for exactly these
//! contents. After new contents, the server can only withhold it, not pass off the old one.

use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{decrypt_bytes_with_aad, encrypt_bytes_with_aad, SecretKey},
    error::CoreError,
};

const KEY_CONTEXT: &str = "opsdesk-drive 2026-12-29 photo preview v1";
const AAD_DOMAIN: &[u8] = b"opsdesk-photo-preview-v1";
/// Sizes are rounded up to this, as the exact one could tell pictures apart.
const STEP: usize = 4 * 1024;
const LENGTH: usize = 4;
/// In bytes, for one picture.
pub const LARGEST_PREVIEW: usize = 64 * 1024 - LENGTH;

#[derive(Clone)]
pub struct PreviewKey(SecretKey);

impl PreviewKey {
    /// `content` is the BLAKE3 hash of the file.
    pub fn new(file_key: &SecretKey, content: &[u8; 32]) -> Self {
        let mut from = Zeroizing::new([0u8; 64]);
        from[..32].copy_from_slice(file_key.as_bytes());
        from[32..].copy_from_slice(content);
        Self(SecretKey::from_bytes(blake3::derive_key(KEY_CONTEXT, &from[..])))
    }

    pub fn seal(&self, node_id: Uuid, picture: &[u8]) -> Result<Vec<u8>, CoreError> {
        if picture.is_empty() || picture.len() > LARGEST_PREVIEW {
            return Err(CoreError::InvalidPreviewSize(picture.len()));
        }
        let mut padded = Zeroizing::new(vec![0; (LENGTH + picture.len()).next_multiple_of(STEP)]);
        padded[..LENGTH].copy_from_slice(&(picture.len() as u32).to_be_bytes());
        padded[LENGTH..LENGTH + picture.len()].copy_from_slice(picture);
        encrypt_bytes_with_aad(&self.0, &padded, &aad(node_id))
    }

    pub fn open(&self, node_id: Uuid, sealed: &[u8]) -> Result<Vec<u8>, CoreError> {
        let padded = Zeroizing::new(decrypt_bytes_with_aad(&self.0, sealed, &aad(node_id))?);
        padded
            .split_first_chunk::<LENGTH>()
            .and_then(|(length, rest)| rest.get(..u32::from_be_bytes(*length) as usize))
            .map(<[u8]>::to_vec)
            .ok_or(CoreError::AuthenticationFailed)
    }
}

fn aad(node_id: Uuid) -> Vec<u8> {
    [AAD_DOMAIN, node_id.as_bytes()].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_opens_only_for_its_file_and_contents() {
        let (file_key, id) = (SecretKey::generate(), Uuid::new_v4());
        let key = PreviewKey::new(&file_key, &[1; 32]);
        let sealed = key.seal(id, b"picture").unwrap();
        assert_eq!(key.open(id, &sealed).unwrap(), b"picture");
        assert!(key.open(Uuid::new_v4(), &sealed).is_err());
        assert!(PreviewKey::new(&file_key, &[2; 32]).open(id, &sealed).is_err());
        assert!(PreviewKey::new(&SecretKey::generate(), &[1; 32]).open(id, &sealed).is_err());
        // The size says little.
        assert_eq!(sealed.len(), key.seal(id, &[7; 4000]).unwrap().len());
        assert!(key.seal(id, b"").is_err());
        assert!(key.seal(id, &vec![0; LARGEST_PREVIEW + 1]).is_err());
        let largest = key.seal(id, &vec![9; LARGEST_PREVIEW]).unwrap();
        assert!(largest.len() < 64 * 1024 + 256);
        assert_eq!(key.open(id, &largest).unwrap().len(), LARGEST_PREVIEW);
    }
}
