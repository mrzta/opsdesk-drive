//! What the members of a shared folder keep sealed, and the link that lets one person in. The link has a secret
//! that the server never sees, from which come two things: what opens the folder's key, and what proves to the
//! server that somebody has the link.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{decode_b64, decrypt_bytes_with_aad, encode_b64, encrypt_bytes_with_aad, fill_os_random, SecretKey, KEY_LEN},
    metadata::{pad_metadata, unpad_metadata},
    CoreError,
};

const KEY_CONTEXT: &str = "opsdesk-drive 2026-12-31 shared folder invitation, key v1";
const PROOF_CONTEXT: &str = "opsdesk-drive 2026-12-31 shared folder invitation, proof v1";
const MARK_CONTEXT: &str = "opsdesk-drive 2027-01-01 shared folder key, mark v1";

/// Everything sealed here says what it is and for which folder, so that the server cannot swap two.
fn aad(what: &str, folder: Uuid) -> Vec<u8> {
    format!("opsdesk-drive v1 shared-folder {what}:{folder}").into_bytes()
}

/// Filled up, so that its length does not show.
pub fn seal_folder_name(key: &SecretKey, what: &str, folder: Uuid, name: &str) -> Result<String, CoreError> {
    Ok(encode_b64(&encrypt_bytes_with_aad(key, &pad_metadata(name.as_bytes())?, &aad(what, folder))?))
}

pub fn open_folder_name(key: &SecretKey, what: &str, folder: Uuid, sealed: &str) -> Option<String> {
    let padded = decrypt_bytes_with_aad(key, &decode_b64(sealed).ok()?, &aad(what, folder)).ok()?;
    String::from_utf8(unpad_metadata(&padded).ok()?.to_vec()).ok()
}

/// The key of a folder, for whoever has the key `with`.
pub fn seal_folder_key(with: &SecretKey, what: &str, folder: Uuid, key: &SecretKey) -> Result<String, CoreError> {
    Ok(encode_b64(&encrypt_bytes_with_aad(with, key.as_bytes(), &aad(what, folder))?))
}

pub fn open_folder_key(with: &SecretKey, what: &str, folder: Uuid, sealed: &str) -> Option<SecretKey> {
    let key = Zeroizing::new(decrypt_bytes_with_aad(with, &decode_b64(sealed).ok()?, &aad(what, folder)).ok()?);
    Some(SecretKey::from_bytes(<[u8; KEY_LEN]>::try_from(key.as_slice()).ok()?))
}

/// Tells a key from others and says nothing about it.
pub type KeyMark = [u8; 16];

pub fn key_mark(key: &SecretKey) -> KeyMark {
    *blake3::derive_key(MARK_CONTEXT, key.as_bytes()).first_chunk().expect("a hash is longer")
}

/// Somebody whom the owner let in, or a link of theirs that nobody has used yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guest {
    /// Of the key that they share with the owner. It is in the link, and stays the same when somebody joins with it.
    pub mark: KeyMark,
    /// As they were called when the folder got its key. Not of a link.
    pub name: Option<String>,
}

/// It goes with one key of the folder. While that is the same, the list only gets longer, so an earlier one lets
/// nobody in who should be out.
fn guests_aad(folder: Uuid, folder_key: &SecretKey) -> Vec<u8> {
    aad(&format!("guests {}", encode_b64(&key_mark(folder_key))), folder)
}

/// Everybody who may have the key `folder_key`, for the owner's own eyes.
pub fn seal_guests(with: &SecretKey, folder: Uuid, folder_key: &SecretKey, guests: &[Guest]) -> Result<String, CoreError> {
    let guests = pad_metadata(&serde_json::to_vec(guests)?)?;
    Ok(encode_b64(&encrypt_bytes_with_aad(with, &guests, &guests_aad(folder, folder_key))?))
}

pub fn open_guests(with: &SecretKey, folder: Uuid, folder_key: &SecretKey, sealed: &str) -> Option<Vec<Guest>> {
    let guests = decrypt_bytes_with_aad(with, &decode_b64(sealed).ok()?, &guests_aad(folder, folder_key)).ok()?;
    serde_json::from_slice(unpad_metadata(&guests).ok()?).ok()
}

