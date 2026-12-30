//! Trash and earlier versions of files.

use std::collections::HashMap;

use anyhow::{bail, Context, Result};
use drive_core::{
    authenticate_metadata, encode_b64, encrypt_metadata, encrypt_metadata_pq, node_metadata_aad,
    NodeBinding, NodeKind,
};
use uuid::Uuid;

use crate::{
    client::{CommitNodeRequest, DriveApiClient, NodeResponse},
    fetch_and_unlock_vault, list_entry, node_binding, open_file_metadata, resolve_display_path,
    UnlockedVault,
};

pub fn cmd_trash(api: &DriveApiClient, password: &str) -> Result<()> {
    let vault = fetch_and_unlock_vault(api, password)?;
    let trash = api.list_trash()?;

    // Live nodes are only needed to show which folder an item was in.
    let mut nodes = api.list_nodes()?;
    nodes.extend(trash.iter().map(|item| NodeResponse {
        id: item.id,
        parent_id: item.parent_id,
        is_dir: item.is_dir,
        encrypted_meta_b64: item.encrypted_meta_b64.clone(),
        version: item.version,
        chunks: Vec::new(),
        updated_at: item.deleted_at,
        deleted_at: Some(item.deleted_at),
    }));
    let decoded: HashMap<_, _> = nodes
        .iter()
        .map(|node| {
            let (kind, size, name, _) = list_entry(&vault, node);
            (node.id, (node.parent_id, kind, size, name))
        })
        .collect();

    println!("node_id | kind | size_bytes | deleted_at | expires_at | path/name");
    for item in &trash {
        let (_, kind, size, _) = &decoded[&item.id];
        let path = resolve_display_path(&decoded, item.id);
        println!(
            "{} | {kind} | {size} | {} | {} | {path}",
            item.id, item.deleted_at, item.expires_at
        );
    }
    Ok(())
}

pub fn cmd_restore(api: &DriveApiClient, node_id: Uuid, contents: bool) -> Result<()> {
    let result = api.restore_node(node_id, contents)?;
    for id in &result.restored {
        println!("restored: {id}");
    }
    for id in &result.incomplete {
        eprintln!("warning: {id} stays in the trash: its contents are no longer stored");
    }
    Ok(())
}

pub fn cmd_purge(api: &DriveApiClient, node_id: Uuid) -> Result<()> {
    let result = api.purge_node(node_id)?;
    println!("Permanently deleted {} item(s)", result.purged);
    Ok(())
}

pub fn cmd_versions(api: &DriveApiClient, password: &str, node_id: Uuid) -> Result<()> {
    let vault = fetch_and_unlock_vault(api, password)?;
    println!("version | size_bytes | created_at | replaced_at | expires_at | name");
    for v in api.list_versions(node_id)? {
        let node = NodeResponse {
            id: node_id,
            parent_id: v.parent_id,
            is_dir: false,
            encrypted_meta_b64: v.encrypted_meta_b64,
            version: v.version,
            chunks: Vec::new(),
            updated_at: v.created_at,
            deleted_at: None,
        };
        let (_, size, name, _) = list_entry(&vault, &node);
        println!(
            "{} | {size} | {} | {} | {} | {name}",
            v.version, v.created_at, v.replaced_at, v.expires_at
        );
    }
    Ok(())
}

pub fn cmd_restore_version(
    api: &DriveApiClient,
    password: &str,
    node_id: Uuid,
    version: u64,
) -> Result<()> {
    let vault = fetch_and_unlock_vault(api, password)?;
    let current = api.get_node(node_id)?;
    if current.deleted_at.is_some() {
        bail!("node {node_id} is in the trash; run `drive-cli restore` first");
    }
    let old = api.get_version(node_id, version)?;
    let req = seal_restored_version(&vault, node_id, &current, version, old)?;
    let stored = api.commit_node(&req)?;
    // The server takes a commit of the same chunks for a retry and returns what it has.
    if stored.encrypted_meta_b64 != req.encrypted_meta_b64 {
        bail!("node {node_id} was changed at the same time; try again");
    }
    println!("Restored version {version} as version {}", stored.version);
    Ok(())
}

