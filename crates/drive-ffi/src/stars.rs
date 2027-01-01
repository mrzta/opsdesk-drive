//! Starred items. The star lives inside each item's authenticated encrypted metadata, so the
//! server cannot tell which items are starred, and is optional for older metadata and clients.

use std::collections::{HashMap, HashSet};

use drive_core::{
    authenticate_metadata, decode_b64, decrypt_metadata, decrypt_metadata_pq, decrypt_node_metadata,
    decrypt_node_metadata_pq, encode_b64, encrypt_metadata, encrypt_metadata_pq,
    encrypt_node_metadata, encrypt_node_metadata_pq, node_metadata_aad, verify_metadata,
    FileMetadata, Marks, NodeBinding, NodeKind, NodeMetadata, PqKeyPair, SealedMetadata, UNKNOWN_MIME_TYPE, VaultKeys,
    PQ_ENVELOPE_MAGIC,
};
use uuid::Uuid;

use super::{
    check_response, decrypt_node_summary, node_binding, parse_uuid, resolve_display_path,
    CommitNodeRequest, Details, DriveClient, DriveError, NodeResponse, NodeSummary, UnlockedVault,
    NODE_REQUEST_TIMEOUT,
};

fn pq_for<'a>(
    vault: &'a VaultKeys,
    sealed: &[u8],
) -> Result<Option<&'a PqKeyPair>, DriveError> {
    if !sealed.starts_with(PQ_ENVELOPE_MAGIC) {
        return Ok(None);
    }
    let Some(pq) = vault.pq_keypair.as_ref() else {
        return Err(DriveError::Integrity {
            message: "this item's details use a key that this vault does not have".to_string(),
        });
    };
    Ok(Some(pq))
}

fn decrypt_file_metadata(
    vault: &VaultKeys,
    sealed: &[u8],
    aad: &[u8],
) -> Result<FileMetadata, DriveError> {
    Ok(match pq_for(vault, sealed)? {
        Some(pq) => decrypt_metadata_pq(&pq.secret, sealed, aad)?,
        None => decrypt_metadata(&vault.master_key, sealed, aad)?,
    })
}

fn decrypt_sealed_node_metadata(
    vault: &VaultKeys,
    sealed: &[u8],
    node_id: Uuid,
    version: u64,
    kind: NodeKind,
) -> Result<NodeMetadata, DriveError> {
    Ok(match pq_for(vault, sealed)? {
        Some(pq) => decrypt_node_metadata_pq(&pq.secret, node_id, version, kind, sealed)?,
        None => decrypt_node_metadata(&vault.master_key, node_id, version, kind, sealed)?,
    })
}

/// Open an item's metadata after checking it was authenticated with the vault's master key.
/// Unverified details (older clients or a forged item) are refused, because changing them would
/// make the vault vouch for them.
fn open_verified_metadata(
    vault: &UnlockedVault,
    node: &NodeResponse,
) -> Result<NodeMetadata, DriveError> {
    let binding = node_binding(node)?;
    let raw = decode_b64(&node.encrypted_meta_b64)?;
    let vault = vault.keys_for(&binding, &raw);
    let sealed = match verify_metadata(&vault.master_key, &binding, &raw)? {
        SealedMetadata::Verified(sealed) => sealed,
        SealedMetadata::Unverified(_) => {
            return Err(DriveError::Integrity {
                message: "this item's details could not be verified".to_string(),
            });
        }
    };
    let NodeBinding { version, kind, .. } = binding;
    if node.is_dir {
        let meta = decrypt_sealed_node_metadata(vault, sealed, node.id, version, kind)?;
        return match meta {
            NodeMetadata::Directory(directory) => Ok(NodeMetadata::Directory(directory)),
            NodeMetadata::File(_) => Err(DriveError::Integrity {
                message: "this folder's details do not match its kind".to_string(),
            }),
        };
    }

    let aad = node_metadata_aad(node.id, version, kind.as_u8());
    match decrypt_file_metadata(vault, sealed, &aad) {
        Ok(file) => Ok(NodeMetadata::File(file)),
        Err(file_err) => match decrypt_sealed_node_metadata(vault, sealed, node.id, version, kind) {
            Ok(NodeMetadata::File(file)) => Ok(NodeMetadata::File(file)),
            Ok(_) => Err(DriveError::Integrity {
                message: "this file's details do not match its kind".to_string(),
            }),
            Err(_) => Err(file_err),
        },
    }
}