#[derive(Clone, PartialEq, Eq)]
pub struct FolderInvite {
    pub id: Uuid,
    secret: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for FolderInvite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FolderInvite({}, [REDACTED])", self.id)
    }
}

impl FolderInvite {
    pub fn generate() -> Self {
        let mut secret = Zeroizing::new([0; 32]);
        fill_os_random(secret.as_mut());
        Self { id: Uuid::new_v4(), secret }
    }

    /// What is behind the `#` of the link.
    pub fn encode(&self) -> String {
        format!("folder.{}.{}", self.id.simple(), URL_SAFE_NO_PAD.encode(*self.secret))
    }

    /// `None` for anything that is not exactly such a code.
    pub fn read(text: &str) -> Option<Self> {
        let (id, secret) = text.strip_prefix("folder.")?.split_once('.')?;
        let id = Uuid::try_parse(id).ok()?;
        let secret = Zeroizing::new(<[u8; 32]>::try_from(URL_SAFE_NO_PAD.decode(secret).ok()?).ok()?);
        let invite = Self { id, secret };
        // One way to write each.
        (invite.encode() == text).then_some(invite)
    }

    /// Seals the key of the folder in the invitation.
    pub fn key(&self) -> SecretKey {
        SecretKey::from_bytes(self.derive(KEY_CONTEXT))
    }

    /// For the server. It says nothing about the key.
    pub fn proof(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.derive(PROOF_CONTEXT))
    }

    fn derive(&self, context: &str) -> [u8; 32] {
        let mut input = Zeroizing::new([0; 48]);
        input[..16].copy_from_slice(self.id.as_bytes());
        input[16..].copy_from_slice(&*self.secret);
        blake3::derive_key(context, &*input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_read_as_it_was_written_and_nothing_else_is() {
        let invite = FolderInvite::generate();
        let text = invite.encode();
        assert_eq!(FolderInvite::read(&text), Some(invite.clone()));
        assert!(!format!("{invite:?}").contains(text.rsplit('.').next().unwrap()));
        for wrong in [text.to_uppercase(), format!("{text}A"), text[..text.len() - 1].to_string(), format!(" {text}"), String::new()] {
            assert_eq!(FolderInvite::read(&wrong), None, "{wrong}");
        }
    }

    #[test]
    fn the_list_of_guests_opens_only_with_the_key_it_came_with() {
        let [owner, other, first, second, anna] = std::array::from_fn(|_| SecretKey::generate());
        let (folder, link) = (Uuid::new_v4(), FolderInvite::generate());
        assert_ne!(key_mark(&anna), key_mark(&link.key()));
        let guests = vec![
            Guest { mark: key_mark(&anna), name: Some("Anna".into()) },
            Guest { mark: key_mark(&link.key()), name: None },
        ];
        let sealed = seal_guests(&owner, folder, &second, &guests).unwrap();
        assert_eq!(open_guests(&owner, folder, &second, &sealed), Some(guests));
        // Not with the key before, for another folder, or by somebody else.
        assert_eq!(open_guests(&owner, folder, &first, &sealed), None);
        assert_eq!(open_guests(&owner, Uuid::new_v4(), &second, &sealed), None);
        assert_eq!(open_guests(&other, folder, &second, &sealed), None);
    }

    #[test]
    fn what_the_server_gets_says_nothing_about_the_key() {
        let (one, two) = (FolderInvite::generate(), FolderInvite::generate());
        assert_ne!(one.proof(), two.proof());
        assert_ne!(one.key().as_bytes(), two.key().as_bytes());
        assert_ne!(one.proof(), URL_SAFE_NO_PAD.encode(one.key().as_bytes()));
        assert!(!one.encode().contains(&one.proof()));
        // Another invitation with the same secret, as if somebody wrote another id into the link.
        let moved = FolderInvite { id: Uuid::new_v4(), ..one.clone() };
        assert_ne!((moved.proof(), moved.key().as_bytes()), (one.proof(), one.key().as_bytes()));
    }
}
