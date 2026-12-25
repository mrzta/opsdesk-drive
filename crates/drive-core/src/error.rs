use thiserror::Error;

/// Typed errors produced by `drive-core` cryptographic, chunking, metadata, and I/O operations.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid salt length: expected at least {min} bytes, got {actual}")]
    InvalidSaltLength { min: usize, actual: usize },

    #[error("key derivation failed: {0}")]
    KeyDerivation(String),

    #[error("encryption failed")]
    EncryptionFailed,

    #[error("decryption failed (wrong key or tampered ciphertext)")]
    DecryptionFailed,

    #[error("invalid blob format: expected at least {min} bytes, got {actual}")]
    InvalidBlobFormat { min: usize, actual: usize },

    #[error("invalid key length: expected {expected} bytes, got {actual}")]
    InvalidKeyLength { expected: usize, actual: usize },

    #[error("BLAKE3 integrity mismatch: expected {expected}, got {actual}")]
    IntegrityMismatch { expected: String, actual: String },

    #[error("invalid post-quantum public key")]
    InvalidPqPublicKey,

    #[error("invalid post-quantum secret key")]
    InvalidPqSecretKey,

    #[error("invalid post-quantum KEM ciphertext")]
    InvalidPqCiphertext,

    #[error("invalid post-quantum envelope")]
    InvalidPqEnvelope,

    #[error("non-contributory X25519 key exchange")]
    NonContributoryKeyExchange,

    #[error("invalid base64 encoding: {0}")]
    Base64(#[from] base64::DecodeError),

    #[error("metadata serialization failed: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