fn seal_metadata(
    vault: &UnlockedVault,
    node_id: Uuid,
    version: u64,
    meta: &NodeMetadata,
    binding: &NodeBinding,
) -> Result<String, DriveError> {
    let kind = meta.kind();
    let sealed = match meta {
        NodeMetadata::File(file) => {
            let aad = node_metadata_aad(node_id, version, kind.as_u8());
            match &vault.pq_keypair {
                Some(pq) => encrypt_metadata_pq(&pq.public, file, &aad)?,
                None => encrypt_metadata(&vault.master_key, file, &aad)?,
            }
        }
        NodeMetadata::Directory(_) => match &vault.pq_keypair {
            Some(pq) => encrypt_node_metadata_pq(&pq.public, node_id, version, meta)?,
            None => encrypt_node_metadata(&vault.master_key, node_id, version, meta)?,
        },
    };
    Ok(encode_b64(&authenticate_metadata(
        &vault.master_key,
        binding,
        &sealed,
    )))
}

fn is_starred_meta(meta: &NodeMetadata) -> bool {
    match meta {
        NodeMetadata::File(file) => file.starred,
        NodeMetadata::Directory(directory) => directory.starred,
    }
}

#[uniffi::export]
impl DriveClient {
    /// Starred files and folders, with their decrypted names and paths.
    pub fn list_starred(&self) -> Result<Vec<NodeSummary>, DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let nodes: Vec<NodeResponse> = self.get_json("nodes")?;
        let mut starred_ids = HashSet::new();
        let decoded: HashMap<Uuid, (Option<Uuid>, Details)> = nodes
            .iter()
            .map(|node| {
                let summary = match open_verified_metadata(&vault, node) {
                    Ok(meta) => {
                        if is_starred_meta(&meta) {
                            starred_ids.insert(node.id);
                        }
                        Ok((meta.into(), true))
                    }
                    Err(_) => decrypt_node_summary(&vault, node),
                };
                let details = match summary {
                    Ok((details, true)) => details,
                    Ok((details, false)) => {
                        Details { name: format!("{} (not verified)", details.name), ..details }
                    }
                    Err(_) => Details {
                        name: "Unreadable item".to_string(),
                        size_bytes: 0,
                        mime_type: UNKNOWN_MIME_TYPE.to_string(),
                        taken_at: None,
                        marks: Marks::default(),
                        content: None,
                        preview_key: None,
                    },
                };
                (node.id, (node.parent_id, details))
            })
            .collect();

        let mut starred = Vec::new();
        for node in &nodes {
            if !starred_ids.contains(&node.id) {
                continue;
            }
            let (_, details) = &decoded[&node.id];
            let version = u64::try_from(node.version).map_err(|_| DriveError::Integrity {
                message: "negative node version from server".to_string(),
            })?;
            starred.push(NodeSummary {
                node_id: node.id.to_string(),
                parent_id: node.parent_id.map(|id| id.to_string()),
                is_dir: node.is_dir,
                name: details.name.clone(),
                path: resolve_display_path(node.id, |id| {
                    decoded.get(&id).map(|(parent, details)| (*parent, details.name.as_str()))
                }),
                size_bytes: details.size_bytes,
                mime_type: details.mime_type.clone(),
                version,
                updated_at: node.changed_at(),
                added_at: node.created_at.unwrap_or(node.updated_at),
                taken_at: details.taken_at,
                dated_at: details.dated_at(),
                starred: true,
                albums: details.marks.albums.clone(),
                content_id: details.content_id(),
            });
        }
        Ok(starred)
    }

    /// Whether this item is starred.
    pub fn is_starred(&self, node_id: String) -> Result<bool, DriveError> {
        let id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let node: NodeResponse = self.get_json(&format!("nodes/{id}"))?;
        let meta = open_verified_metadata(&vault, &node)?;
        Ok(is_starred_meta(&meta))
    }

    /// Add or remove the star on a file or folder. Returns the item's new version.
    pub fn set_starred(&self, node_id: String, starred: bool) -> Result<u64, DriveError> {
        self.change_details(node_id, |meta| {
            let changed = is_starred_meta(meta) != starred;
            match meta {
                NodeMetadata::File(file) => file.starred = starred,
                NodeMetadata::Directory(directory) => directory.starred = starred,
            }
            Ok(changed)
        })
    }
}

