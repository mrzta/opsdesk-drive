use std::fmt;

use ml_kem::{
    Ciphertext, Decapsulate, DecapsulationKey, Encapsulate, EncapsulationKey, KeyExport,
    MlKem1024, Seed, TryKeyInit,
};
use sha3::{Digest, Sha3_256};
use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey, StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::{
    crypto::{
        decrypt_bytes_with_aad, encrypt_bytes_with_aad, fill_os_random, SecretKey, KEY_LEN,
        MIN_BLOB_LEN,
    },
    error::CoreError,
};

/// Default post-quantum hybrid cipher suite identifier.
///
/// Combines NIST FIPS 203 **ML-KEM-1024** (Security Category 5) with classical **X25519**,
/// combined via **SHA3-256** (X-Wing-style IND-CCA2 combiner) and **AES-256-GCM** AEAD.
pub const PQ_CIPHER_SUITE: &str = "ML-KEM-1024+X25519+SHA3-256+AES-256-GCM";

/// 4-byte wire header prefix identifying a version-1 hybrid post-quantum sealed envelope.
pub const PQ_ENVELOPE_MAGIC: &[u8; 4] = b"PQ01";

/// ML-KEM-1024 encapsulation (public) key length in bytes (FIPS 203).
pub const ML_KEM_1024_EK_LEN: usize = 1568;

/// ML-KEM-1024 FIPS 203 seed length `(d || z)` in bytes.
pub const ML_KEM_1024_SEED_LEN: usize = 64;

/// ML-KEM-1024 ciphertext length in bytes (FIPS 203).
pub const ML_KEM_1024_CT_LEN: usize = 1568;

/// X25519 key / public key length in bytes.
pub const X25519_KEY_LEN: usize = 32;

/// Serialized hybrid PQ public key length: `ML-KEM-1024 ek (1568) + X25519 pk (32)`.
pub const PQ_PUBLIC_KEY_LEN: usize = ML_KEM_1024_EK_LEN + X25519_KEY_LEN;

/// Serialized hybrid PQ secret key length: `ML-KEM-1024 seed (64) + X25519 sk (32)`.
pub const PQ_SECRET_KEY_LEN: usize = ML_KEM_1024_SEED_LEN + X25519_KEY_LEN;

/// Serialized hybrid PQ KEM ciphertext length: `ML-KEM-1024 ct (1568) + X25519 eph_pk (32)`.
pub const PQ_CIPHERTEXT_LEN: usize = ML_KEM_1024_CT_LEN + X25519_KEY_LEN;

const COMBINER_DOMAIN_SEP: &[u8] = b"opsdesk-drive-pq-v1-mlkem1024-x25519";
const PQ_SECRET_WRAP_AAD: &[u8] = b"opsdesk-pq-secret-key-v1";

/// Hybrid post-quantum public key (`ML-KEM-1024` encapsulation key + `X25519` public key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PqPublicKey {
    ml_kem_ek: Vec<u8>,
    x25519_pk: [u8; X25519_KEY_LEN],
}

impl PqPublicKey {
    /// Serialize to canonical wire bytes: `[ML-KEM-1024 ek (1568 B)][X25519 pk (32 B)]`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(PQ_PUBLIC_KEY_LEN);
        out.extend_from_slice(&self.ml_kem_ek);
        out.extend_from_slice(&self.x25519_pk);
        out
    }

    /// Parse and validate a serialized hybrid PQ public key.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CoreError> {
        if bytes.len() != PQ_PUBLIC_KEY_LEN {
            return Err(CoreError::InvalidPqPublicKey);
        }

        let (ek_bytes, x_bytes) = bytes.split_at(ML_KEM_1024_EK_LEN);
        EncapsulationKey::<MlKem1024>::new_from_slice(ek_bytes)
            .map_err(|_| CoreError::InvalidPqPublicKey)?;

        let x25519_pk: [u8; X25519_KEY_LEN] = x_bytes
            .try_into()
            .map_err(|_| CoreError::InvalidPqPublicKey)?;

        Ok(Self {
            ml_kem_ek: ek_bytes.to_vec(),
            x25519_pk,
        })
    }
}

