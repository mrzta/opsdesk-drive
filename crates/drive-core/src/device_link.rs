//! Signing in a new device with a QR code. The new device makes a key pair that is used once, and the one that
//! is signed in seals the vault's key for it. The server passes both on and can read neither.
//!
//! The code has a secret, whichever of the two shows it. It goes from one screen to one camera, inside the app, and
//! never reaches the server. Everything hangs on it:
//!
//! - The new device proves with it that the public key is its own, so the server cannot put another in its place.
//! - The vault's key is sealed with it too, so the new device knows that it comes from somebody who has the code,
//!   and not from a server that made up a vault of its own.
//! - The digits that people compare come from it, so nobody else can work out which ones to aim for.
//!
//! A code that the new device shows also has the hash of its public key. Then even somebody who runs the server and
//! has seen the code cannot put another key in its place.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{decrypt_bytes_with_aad, encrypt_bytes_with_aad, fill_os_random, SecretKey, KEY_LEN},
    error::CoreError,
    pq::{pq_decapsulate, pq_encapsulate, PqPublicKey, PqSecretKey, PQ_CIPHERTEXT_LEN},
};

const PROOF_CONTEXT: &str = "opsdesk-drive 2027-01-01 device link, proof of the new device's key v2";
const DIGITS_CONTEXT: &str = "opsdesk-drive 2027-01-01 device link, digits to compare v2";
const HASH_CONTEXT: &str = "opsdesk-drive 2027-01-01 device link, hash of the new device's key v2";
const KEY_CONTEXT: &str = "opsdesk-drive 2027-01-01 device link, key for the vault's key v2";
const SEAL_CONTEXT: &str = "opsdesk-drive v1 device-link:";

/// What a QR code says, beside the address of the server.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceLinkCode {
    /// Which of the two shows it: the signed-in device offers, and the new one asks.
    pub is_offer: bool,
    pub id: Uuid,
    secret: Zeroizing<[u8; 32]>,
    /// Of the public key, if the new device shows the code. The other one does not know the key yet.
    key_hash: Option<[u8; 32]>,
}

impl std::fmt::Debug for DeviceLinkCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}({}, [REDACTED])", self.kind(), self.id)
    }
}

/// The secret of a code, before the server has given it an id.
pub struct DeviceLinkSecret(Zeroizing<[u8; 32]>);

impl DeviceLinkSecret {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let mut secret = Zeroizing::new([0; 32]);
        fill_os_random(secret.as_mut());
        Self(secret)
    }

    /// What the new device sends along with its key.
    pub fn proof(&self, public_key: &PqPublicKey) -> [u8; 32] {
        keyed(PROOF_CONTEXT, &self.0, public_key)
    }

    /// For the new device to show.
    pub fn asking(self, id: Uuid, public_key: &PqPublicKey) -> DeviceLinkCode {
        DeviceLinkCode { is_offer: false, id, secret: self.0, key_hash: Some(hash_of(public_key)) }
    }

    /// For the signed-in device to show.
    pub fn offering(self, id: Uuid) -> DeviceLinkCode {
        DeviceLinkCode { is_offer: true, id, secret: self.0, key_hash: None }
    }
}

fn hash_of(public_key: &PqPublicKey) -> [u8; 32] {
    blake3::derive_key(HASH_CONTEXT, &public_key.to_bytes())
}

fn keyed(context: &str, secret: &[u8; 32], public_key: &PqPublicKey) -> [u8; 32] {
    let key = Zeroizing::new(blake3::derive_key(context, secret));
    blake3::keyed_hash(&key, &public_key.to_bytes()).into()
}