impl DriveClient {
    /// Store changed details of an item, whose contents stay as they are. `change` says whether there
    /// is anything to store. Returns the item's version.
    pub(crate) fn change_details(
        &self,
        node_id: String,
        change: impl FnOnce(&mut NodeMetadata) -> Result<bool, DriveError>,
    ) -> Result<u64, DriveError> {
        let id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let current: NodeResponse = self.get_json(&format!("nodes/{id}"))?;
        self.refuse_older_copy(Some(&current))?;
        if current.deleted_at.is_some() {
            return Err(DriveError::InvalidArgument {
                message: "this item is in the trash; restore it first".to_string(),
            });
        }
        let current_version =
            u64::try_from(current.version).map_err(|_| DriveError::Integrity {
                message: "negative node version from server".to_string(),
            })?;
        let mut meta = open_verified_metadata(&vault, &current)?;
        if !change(&mut meta)? {
            return Ok(current_version);
        }
        if let NodeMetadata::File(file) = &mut meta {
            // Existing chunks stay encrypted under the version they were uploaded with.
            file.content_version = Some(file.chunk_version(current_version));
        }

        let new_version = current_version
            .checked_add(1)
            .ok_or_else(|| DriveError::Integrity {
                message: "version overflow".to_string(),
            })?;
        let new_version_i64 = i64::try_from(new_version).map_err(|_| DriveError::Integrity {
            message: "version overflow".to_string(),
        })?;
        let kind = meta.kind();
        let binding = NodeBinding {
            node_id: id,
            parent_id: current.parent_id,
            version: new_version,
            kind,
        };
        let encrypted_meta_b64 = seal_metadata(&vault, id, new_version, &meta, &binding)?;
        let req = CommitNodeRequest {
            id,
            parent_id: current.parent_id,
            is_dir: kind == NodeKind::Directory,
            encrypted_meta_b64,
            version: new_version_i64,
            chunks: current.chunks,
        };
        let url = format!("{}/api/v1/nodes", self.base_url);
        let resp = self
            .with_auth_for(&vault, self.http.post(&url))
            .json(&req)
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        let stored: NodeResponse = check_response(resp)?.json()?;
        // The server takes a commit of the same chunks for a retry and returns what it has.
        if stored.encrypted_meta_b64 != req.encrypted_meta_b64 {
            return Err(DriveError::Server {
                status: 409,
                message: "this item was changed at the same time; try again".to_string(),
            });
        }
        self.note_stored(&vault, id, new_version);
        Ok(new_version)
    }
}

#[cfg(test)]
mod tests {
    use drive_core::{generate_key, generate_pq_keypair, DirectoryMetadata};

    use super::*;

    fn node(id: Uuid, is_dir: bool, encrypted_meta_b64: String) -> NodeResponse {
        NodeResponse {
            id,
            parent_id: None,
            is_dir,
            encrypted_meta_b64,
            version: 1,
            chunks: Vec::new(),
            created_at: None,
            contents_at: None,
            updated_at: 0,
            deleted_at: None,
        }
    }

    #[test]
    fn file_and_folder_stars_round_trip_and_need_authentication() {
        let vault = UnlockedVault {
            folder_key: None,
            keys: VaultKeys {
                master_key: generate_key(),
                pq_keypair: Some(generate_pq_keypair()),
            },
            older: Vec::new(),
        };
        let id = Uuid::new_v4();
        let file_meta = FileMetadata {
            name: "notes.txt".to_string(),
            size_bytes: 3,
            mime_type: "text/plain".to_string(),
            file_key: generate_key(),
            blake3_hash: "abc".to_string(),
            content_version: None,
            starred: true,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        let file = NodeMetadata::File(file_meta.clone());
        let binding = NodeBinding {
            node_id: id,
            parent_id: None,
            version: 1,
            kind: NodeKind::File,
        };
        let sealed = seal_metadata(&vault, id, 1, &file, &binding).unwrap();
        let opened = open_verified_metadata(&vault, &node(id, false, sealed)).unwrap();
        assert!(is_starred_meta(&opened));

        let folder_id = Uuid::new_v4();
        let folder = NodeMetadata::Directory(DirectoryMetadata {
            name: "Photos".to_string(),
            created_at: 1,
            updated_at: 1,
            starred: true,
        });
        let binding = NodeBinding {
            node_id: folder_id,
            parent_id: None,
            version: 1,
            kind: NodeKind::Directory,
        };
        let sealed_folder = seal_metadata(&vault, folder_id, 1, &folder, &binding).unwrap();
        let opened = open_verified_metadata(&vault, &node(folder_id, true, sealed_folder)).unwrap();
        assert!(is_starred_meta(&opened));

        // Details without the master-key tag cannot be trusted or changed.
        let unsigned = encrypt_metadata_pq(
            &vault.pq_keypair.as_ref().unwrap().public,
            &file_meta,
            &node_metadata_aad(id, 1, NodeKind::File.as_u8()),
        )
        .unwrap();
        let unsigned = encode_b64(&unsigned);
        assert!(matches!(
            open_verified_metadata(&vault, &node(id, false, unsigned)),
            Err(DriveError::Integrity { .. })
        ));

        // A tag over another folder does not apply.
        let moved_binding = NodeBinding {
            parent_id: Some(Uuid::new_v4()),
            ..binding
        };
        let moved = seal_metadata(&vault, folder_id, 1, &folder, &moved_binding).unwrap();
        assert!(open_verified_metadata(&vault, &node(folder_id, true, moved)).is_err());
    }
}