/// Hybrid post-quantum secret key (`ML-KEM-1024` 64-byte FIPS 203 seed + `X25519` static secret).
///
/// Automatically zeroized on drop and redacted in `Debug` output.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct PqSecretKey {
    ml_kem_seed: [u8; ML_KEM_1024_SEED_LEN],
    x25519_sk: [u8; X25519_KEY_LEN],
}

impl fmt::Debug for PqSecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PqSecretKey([REDACTED])")
    }
}

impl PqSecretKey {
    /// Serialize to compact 96-byte representation wrapped in [`Zeroizing`].
    pub fn to_bytes(&self) -> Zeroizing<[u8; PQ_SECRET_KEY_LEN]> {
        let mut out = Zeroizing::new([0u8; PQ_SECRET_KEY_LEN]);
        out[..ML_KEM_1024_SEED_LEN].copy_from_slice(&self.ml_kem_seed);
        out[ML_KEM_1024_SEED_LEN..].copy_from_slice(&self.x25519_sk);
        out
    }

    /// Deserialize from compact 96-byte representation.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CoreError> {
        if bytes.len() != PQ_SECRET_KEY_LEN {
            return Err(CoreError::InvalidPqSecretKey);
        }
        let mut ml_kem_seed = [0u8; ML_KEM_1024_SEED_LEN];
        let mut x25519_sk = [0u8; X25519_KEY_LEN];
        ml_kem_seed.copy_from_slice(&bytes[..ML_KEM_1024_SEED_LEN]);
        x25519_sk.copy_from_slice(&bytes[ML_KEM_1024_SEED_LEN..]);
        Ok(Self {
            ml_kem_seed,
            x25519_sk,
        })
    }

    /// Derive a shared key with a peer's X25519 public key (used by file request uploads).
    pub fn x25519_shared_secret(&self, peer_public_key: &[u8]) -> Result<SecretKey, CoreError> {
        let peer_bytes: [u8; X25519_KEY_LEN] =
            peer_public_key
                .try_into()
                .map_err(|_| CoreError::InvalidBlobFormat {
                    min: X25519_KEY_LEN,
                    actual: peer_public_key.len(),
                })?;
        let static_secret = StaticSecret::from(self.x25519_sk);
        let peer = X25519PublicKey::from(peer_bytes);
        let shared = static_secret.diffie_hellman(&peer);
        if !shared.was_contributory() {
            return Err(CoreError::NonContributoryKeyExchange);
        }
        let mut key = [0u8; KEY_LEN];
        key.copy_from_slice(shared.as_bytes());
        Ok(SecretKey::from_bytes(key))
    }

    /// Derive the corresponding [`PqPublicKey`] deterministically from this secret key.
    pub fn public_key(&self) -> PqPublicKey {
        let dk = DecapsulationKey::<MlKem1024>::from_seed(Seed::from(self.ml_kem_seed));
        let ek_bytes = dk.encapsulation_key().to_bytes();

        let static_secret = StaticSecret::from(self.x25519_sk);
        let x25519_pk = X25519PublicKey::from(&static_secret).to_bytes();

        PqPublicKey {
            ml_kem_ek: ek_bytes.as_slice().to_vec(),
            x25519_pk,
        }
    }
}

/// Hybrid post-quantum keypair (`ML-KEM-1024` + `X25519`).
pub struct PqKeyPair {
    pub public: PqPublicKey,
    pub secret: PqSecretKey,
}

impl fmt::Debug for PqKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PqKeyPair")
            .field("public", &self.public)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

/// Generate a fresh hybrid post-quantum keypair (`ML-KEM-1024` + `X25519`) from OS entropy.
pub fn generate_pq_keypair() -> PqKeyPair {
    let mut ml_kem_seed = Zeroizing::new([0u8; ML_KEM_1024_SEED_LEN]);
    fill_os_random(ml_kem_seed.as_mut());

    let x25519_secret = StaticSecret::random();
    let x25519_sk = x25519_secret.to_bytes();

    let secret = PqSecretKey {
        ml_kem_seed: *ml_kem_seed,
        x25519_sk,
    };

    let public = secret.public_key();
    PqKeyPair { public, secret }
}

