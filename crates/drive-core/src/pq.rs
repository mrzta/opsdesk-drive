use ml_kem::{
    Ciphertext, Decapsulate, DecapsulationKey, Encapsulate, EncapsulationKey, KeyExport,
    MlKem1024, Seed, TryKeyInit,
};
use sha3::{Digest, Sha3_256};
use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey, StaticSecret};
use zeroize::Zeroize;

use crate::{
    crypto::{decrypt_aes_gcm, encrypt_aes_gcm, fill_os_random, KEY_LEN, NONCE_LEN, TAG_LEN},
    error::CoreError,
};

/// Default post-quantum hybrid cipher suite identifier.
///
/// Combines NIST FIPS 203 **ML-KEM-1024** (Security Category 5) with classical **X25519**,
/// combined via **SHA3-256** (X-Wing style IND-CCA2 combiner) and **AES-256-GCM** AEAD.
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
        // Validate ML-KEM-1024 encapsulation key encoding per FIPS 203.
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
/// Automatically zeroized on drop.
#[derive(Clone)]
pub struct PqSecretKey {
    ml_kem_seed: [u8; ML_KEM_1024_SEED_LEN],
    x25519_sk: [u8; X25519_KEY_LEN],
}

impl Drop for PqSecretKey {
    fn drop(&mut self) {
        self.ml_kem_seed.zeroize();
        self.x25519_sk.zeroize();
    }
}

impl PqSecretKey {
    /// Serialize to compact 96-byte representation: `[ML-KEM-1024 seed (64 B)][X25519 sk (32 B)]`.
    pub fn to_bytes(&self) -> [u8; PQ_SECRET_KEY_LEN] {
        let mut out = [0u8; PQ_SECRET_KEY_LEN];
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

/// Generate a fresh hybrid post-quantum keypair (`ML-KEM-1024` + `X25519`) from OS entropy.
pub fn generate_pq_keypair() -> PqKeyPair {
    let mut ml_kem_seed = [0u8; ML_KEM_1024_SEED_LEN];
    fill_os_random(&mut ml_kem_seed);

    let x25519_secret = StaticSecret::random();
    let x25519_sk = x25519_secret.to_bytes();

    let secret = PqSecretKey {
        ml_kem_seed,
        x25519_sk,
    };
    ml_kem_seed.zeroize();

    let public = secret.public_key();
    PqKeyPair { public, secret }
}

/// Encrypt a [`PqSecretKey`] with an Argon2id-derived `kek` using AES-256-GCM.
pub fn encrypt_pq_secret_key(
    secret: &PqSecretKey,
    kek: &[u8; KEY_LEN],
) -> Result<Vec<u8>, CoreError> {
    let mut raw = secret.to_bytes();
    let res = encrypt_aes_gcm(&raw, kek);
    raw.zeroize();
    res
}

/// Decrypt an encrypted [`PqSecretKey`] using an Argon2id-derived `kek`.
pub fn decrypt_pq_secret_key(
    encrypted: &[u8],
    kek: &[u8; KEY_LEN],
) -> Result<PqSecretKey, CoreError> {
    let mut raw = decrypt_aes_gcm(encrypted, kek)?;
    let res = PqSecretKey::from_bytes(&raw);
    raw.zeroize();
    res
}

/// Hybrid post-quantum key encapsulation (`ML-KEM-1024` + `X25519` + `SHA3-256`).
///
/// Returns `(pq_ciphertext, shared_key)` where `pq_ciphertext` is 1600 bytes and
/// `shared_key` is a 32-byte (256-bit) key safe for AES-256-GCM.
pub fn pq_encapsulate(
    recipient_pk: &PqPublicKey,
) -> Result<(Vec<u8>, [u8; KEY_LEN]), CoreError> {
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
) -> Result<[u8; KEY_LEN], CoreError> {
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

/// Seal `plaintext` to `recipient_pk` using hybrid post-quantum encryption by default.
///
/// Wire format:
/// `[b"PQ01" (4 B)][ML-KEM-1024 ct (1568 B)][X25519 eph_pk (32 B)][nonce (12 B)][ciphertext + 16 B tag]`
pub fn pq_seal(plaintext: &[u8], recipient_pk: &PqPublicKey) -> Result<Vec<u8>, CoreError> {
    let (pq_ct, mut shared_key) = pq_encapsulate(recipient_pk)?;
    let aead_payload = encrypt_aes_gcm(plaintext, &shared_key);
    shared_key.zeroize();
    let aead_payload = aead_payload?;

    let mut envelope = Vec::with_capacity(PQ_ENVELOPE_MAGIC.len() + pq_ct.len() + aead_payload.len());
    envelope.extend_from_slice(PQ_ENVELOPE_MAGIC);
    envelope.extend_from_slice(&pq_ct);
    envelope.extend_from_slice(&aead_payload);
    Ok(envelope)
}

/// Open a hybrid post-quantum envelope sealed by [`pq_seal`].
pub fn pq_open(envelope: &[u8], recipient_sk: &PqSecretKey) -> Result<Vec<u8>, CoreError> {
    let min_len = PQ_ENVELOPE_MAGIC.len() + PQ_CIPHERTEXT_LEN + NONCE_LEN + TAG_LEN;
    if envelope.len() < min_len {
        return Err(CoreError::InvalidPqEnvelope);
    }

    let (magic, rest) = envelope.split_at(PQ_ENVELOPE_MAGIC.len());
    if magic != PQ_ENVELOPE_MAGIC {
        return Err(CoreError::InvalidPqEnvelope);
    }

    let (pq_ct, aead_payload) = rest.split_at(PQ_CIPHERTEXT_LEN);
    let mut shared_key = pq_decapsulate(recipient_sk, pq_ct)?;
    let plaintext = decrypt_aes_gcm(aead_payload, &shared_key);
    shared_key.zeroize();
    plaintext
}

/// X-Wing-style IND-CCA2 hybrid KEM combiner using SHA3-256:
/// binds both shared secrets, both ciphertexts/ephemeral PKs, and the recipient X25519 public key.
fn combine_shared_secrets(
    ml_kem_ss: &[u8],
    x25519_ss: &[u8; X25519_KEY_LEN],
    ml_kem_ct: &[u8],
    x25519_eph_pk: &[u8; X25519_KEY_LEN],
    x25519_recip_pk: &[u8; X25519_KEY_LEN],
) -> [u8; KEY_LEN] {
    let mut hasher = Sha3_256::new();
    hasher.update(COMBINER_DOMAIN_SEP);
    hasher.update(ml_kem_ss);
    hasher.update(x25519_ss);
    hasher.update(ml_kem_ct);
    hasher.update(x25519_eph_pk);
    hasher.update(x25519_recip_pk);
    let digest = hasher.finalize();

    let mut out = [0u8; KEY_LEN];
    out.copy_from_slice(digest.as_slice());
    out
}