/// The commit that gives `current` the contents of `old`, its node at `old_version`. Refuses
/// unauthenticated details, because the commit would vouch for them.
fn seal_restored_version(
    vault: &UnlockedVault,
    node_id: Uuid,
    current: &NodeResponse,
    old_version: u64,
    old: NodeResponse,
) -> Result<CommitNodeRequest> {
    let old_binding = node_binding(&old)?;
    let current_binding = node_binding(current)?;
    if (old_binding.node_id, old_binding.version) != (node_id, old_version)
        || current_binding.node_id != node_id
    {
        bail!("the server returned a different file or version");
    }
    let metadata = open_file_metadata(vault, current, false)?
        .with_contents_of(&open_file_metadata(vault, &old, false)?, old_version);

    let version = current.version.checked_add(1).context("version overflow")?;
    let binding = NodeBinding {
        version: u64::try_from(version).context("version overflow")?,
        ..current_binding
    };
    let aad = node_metadata_aad(node_id, binding.version, NodeKind::File.as_u8());
    let sealed = match &vault.pq_keypair {
        Some(kp) => encrypt_metadata_pq(&kp.public, &metadata, &aad)?,
        None => encrypt_metadata(&vault.master_key, &metadata, &aad)?,
    };
    Ok(CommitNodeRequest {
        id: node_id,
        parent_id: current.parent_id,
        is_dir: false,
        encrypted_meta_b64: encode_b64(&authenticate_metadata(
            &vault.master_key,
            &binding,
            &sealed,
        )),
        version,
        chunks: old.chunks,
    })
}

#[cfg(test)]
mod tests {
    use drive_core::{decrypt_chunk, encrypt_chunk, generate_key, generate_pq_keypair, FileMetadata, VaultKeys};

    use super::*;

    fn node(vault: &UnlockedVault, id: Uuid, version: u64, meta: &FileMetadata) -> NodeResponse {
        let aad = node_metadata_aad(id, version, NodeKind::File.as_u8());
        let public = &vault.pq_keypair.as_ref().unwrap().public;
        let sealed = encrypt_metadata_pq(public, meta, &aad).unwrap();
        let binding = NodeBinding {
            node_id: id,
            parent_id: None,
            version,
            kind: NodeKind::File,
        };
        NodeResponse {
            id,
            parent_id: None,
            is_dir: false,
            encrypted_meta_b64: encode_b64(&authenticate_metadata(
                &vault.master_key,
                &binding,
                &sealed,
            )),
            version: version as i64,
            chunks: Vec::new(),
            updated_at: 0,
            deleted_at: None,
        }
    }

    fn commit_as_node(req: CommitNodeRequest) -> NodeResponse {
        NodeResponse {
            id: req.id,
            parent_id: req.parent_id,
            is_dir: req.is_dir,
            encrypted_meta_b64: req.encrypted_meta_b64,
            version: req.version,
            chunks: req.chunks,
            updated_at: 0,
            deleted_at: None,
        }
    }

    #[test]
    fn restored_versions_open_with_the_key_and_version_of_their_chunks() {
        let vault = UnlockedVault {
            keys: VaultKeys {
                master_key: generate_key(),
                pq_keypair: Some(generate_pq_keypair()),
            },
            older: Vec::new(),
        };
        let id = Uuid::new_v4();
        let meta = |name: &str| FileMetadata {
            name: name.to_string(),
            size_bytes: 3,
            mime_type: "text/plain".to_string(),
            file_key: generate_key(),
            blake3_hash: String::new(),
            content_version: None,
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        let first = meta("old name.txt");
        let chunk = encrypt_chunk(&first.file_key, id, 0, 1, b"one").unwrap();
        let v1 = node(&vault, id, 1, &first);
        let v2 = node(&vault, id, 2, &meta("new name.txt"));

        let v3 = seal_restored_version(&vault, id, &v2, 1, v1.clone()).unwrap();
        let v3 = commit_as_node(v3);
        // Restoring a restored version still refers to the version the chunks were sealed under.
        let v5 = seal_restored_version(&vault, id, &node(&vault, id, 4, &meta("x")), 3, v3.clone());
        for (node, name) in [(v3, "new name.txt"), (commit_as_node(v5.unwrap()), "x")] {
            let restored = open_file_metadata(&vault, &node, false).unwrap();
            let version = restored.chunk_version(node.version as u64);
            assert_eq!((restored.name.as_str(), version), (name, 1));
            let plain = decrypt_chunk(&restored.file_key, id, 0, version, &chunk).unwrap();
            assert_eq!(plain.as_slice(), b"one");
        }

        // The server cannot pass off another version as the requested one.
        assert!(seal_restored_version(&vault, id, &v2, 2, v1).is_err());
    }
}