impl DeviceLinkCode {
    fn kind(&self) -> &'static str {
        if self.is_offer { "offer" } else { "ask" }
    }

    pub fn encode(&self) -> String {
        let mut text = format!("{}.{}.{}", self.kind(), self.id.simple(), URL_SAFE_NO_PAD.encode(*self.secret));
        if let Some(hash) = self.key_hash {
            text.push('.');
            text.push_str(&URL_SAFE_NO_PAD.encode(hash));
        }
        text
    }

    /// `None` for anything that is not exactly such a code.
    pub fn read(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let (kind, id, secret, hash) = (parts.next()?, parts.next()?, parts.next()?, parts.next());
        let is_offer = kind == "offer";
        if parts.next().is_some() || id.len() != 32 || hash.is_none() != is_offer {
            return None;
        }
        let bytes = |text: &str| -> Option<[u8; 32]> { URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok() };
        let code = Self {
            is_offer,
            id: Uuid::try_parse(id).ok()?,
            secret: Zeroizing::new(bytes(secret)?),
            key_hash: match hash {
                Some(hash) => Some(bytes(hash)?),
                None => None,
            },
        };
        // One way to write each, so that two that look different are different.
        (code.encode() == text).then_some(code)
    }

    /// What the new device sends along with its key, if it has scanned the code of the signed-in one.
    pub fn proof(&self, public_key: &PqPublicKey) -> [u8; 32] {
        keyed(PROOF_CONTEXT, &self.secret, public_key)
    }

    /// Whether this public key is that of the device which showed or scanned this code. For the signed-in one,
    /// before it asks its owner anything.
    pub fn is_from(&self, public_key: &PqPublicKey, proof: &[u8]) -> bool {
        if self.key_hash.is_some_and(|hash| hash != hash_of(public_key)) {
            return false;
        }
        // Hashes are compared in constant time.
        proof.try_into().is_ok_and(|proof: [u8; 32]| blake3::Hash::from_bytes(self.proof(public_key)) == proof)
    }

    /// Six digits that both devices show, for people to compare.
    pub fn digits(&self, public_key: &PqPublicKey) -> String {
        let hash = keyed(DIGITS_CONTEXT, &self.secret, public_key);
        let number = u64::from_le_bytes(*hash.first_chunk().expect("a hash is longer"));
        let digits = format!("{:06}", number % 1_000_000);
        format!("{} {}", &digits[..3], &digits[3..])
    }

    /// The key from the key exchange alone could come from anybody who knows the public key.
    fn sealing_key(&self, exchanged: &SecretKey) -> SecretKey {
        let mut both = Zeroizing::new([0; KEY_LEN + 32]);
        both[..KEY_LEN].copy_from_slice(exchanged.as_bytes());
        both[KEY_LEN..].copy_from_slice(&*self.secret);
        SecretKey::from_bytes(blake3::derive_key(KEY_CONTEXT, &*both))
    }
}

fn aad(id: Uuid) -> Vec<u8> {
    format!("{SEAL_CONTEXT}{id}").into_bytes()
}

/// The longest username that goes along, in bytes. All are filled up to this, so that its length does not show.
const NAME_LEN: usize = 320;

/// The key that opens the vault, and the username, which the server does not know. For the device with
/// `public_key` which has this code, and for this one time.
pub fn seal_for_device(
    code: &DeviceLinkCode,
    public_key: &PqPublicKey,
    kek: &SecretKey,
    username: &str,
) -> Result<Vec<u8>, CoreError> {
    let name = username.as_bytes();
    if name.len() > NAME_LEN || name.contains(&0) {
        return Err(CoreError::InvalidBlobFormat { min: NAME_LEN, actual: name.len() });
    }
    let mut inside = Zeroizing::new(vec![0; KEY_LEN + NAME_LEN]);
    inside[..KEY_LEN].copy_from_slice(kek.as_bytes());
    inside[KEY_LEN..KEY_LEN + name.len()].copy_from_slice(name);
    let (mut sealed, key) = pq_encapsulate(public_key)?;
    sealed.extend(encrypt_bytes_with_aad(&code.sealing_key(&key), &inside, &aad(code.id))?);
    Ok(sealed)
}

