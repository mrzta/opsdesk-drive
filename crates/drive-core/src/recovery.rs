use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::{
    crypto::{
        generate_salt, unwrap_master_key_with_kek,
        wrap_master_key_with_kek, EncryptedMasterKey, SecretKey, KEY_LEN,
    },
    pq::{decrypt_pq_secret_key, encrypt_pq_secret_key, PqSecretKey},
};
use crate::error::CoreError;

pub const RECOVERY_KEY_LEN: usize = KEY_LEN;
pub const RECOVERY_PROOF_LEN: usize = KEY_LEN;

const RECOVERY_KEK_CONTEXT: &str = "opsdesk-drive v1 recovery-kek";
const RECOVERY_PROOF_CONTEXT: &str = "opsdesk-drive v1 recovery-proof";
const RECOVERY_CHECKSUM_CONTEXT: &str = "opsdesk-drive v1 recovery-key-checksum";

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct RecoveryKey([u8; RECOVERY_KEY_LEN]);

impl RecoveryKey {
    pub fn from_bytes(bytes: [u8; RECOVERY_KEY_LEN]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; RECOVERY_KEY_LEN] {
        &self.0
    }

    pub fn generate() -> Self {
        generate_recovery_key()
    }
}

impl std::fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecoveryKey([REDACTED])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryBundle {
    pub master: EncryptedMasterKey,
    /// `None` for a vault without post-quantum keys.
    pub wrapped_pq_secret_key: Option<Vec<u8>>,
}

pub fn generate_recovery_key() -> RecoveryKey {
    let key = crate::crypto::generate_key();
    RecoveryKey(*key.as_bytes())
}

pub fn derive_recovery_kek(key: &RecoveryKey) -> SecretKey {
    SecretKey::from_bytes(blake3::derive_key(RECOVERY_KEK_CONTEXT, key.as_bytes()))
}

pub fn recovery_key_proof(key: &RecoveryKey) -> [u8; RECOVERY_PROOF_LEN] {
    blake3::derive_key(RECOVERY_PROOF_CONTEXT, key.as_bytes())
}

pub fn wrap_recovery_bundle(
    key: &RecoveryKey,
    master_key: &SecretKey,
    pq_secret_key: Option<&PqSecretKey>,
) -> Result<RecoveryBundle, CoreError> {
    let kek = derive_recovery_kek(key);
    let master = wrap_master_key_with_kek(&kek, generate_salt(), master_key)?;
    let wrapped_pq_secret_key = pq_secret_key
        .map(|key| encrypt_pq_secret_key(key, &kek))
        .transpose()?;
    Ok(RecoveryBundle {
        master,
        wrapped_pq_secret_key,
    })
}

pub fn unwrap_recovery_bundle(
    key: &RecoveryKey,
    bundle: &RecoveryBundle,
) -> Result<(SecretKey, Option<PqSecretKey>), CoreError> {
    let kek = derive_recovery_kek(key);
    let master = unwrap_master_key_with_kek(&kek, &bundle.master)?;
    let pq = bundle
        .wrapped_pq_secret_key
        .as_deref()
        .map(|wrapped| decrypt_pq_secret_key(wrapped, &kek))
        .transpose()?;
    Ok((master, pq))
}

pub fn format_recovery_key(key: &RecoveryKey) -> String {
    let checksum = blake3::derive_key(RECOVERY_CHECKSUM_CONTEXT, key.as_bytes());
    let mut input = Zeroizing::new([0u8; 34]);
    input[..32].copy_from_slice(key.as_bytes());
    input[32..].copy_from_slice(&checksum[..2]);
    let chars = base32_encode(input.as_slice());
    chars
        .as_bytes()
        .chunks(4)
        .map(|chunk| std::str::from_utf8(chunk).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("-")
}

pub fn parse_recovery_key(formatted: &str) -> Result<RecoveryKey, CoreError> {
    let compact: Zeroizing<String> = Zeroizing::new(formatted
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace() && *ch != '-')
        .flat_map(char::to_uppercase)
        .collect());
    if compact.len() != 55 {
        return Err(CoreError::InvalidRecoveryKey);
    }
    let decoded = base32_decode(&compact).ok_or(CoreError::InvalidRecoveryKey)?;
    if decoded.len() != 34 {
        return Err(CoreError::InvalidRecoveryKey);
    }
    let mut key = RecoveryKey([0u8; 32]);
    key.0.copy_from_slice(&decoded[..32]);
    let checksum = blake3::derive_key(RECOVERY_CHECKSUM_CONTEXT, key.as_bytes());
    if decoded[32..] != checksum[..2] {
        return Err(CoreError::InvalidRecoveryKey);
    }
    if base32_encode(&decoded) != *compact {
        return Err(CoreError::InvalidRecoveryKey);
    }
    Ok(key)
}

fn base32_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut buffer = 0u32;
    let mut bits = 0usize;
    for &byte in input {
        buffer = (buffer << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

fn base32_decode(input: &str) -> Option<Zeroizing<Vec<u8>>> {
    // Never grows, which would leave a copy behind.
    let mut out = Zeroizing::new(Vec::with_capacity(input.len()));
    let mut buffer = 0u32;
    let mut bits = 0usize;
    for byte in input.bytes() {
        let value = if byte.is_ascii_uppercase() {
            (byte - b'A') as u32
        } else if matches!(byte, b'2'..=b'7') {
            (byte - b'2' + 26) as u32
        } else {
            return None;
        };
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{generate_pq_keypair, generate_key};

    #[test]
    fn recovery_key_round_trip_and_checksum() {
        // Many keys, so that every letter of the alphabet appears.
        for _ in 0..200 {
            let key = generate_recovery_key();
            let formatted = format_recovery_key(&key);
            assert_eq!(formatted.len(), 68); // 55 characters plus 13 hyphens
            let typed = formatted.to_lowercase().replace('-', " ");
            assert_eq!(parse_recovery_key(&typed).unwrap().as_bytes(), key.as_bytes());

            let other = if formatted.starts_with('A') { "B" } else { "A" };
            assert!(parse_recovery_key(&format!("{other}{}", &formatted[1..])).is_err());
        }
        assert!(parse_recovery_key("").is_err());

        let key = generate_recovery_key();
        let canonical = format_recovery_key(&key);
        let compact: String = canonical.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let canonical_decoded = base32_decode(&compact).unwrap();
        let mut chars: Vec<char> = compact.chars().collect();
        let last = chars.len() - 1;
        for alt in b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567" {
            chars[last] = *alt as char;
            let candidate: String = chars.iter().collect();
            if candidate != compact
                && base32_decode(&candidate).as_deref() == Some(&*canonical_decoded)
            {
                let noncanonical = candidate
                    .as_bytes()
                    .chunks(4)
                    .map(|chunk| std::str::from_utf8(chunk).unwrap())
                    .collect::<Vec<_>>()
                    .join("-");
                assert!(parse_recovery_key(&noncanonical).is_err());
                break;
            }
        }
    }

    #[test]
    fn recovery_bundle_round_trip() {
        let key = generate_recovery_key();
        let master = generate_key();
        let pq = generate_pq_keypair();
        let bundle = wrap_recovery_bundle(&key, &master, Some(&pq.secret)).unwrap();
        let (got_master, got_pq) = unwrap_recovery_bundle(&key, &bundle).unwrap();
        assert_eq!(got_master.as_bytes(), master.as_bytes());
        assert_eq!(got_pq.unwrap().to_bytes().as_ref(), pq.secret.to_bytes().as_ref());
    }
}
