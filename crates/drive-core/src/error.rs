use thiserror::Error;

/// Errors produced by `drive-core` cryptographic and serialization primitives.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid salt length: expected at least {min} bytes, got {actual}")]
    InvalidSaltLength { min: usize, actual: usize },

    #[error("key derivation failed: {0}")]
    KeyDerivation(String),

    #[error("encryption failed")]
    EncryptionFailed,

    #[error("decryption failed")]
    DecryptionFailed,

    #[error("invalid ciphertext: payload shorter than nonce + authentication tag")]
    CiphertextTooShort,

    #[error("invalid key length: expected {expected} bytes, got {actual}")]
    InvalidKeyLength { expected: usize, actual: usize },

    #[error("metadata serialization failed: {0}")]
    Serialization(#[from] serde_json::Error),
}