/// Fails unless it was sealed by somebody who has the code.
pub fn open_for_device(
    code: &DeviceLinkCode,
    secret: &PqSecretKey,
    sealed: &[u8],
) -> Result<(SecretKey, String), CoreError> {
    let Some((first, rest)) = sealed.split_at_checked(PQ_CIPHERTEXT_LEN) else {
        return Err(CoreError::InvalidBlobFormat { min: PQ_CIPHERTEXT_LEN, actual: sealed.len() });
    };
    let key = code.sealing_key(&pq_decapsulate(secret, first)?);
    let inside = Zeroizing::new(decrypt_bytes_with_aad(&key, rest, &aad(code.id))?);
    let wrong = || CoreError::InvalidBlobFormat { min: KEY_LEN + NAME_LEN, actual: inside.len() };
    let (kek, name) = inside.split_first_chunk::<KEY_LEN>().ok_or_else(wrong)?;
    let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
    Ok((SecretKey::from_bytes(*kek), std::str::from_utf8(name).map_err(|_| wrong())?.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{crypto::generate_key, pq::generate_pq_keypair};

    #[test]
    fn a_code_is_read_as_it_was_written_and_nothing_else_is() {
        let id = Uuid::new_v4();
        let asking = DeviceLinkSecret::new().asking(id, &generate_pq_keypair().public);
        let codes = [asking, DeviceLinkSecret::new().offering(id)];
        for code in codes {
            let text = code.encode();
            assert_eq!(DeviceLinkCode::read(&text), Some(code.clone()));
            assert!(!format!("{code:?}").contains(text.split('.').nth(2).unwrap()));
            for wrong in [
                text.to_uppercase(),
                format!("{text}."),
                format!("{text} "),
                text[..text.len() - 1].to_string(),
                text.replacen('.', "", 1),
                text.rsplit_once('.').unwrap().0.to_string(),
                format!("{text}.{}", text.rsplit('.').next().unwrap()),
                text.replacen("ask", "tell", 1).replacen("offer", "sell", 1),
                text.replace(&id.simple().to_string(), &id.to_string()),
                String::new(),
            ] {
                assert_eq!(DeviceLinkCode::read(&wrong), None, "{wrong}");
            }
        }
    }

    #[test]
    fn a_server_cannot_put_another_key_in_between() {
        let (new, evil) = (generate_pq_keypair(), generate_pq_keypair());
        let secret = DeviceLinkSecret::new();
        let proof = secret.proof(&new.public);
        let code = secret.offering(Uuid::new_v4());
        assert_eq!(code.proof(&new.public), proof);
        assert!(code.is_from(&new.public, &proof));
        assert!(!code.is_from(&evil.public, &proof));
        assert!(!code.is_from(&new.public, &[]));
        assert!(!code.is_from(&new.public, &proof[..31]));
        // Of another code, whether made by somebody else or for another time.
        assert!(!code.is_from(&new.public, &DeviceLinkSecret::new().proof(&new.public)));

        // Nor one that has seen the code, if the new device showed it.
        let shown = DeviceLinkSecret::new().asking(Uuid::new_v4(), &new.public);
        assert!(shown.is_from(&new.public, &shown.proof(&new.public)));
        assert!(!shown.is_from(&evil.public, &shown.proof(&evil.public)));
    }

    #[test]
    fn the_key_opens_only_for_that_device_and_time() {
        let (id, new, kek) = (Uuid::new_v4(), generate_pq_keypair(), generate_key());
        let code = DeviceLinkSecret::new().offering(id);
        let sealed = seal_for_device(&code, &new.public, &kek, "anna@example.com").unwrap();
        let (opened, name) = open_for_device(&code, &new.secret, &sealed).unwrap();
        assert_eq!((opened.as_bytes(), name.as_str()), (kek.as_bytes(), "anna@example.com"));
        assert_eq!(seal_for_device(&code, &new.public, &kek, "").unwrap().len(), sealed.len());
        assert!(seal_for_device(&code, &new.public, &kek, &"a".repeat(321)).is_err());
        assert!(open_for_device(&code, &generate_pq_keypair().secret, &sealed).is_err());
        let another_time = DeviceLinkCode { id: Uuid::new_v4(), ..code.clone() };
        assert!(open_for_device(&another_time, &new.secret, &sealed).is_err());
        for cut in [0, 5, PQ_CIPHERTEXT_LEN, sealed.len() - 1] {
            assert!(open_for_device(&code, &new.secret, &sealed[..cut]).is_err());
        }
        // A server knows the public key and the id, and can seal a key of its own for them. Not without the code.
        let made_up = seal_for_device(&DeviceLinkSecret::new().offering(id), &new.public, &generate_key(), "anna").unwrap();
        assert!(open_for_device(&code, &new.secret, &made_up).is_err());
    }

    #[test]
    fn the_digits_need_the_code() {
        let (id, new) = (Uuid::new_v4(), generate_pq_keypair());
        let code = DeviceLinkSecret::new().offering(id);
        let digits = code.digits(&new.public);
        assert_eq!(digits.len(), 7);
        assert_eq!(digits, code.digits(&new.public));
        // Each is one in a million.
        assert_ne!(digits, code.digits(&generate_pq_keypair().public));
        assert_ne!(digits, DeviceLinkSecret::new().offering(id).digits(&new.public));
    }
}