/// Encrypt a [`PqSecretKey`] with an Argon2id-derived `kek` using versioned AES-256-GCM + AAD.
pub fn encrypt_pq_secret_key(
    secret: &PqSecretKey,
    kek: &SecretKey,
) -> Result<Vec<u8>, CoreError> {
    let raw = secret.to_bytes();
    encrypt_bytes_with_aad(kek, raw.as_ref(), PQ_SECRET_WRAP_AAD)
}

/// Decrypt an encrypted [`PqSecretKey`] using an Argon2id-derived `kek`.
pub fn decrypt_pq_secret_key(
    encrypted: &[u8],
    kek: &SecretKey,
) -> Result<PqSecretKey, CoreError> {
    let raw = Zeroizing::new(decrypt_bytes_with_aad(kek, encrypted, PQ_SECRET_WRAP_AAD)?);
    PqSecretKey::from_bytes(&raw)
}

/// Hybrid post-quantum key encapsulation (`ML-KEM-1024` + `X25519` + `SHA3-256`).
pub fn pq_encapsulate(recipient_pk: &PqPublicKey) -> Result<(Vec<u8>, SecretKey), CoreError> {
    let ek = EncapsulationKey::<MlKem1024>::new_from_slice(&recipient_pk.ml_kem_ek)
        .map_err(|_| CoreError::InvalidPqPublicKey)?;
    let (ml_kem_ct, ml_kem_ss) = ek.encapsulate();

    let eph_secret = EphemeralSecret::random();
    let eph_pk = X25519PublicKey::from(&eph_secret);
    let recipient_x25519 = X25519PublicKey::from(recipient_pk.x25519_pk);
    let x25519_ss = eph_secret.diffie_hellman(&recipient_x25519);
    if !x25519_ss.was_contributory() {
        return Err(CoreError::NonContributoryKeyExchange);
    }

    let shared_key = combine_shared_secrets(
        ml_kem_ss.as_slice(),
        x25519_ss.as_bytes(),
        ml_kem_ct.as_slice(),
        eph_pk.as_bytes(),
        &recipient_pk.x25519_pk,
    );

    let mut pq_ct = Vec::with_capacity(PQ_CIPHERTEXT_LEN);
    pq_ct.extend_from_slice(ml_kem_ct.as_slice());
    pq_ct.extend_from_slice(eph_pk.as_bytes());

    Ok((pq_ct, shared_key))
}

/// Hybrid post-quantum key decapsulation (`ML-KEM-1024` + `X25519` + `SHA3-256`).
pub fn pq_decapsulate(
    recipient_sk: &PqSecretKey,
    pq_ct: &[u8],
) -> Result<SecretKey, CoreError> {
    if pq_ct.len() != PQ_CIPHERTEXT_LEN {
        return Err(CoreError::InvalidPqCiphertext);
    }

    let (ml_kem_ct_slice, eph_pk_slice) = pq_ct.split_at(ML_KEM_1024_CT_LEN);
    let ml_kem_ct = Ciphertext::<MlKem1024>::try_from(ml_kem_ct_slice)
        .map_err(|_| CoreError::InvalidPqCiphertext)?;

    let dk = DecapsulationKey::<MlKem1024>::from_seed(Seed::from(recipient_sk.ml_kem_seed));
    let ml_kem_ss = dk.decapsulate(&ml_kem_ct);

    let eph_pk_bytes: [u8; X25519_KEY_LEN] = eph_pk_slice
        .try_into()
        .map_err(|_| CoreError::InvalidPqCiphertext)?;
    let eph_pk = X25519PublicKey::from(eph_pk_bytes);

    let static_secret = StaticSecret::from(recipient_sk.x25519_sk);
    let recipient_x25519_pk = X25519PublicKey::from(&static_secret);
    let x25519_ss = static_secret.diffie_hellman(&eph_pk);
    if !x25519_ss.was_contributory() {
        return Err(CoreError::NonContributoryKeyExchange);
    }

    Ok(combine_shared_secrets(
        ml_kem_ss.as_slice(),
        x25519_ss.as_bytes(),
        ml_kem_ct_slice,
        &eph_pk_bytes,
        recipient_x25519_pk.as_bytes(),
    ))
}

