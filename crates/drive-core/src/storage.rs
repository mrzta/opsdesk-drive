use std::{
    collections::{HashMap, HashSet},
    sync::RwLock,
};

use uuid::Uuid;

use crate::error::CoreError;

/// Storage-agnostic blind blob backend interface implemented by future disk, S3, or database
/// adapters as well as [`InMemoryBlobStore`].
pub trait BlobStore {
    fn put_blob(&self, id: Uuid, data: &[u8]) -> Result<(), CoreError>;
    fn get_blob(&self, id: Uuid) -> Result<Vec<u8>, CoreError>;
    fn has_blob(&self, id: Uuid) -> Result<bool, CoreError>;
    fn delete_blob(&self, id: Uuid) -> Result<(), CoreError>;
}

/// Thread-safe in-memory [`BlobStore`] implementation for zero-dependency end-to-end testing inside
/// `drive-core`.
#[derive(Debug, Default)]
pub struct InMemoryBlobStore {
    blobs: RwLock<HashMap<Uuid, Vec<u8>>>,
}

impl InMemoryBlobStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the set of all blob UUIDs currently stored in memory.
    pub fn blob_ids(&self) -> Result<HashSet<Uuid>, CoreError> {
        let guard = self
            .blobs
            .read()
            .map_err(|_| CoreError::Storage("in-memory blob store lock poisoned".to_string()))?;
        Ok(guard.keys().copied().collect())
    }
}

impl BlobStore for InMemoryBlobStore {
    fn put_blob(&self, id: Uuid, data: &[u8]) -> Result<(), CoreError> {
        let mut guard = self
            .blobs
            .write()
            .map_err(|_| CoreError::Storage("in-memory blob store lock poisoned".to_string()))?;
        guard.insert(id, data.to_vec());
        Ok(())
    }

    fn get_blob(&self, id: Uuid) -> Result<Vec<u8>, CoreError> {
        let guard = self
            .blobs
            .read()
            .map_err(|_| CoreError::Storage("in-memory blob store lock poisoned".to_string()))?;
        guard
            .get(&id)
            .cloned()
            .ok_or(CoreError::BlobNotFound(id))
    }

    fn has_blob(&self, id: Uuid) -> Result<bool, CoreError> {
        let guard = self
            .blobs
            .read()
            .map_err(|_| CoreError::Storage("in-memory blob store lock poisoned".to_string()))?;
        Ok(guard.contains_key(&id))
    }

    fn delete_blob(&self, id: Uuid) -> Result<(), CoreError> {
        let mut guard = self
            .blobs
            .write()
            .map_err(|_| CoreError::Storage("in-memory blob store lock poisoned".to_string()))?;
        guard.remove(&id);
        Ok(())
    }
}
