//! What happened in the vault, newest first. The server sends sealed details for each change; names
//! are decrypted here, on the client.

use serde::Deserialize;
use uuid::Uuid;

use super::{
    check_response, decrypt_node_summary, open_verified_file_metadata, Details, DriveClient, DriveError,
    NodeResponse, UnlockedVault, NODE_REQUEST_TIMEOUT,
};

/// One change shown on the Activity page.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ActivityEntry {
    pub seq_id: i64,
    pub node_id: String,
    /// `added`, `changed`, `moved`, `deleted` or `restored`.
    pub kind: String,
    /// Decrypted name, or a plain fallback when the details are no longer available.
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub timestamp: i64,
}

/// A page of [`ActivityEntry`] items and the cursor for older ones.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ActivityList {
    pub entries: Vec<ActivityEntry>,
    pub next_before_seq: Option<i64>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct ActivitySnapshotDto {
    parent_id: Option<Uuid>,
    is_dir: bool,
    version: i64,
    encrypted_meta_b64: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ActivityEventDto {
    seq_id: i64,
    node_id: Uuid,
    action: String,
    created_at: i64,
    snapshot: Option<ActivitySnapshotDto>,
    previous_action: Option<String>,
    previous_snapshot: Option<ActivitySnapshotDto>,
}

#[derive(Debug, Deserialize)]
struct ActivityListDto {
    events: Vec<ActivityEventDto>,
    next_before_seq: Option<i64>,
    has_more: bool,
}

struct DecodedSnapshot {
    name: String,
    size_bytes: u64,
    is_dir: bool,
    content_version: Option<u64>,
    chunk_version: u64,
}

fn decode_snapshot(
    vault: &UnlockedVault,
    node_id: Uuid,
    snapshot: &ActivitySnapshotDto,
) -> Option<DecodedSnapshot> {
    let node = NodeResponse {
        id: node_id,
        parent_id: snapshot.parent_id,
        is_dir: snapshot.is_dir,
        encrypted_meta_b64: snapshot.encrypted_meta_b64.clone(),
        version: snapshot.version,
        chunks: Vec::new(),
        created_at: None,
        contents_at: None,
        updated_at: 0,
        deleted_at: None,
    };
    if !snapshot.is_dir && let Ok(meta) = open_verified_file_metadata(vault, &node) {
        let version = u64::try_from(snapshot.version).ok()?;
        return Some(DecodedSnapshot {
            chunk_version: meta.chunk_version(version),
            name: meta.name,
            size_bytes: meta.size_bytes,
            is_dir: false,
            content_version: meta.content_version,
        });
    }
    let (Details { name, size_bytes, .. }, verified) = decrypt_node_summary(vault, &node).ok()?;
    let name = if verified {
        name
    } else {
        format!("[Unverified] {name}")
    };
    Some(DecodedSnapshot {
        name,
        size_bytes,
        is_dir: snapshot.is_dir,
        content_version: None,
        chunk_version: 0,
    })
}

fn classify_kind(
    action: &str,
    previous_action: Option<&str>,
    parent_changed: bool,
    restored_version: bool,
) -> &'static str {
    if action.eq_ignore_ascii_case("DELETE") {
        return "deleted";
    }
    match previous_action {
        None => "added",
        Some(previous) if previous.eq_ignore_ascii_case("DELETE") => "restored",
        Some(_) if parent_changed => "moved",
        Some(_) if restored_version => "restored",
        Some(_) => "changed",
    }
}

fn build_entry(vault: &UnlockedVault, event: &ActivityEventDto) -> ActivityEntry {
    let current = event
        .snapshot
        .as_ref()
        .and_then(|snapshot| decode_snapshot(vault, event.node_id, snapshot));
    let previous = event
        .previous_snapshot
        .as_ref()
        .and_then(|snapshot| decode_snapshot(vault, event.node_id, snapshot));

    let parent_changed = match (&event.snapshot, &event.previous_snapshot) {
        (Some(current), Some(previous)) => current.parent_id != previous.parent_id,
        _ => false,
    };
    let restored_version = match (&current, &previous) {
        (Some(current), Some(previous)) => {
            current.content_version.is_some()
                && current.chunk_version != previous.chunk_version
                && current.name == previous.name
        }
        _ => false,
    };
    let kind = classify_kind(
        &event.action,
        event.previous_action.as_deref(),
        parent_changed,
        restored_version,
    );
    let fallback = if kind == "deleted" {
        "Deleted item"
    } else {
        "Item no longer available"
    };
    let (name, is_dir, size_bytes) = match current {
        Some(current) => (current.name, current.is_dir, current.size_bytes),
        None => (
            fallback.to_string(),
            event
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.is_dir),
            0,
        ),
    };

    ActivityEntry {
        seq_id: event.seq_id,
        node_id: event.node_id.to_string(),
        kind: kind.to_string(),
        name,
        is_dir,
        size_bytes,
        timestamp: event.created_at,
    }
}