/// Seal `plaintext` to `recipient_pk` with Associated Authenticated Data (`aad`) using hybrid
/// post-quantum encryption by default.
///
/// Wire format:
/// `[b"PQ01" (4 B)][ML-KEM-1024 ct (1568 B)][X25519 eph_pk (32 B)][versioned AES-256-GCM blob]`
pub fn pq_seal_with_aad(
    plaintext: &[u8],
    recipient_pk: &PqPublicKey,
    aad: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let (pq_ct, shared_key) = pq_encapsulate(recipient_pk)?;
    let bound_aad = build_pq_aad(&pq_ct, aad);
    let aead_payload = encrypt_bytes_with_aad(&shared_key, plaintext, &bound_aad)?;

    let mut envelope =
        Vec::with_capacity(PQ_ENVELOPE_MAGIC.len() + pq_ct.len() + aead_payload.len());
    envelope.extend_from_slice(PQ_ENVELOPE_MAGIC);
    envelope.extend_from_slice(&pq_ct);
    envelope.extend_from_slice(&aead_payload);
    Ok(envelope)
}

/// Open a hybrid post-quantum envelope sealed by [`pq_seal_with_aad`] and verify `aad`.
pub fn pq_open_with_aad(
    envelope: &[u8],
    recipient_sk: &PqSecretKey,
    aad: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let min_len = PQ_ENVELOPE_MAGIC.len() + PQ_CIPHERTEXT_LEN + MIN_BLOB_LEN;
    if envelope.len() < min_len {
        return Err(CoreError::InvalidPqEnvelope);
    }

    let (magic, rest) = envelope.split_at(PQ_ENVELOPE_MAGIC.len());
    if magic != PQ_ENVELOPE_MAGIC {
        return Err(CoreError::InvalidPqEnvelope);
    }

    let (pq_ct, aead_payload) = rest.split_at(PQ_CIPHERTEXT_LEN);
    let shared_key = pq_decapsulate(recipient_sk, pq_ct)?;
    let bound_aad = build_pq_aad(pq_ct, aad);
    decrypt_bytes_with_aad(&shared_key, aead_payload, &bound_aad)
}

/// Seal `plaintext` to `recipient_pk` with empty AAD.
pub fn pq_seal(plaintext: &[u8], recipient_pk: &PqPublicKey) -> Result<Vec<u8>, CoreError> {
    pq_seal_with_aad(plaintext, recipient_pk, &[])
}

/// Open a hybrid post-quantum envelope sealed with empty AAD.
pub fn pq_open(envelope: &[u8], recipient_sk: &PqSecretKey) -> Result<Vec<u8>, CoreError> {
    pq_open_with_aad(envelope, recipient_sk, &[])
}

fn build_pq_aad(pq_ct: &[u8], caller_aad: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(PQ_ENVELOPE_MAGIC.len() + pq_ct.len() + caller_aad.len());
    out.extend_from_slice(PQ_ENVELOPE_MAGIC);
    out.extend_from_slice(pq_ct);
    out.extend_from_slice(caller_aad);
    out
}

/// X-Wing-style IND-CCA2 hybrid KEM combiner using SHA3-256.
fn combine_shared_secrets(
    ml_kem_ss: &[u8],
    x25519_ss: &[u8; X25519_KEY_LEN],
    ml_kem_ct: &[u8],
    x25519_eph_pk: &[u8; X25519_KEY_LEN],
    x25519_recip_pk: &[u8; X25519_KEY_LEN],
) -> SecretKey {
    let mut hasher = Sha3_256::new();
    hasher.update(COMBINER_DOMAIN_SEP);
    hasher.update(ml_kem_ss);
    hasher.update(x25519_ss);
    hasher.update(ml_kem_ct);
    hasher.update(x25519_eph_pk);
    hasher.update(x25519_recip_pk);
    let digest = hasher.finalize();

    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    out.copy_from_slice(digest.as_slice());
    SecretKey::from_bytes(*out)
}