#[uniffi::export]
impl DriveClient {
    /// Newest first activity, paged with `before_seq` (the oldest seq of the previous page).
    /// Names are decrypted here, never sent to the server.
    pub fn list_activity(
        &self,
        limit: u32,
        before_seq: Option<i64>,
    ) -> Result<ActivityList, DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let mut url = format!("{}/api/v1/activity", self.base_url);
        let mut separator = '?';
        if limit > 0 {
            url.push_str(&format!("{separator}limit={limit}"));
            separator = '&';
        }
        if let Some(seq) = before_seq {
            url.push_str(&format!("{separator}before_seq={seq}"));
        }
        let resp = self
            .with_auth(self.http.get(&url))
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        let page: ActivityListDto = check_response(resp)?.json()?;
        Ok(ActivityList {
            entries: page
                .events
                .iter()
                .map(|event| build_entry(&vault, event))
                .collect(),
            next_before_seq: page.next_before_seq,
            has_more: page.has_more,
        })
    }
}

#[cfg(test)]
mod tests {
    use drive_core::{
        VaultKeys,
        authenticate_metadata, encode_b64, encrypt_metadata_pq, generate_key, generate_pq_keypair,
        node_metadata_aad, FileMetadata, NodeBinding, NodeKind,
    };

    use super::*;

    fn snapshot(
        vault: &UnlockedVault,
        node_id: Uuid,
        version: i64,
        parent_id: Option<Uuid>,
        name: &str,
        content_version: Option<u64>,
        tag: bool,
    ) -> ActivitySnapshotDto {
        let metadata = FileMetadata {
            name: name.to_string(),
            size_bytes: 12,
            mime_type: "text/plain".to_string(),
            file_key: generate_key(),
            blake3_hash: String::new(),
            content_version,
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        let public = &vault.pq_keypair.as_ref().unwrap().public;
        let aad = node_metadata_aad(node_id, version as u64, NodeKind::File.as_u8());
        let sealed = encrypt_metadata_pq(public, &metadata, &aad).unwrap();
        let binding = NodeBinding {
            node_id,
            parent_id,
            version: version as u64,
            kind: NodeKind::File,
        };
        let raw = if tag {
            authenticate_metadata(&vault.master_key, &binding, &sealed)
        } else {
            sealed
        };
        ActivitySnapshotDto {
            parent_id,
            is_dir: false,
            version,
            encrypted_meta_b64: encode_b64(&raw),
        }
    }

    fn event(
        node_id: Uuid,
        action: &str,
        snapshot: Option<ActivitySnapshotDto>,
        previous_action: Option<&str>,
        previous_snapshot: Option<ActivitySnapshotDto>,
    ) -> ActivityEventDto {
        ActivityEventDto {
            seq_id: 1,
            node_id,
            action: action.to_string(),
            created_at: 1_700_000_000,
            snapshot,
            previous_action: previous_action.map(str::to_string),
            previous_snapshot,
        }
    }

    #[test]
    fn kinds_cover_add_change_move_delete_and_restore() {
        assert_eq!(classify_kind("UPSERT", None, false, false), "added");
        assert_eq!(classify_kind("UPSERT", Some("UPSERT"), false, false), "changed");
        assert_eq!(classify_kind("UPSERT", Some("UPSERT"), true, false), "moved");
        assert_eq!(classify_kind("UPSERT", Some("UPSERT"), false, true), "restored");
        assert_eq!(classify_kind("UPSERT", Some("DELETE"), false, false), "restored");
        assert_eq!(classify_kind("DELETE", Some("UPSERT"), false, false), "deleted");
        assert_eq!(classify_kind("delete", None, false, false), "deleted");
    }

    #[test]
    fn deleted_and_unavailable_entries_do_not_expose_node_ids() {
        let vault = UnlockedVault {
            folder_key: None,
            keys: VaultKeys {
                master_key: generate_key(),
                pq_keypair: Some(generate_pq_keypair()),
            },
            older: Vec::new(),
        };
        let node_id = Uuid::new_v4();
        let deleted = build_entry(
            &vault,
            &event(node_id, "DELETE", None, Some("UPSERT"), None),
        );
        assert_eq!(deleted.kind, "deleted");
        assert_eq!(deleted.name, "Deleted item");
        assert!(!deleted.name.contains(&node_id.to_string()));

        let unavailable = build_entry(
            &vault,
            &event(node_id, "UPSERT", None, Some("UPSERT"), None),
        );
        assert_eq!(unavailable.kind, "changed");
        assert_eq!(unavailable.name, "Item no longer available");
        assert!(!unavailable.name.contains(&node_id.to_string()));
    }

    #[test]
    fn opens_names_and_decides_from_sealed_snapshots() {
        let vault = UnlockedVault {
            folder_key: None,
            keys: VaultKeys {
                master_key: generate_key(),
                pq_keypair: Some(generate_pq_keypair()),
            },
            older: Vec::new(),
        };
        let node_id = Uuid::new_v4();
        let v1 = snapshot(&vault, node_id, 1, None, "report.txt", None, true);
        assert!(!v1.encrypted_meta_b64.contains("report.txt"));

        let added = build_entry(&vault, &event(node_id, "UPSERT", Some(v1.clone()), None, None));
        assert_eq!(
            (added.kind.as_str(), added.name.as_str(), added.size_bytes),
            ("added", "report.txt", 12)
        );

        let deleted = build_entry(
            &vault,
            &event(node_id, "DELETE", Some(v1.clone()), Some("UPSERT"), Some(v1.clone())),
        );
        assert_eq!((deleted.kind.as_str(), deleted.name.as_str()), ("deleted", "report.txt"));

        let restored = build_entry(
            &vault,
            &event(node_id, "UPSERT", Some(v1.clone()), Some("DELETE"), Some(v1.clone())),
        );
        assert_eq!((restored.kind.as_str(), restored.name.as_str()), ("restored", "report.txt"));

        let folder = Uuid::new_v4();
        let v2 = snapshot(&vault, node_id, 2, Some(folder), "report.txt", None, true);
        let moved = build_entry(
            &vault,
            &event(node_id, "UPSERT", Some(v2.clone()), Some("UPSERT"), Some(v1.clone())),
        );
        assert_eq!(moved.kind, "moved");

        // Restoring an older version keeps name and folder but points at older contents.
        let v3_restored = snapshot(&vault, node_id, 3, Some(folder), "report.txt", Some(1), true);
        let previous_v2 = snapshot(&vault, node_id, 2, Some(folder), "report.txt", None, true);
        let restored_version = build_entry(
            &vault,
            &event(node_id, "UPSERT", Some(v3_restored), Some("UPSERT"), Some(previous_v2)),
        );
        assert_eq!(restored_version.kind, "restored");

        // Unverified details are marked, and unreadable ones never expose a node id.
        let forged = snapshot(&vault, node_id, 1, None, "forged.txt", None, false);
        let unverified = build_entry(&vault, &event(node_id, "UPSERT", Some(forged), None, None));
        assert_eq!(unverified.name, "[Unverified] forged.txt");

        let mut wrong_place =
            snapshot(&vault, node_id, 1, Some(folder), "elsewhere.txt", None, true);
        wrong_place.parent_id = None;
        let broken = build_entry(&vault, &event(node_id, "UPSERT", Some(wrong_place), None, None));
        assert_eq!(broken.name, "Item no longer available");
        assert!(!broken.name.contains(&node_id.to_string()));
    }

    #[cfg(not(target_os = "windows"))]
    mod server_tests {
        use std::path::{Path, PathBuf};

        use drive_server::{build_router, AppState, BlobStore};
        use sqlx::PgPool;
        use uuid::Uuid;

        use crate::DriveClient;

        use super::super::ActivityList;

        const TOKEN: &str = "test-token";
        const PASSWORD: &str = "correct horse";

        struct TempDir(PathBuf);

        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        #[sqlx::test(migrations = "../drive-server/migrations")]
        #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
        async fn lists_activity_pages_through_the_real_server(pool: PgPool) {
            let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-ffi-{}", Uuid::new_v4())));
            let blobs = BlobStore::new(dir.0.join("data"), 1024);
            blobs.init().await.unwrap();
            let app = build_router(AppState {
                pool: pool.into(),
                blobs,
                api_token: TOKEN.to_string(),
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let server = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await });
            let path = dir.0.clone();
            tokio::task::spawn_blocking(move || scenario(&server, &path))
                .await
                .unwrap();
        }

        fn scenario(server: &str, dir: &Path) {
            let client = DriveClient::new(server.into(), Some(TOKEN.into()), PASSWORD.into()).unwrap();
            client.init_keystore(false).unwrap();
            let source = dir.join("source.txt");
            std::fs::write(&source, b"hello activity").unwrap();
            let id = client
                .upload_file(
                    source.to_str().unwrap().into(),
                    "report.txt".into(),
                    "text/plain".into(),
                    None,
                    false,
                )
                .unwrap()
                .node_id;
            client.delete_node(id.clone()).unwrap();
            client.restore_from_trash(id.clone(), false).unwrap();

            let first: ActivityList = client.list_activity(2, None).unwrap();
            assert_eq!(first.entries.len(), 2);
            assert_eq!(
                (first.entries[0].kind.as_str(), first.entries[0].name.as_str()),
                ("restored", "report.txt")
            );
            assert_eq!(
                (first.entries[1].kind.as_str(), first.entries[1].name.as_str()),
                ("deleted", "report.txt")
            );
            assert!(first.has_more);
            let cursor = first.next_before_seq.unwrap();
            let second = client.list_activity(2, Some(cursor)).unwrap();
            assert_eq!(second.entries.len(), 1);
            assert_eq!(
                (second.entries[0].kind.as_str(), second.entries[0].name.as_str()),
                ("added", "report.txt")
            );
            assert!(!second.has_more);
            assert_eq!(second.next_before_seq, None);
        }
    }
}
