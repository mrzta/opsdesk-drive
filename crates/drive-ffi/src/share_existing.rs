//! Sharing a folder that is in the own drive already. Its contents move into a new shared folder. Each file
//! brings its key and its id along, so only the details are sealed anew here, and the server hands the encrypted
//! pieces over by itself. Nobody sees the new folder until everything is in it, and only then does the old one go
//! to the trash. If anything goes wrong before that, the own drive is as it was.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc,
    },
    thread,
    time::Duration,
};

use drive_core::{
    authenticate_metadata, encode_b64, encrypt_metadata, encrypt_metadata_pq, encrypt_node_metadata,
    encrypt_node_metadata_pq, node_metadata_aad, NodeKind, NodeMetadata,
};
use serde::Deserialize;
use uuid::Uuid;

use super::{
    node_binding, open_verified_file_metadata, open_verified_node_metadata, parallel, parse_uuid, report, DriveClient,
    DriveError, NodeResponse, TransferProgress, UnlockedVault, VaultKeys,
};

/// How often to look again if something in the folder is changed meanwhile.
const ROUNDS: usize = 5;
/// A short break in the connection must not end what may have run for an hour.
const TRIES: u64 = 4;
const CONFLICT: u16 = 409;
const FULL: u16 = 507;

#[derive(Deserialize)]
struct Brought {
    left: u64,
}

/// What is in the folder `root`, each folder before what is in it.
fn inside(nodes: &[NodeResponse], root: Uuid) -> Vec<&NodeResponse> {
    let mut children: HashMap<Uuid, Vec<&NodeResponse>> = HashMap::new();
    for node in nodes {
        if let Some(parent) = node.parent_id {
            children.entry(parent).or_default().push(node);
        }
    }
    let (mut found, mut seen, mut parent, mut at) = (Vec::new(), HashSet::from([root]), root, 0);
    loop {
        found.extend(children.remove(&parent).into_iter().flatten().filter(|node| seen.insert(node.id)));
        let Some(next) = found.get(at) else { return found };
        parent = next.id;
        at += 1;
    }
}

fn details(vault: &UnlockedVault, node: &NodeResponse) -> Result<NodeMetadata, DriveError> {
    if node.is_dir {
        return Ok(open_verified_node_metadata(vault, node)?);
    }
    Ok(NodeMetadata::File(open_verified_file_metadata(vault, node)?))
}

fn bytes_in(node: &NodeResponse) -> u64 {
    node.chunks.iter().map(|chunk| chunk.size_bytes.unsigned_abs()).sum()
}

fn is_changed(error: &DriveError) -> bool {
    matches!(error, DriveError::Server { status: CONFLICT, .. })
}

#[uniffi::export]
impl DriveClient {
    /// Makes a shared folder of a folder in the own drive, with everything in it, and returns its id. The folder
    /// itself goes to the trash with the earlier versions of its files. `my_name` is what members will see.
    /// Cancelling leaves everything as it was.
    pub fn share_existing_folder(
        &self,
        node_id: String,
        my_name: String,
        progress: Option<Arc<dyn TransferProgress>>,
    ) -> Result<String, DriveError> {
        if self.folder.is_some() {
            return Err(DriveError::InvalidArgument {
                message: "this folder is in a shared folder already".to_string(),
            });
        }
        let root = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let nodes: Vec<NodeResponse> = self.get_json("nodes")?;
        let node = nodes.iter().find(|node| node.id == root && node.is_dir).ok_or_else(not_there)?;
        self.refuse_older_copy(Some(node))?;
        let NodeMetadata::Directory(folder) = open_verified_node_metadata(&vault, node)? else { return Err(not_there()) };
        // Whatever does not open shows before anything is made.
        for node in inside(&nodes, root) {
            details(&vault, node)?;
        }
        report(progress.as_ref(), 0, inside(&nodes, root).into_iter().map(bytes_in).sum())?;

        let (id, keys) = self.make_folder(&folder.name, &my_name, true)?;
        let done = self.fill(&vault, id, &keys, root, nodes, progress.as_ref());
        if done.is_ok() || self.is_finished(id) {
            return Ok(id.to_string());
        }
        // Otherwise the server does this after an hour or two.
        let _ = self.folders_delete(&format!("/{id}/items"));
        done.map(|()| id.to_string()).map_err(|error| match error {
            DriveError::Server { status: FULL, .. } => DriveError::Server {
                status: FULL,
                message: "there is not enough space to share this folder: its files count twice until the trash is emptied"
                    .to_string(),
            },
            error => error,
        })
    }
}

fn not_there() -> DriveError {
    DriveError::NotFound { message: "this folder is not in your drive any more".to_string() }
}

impl DriveClient {
    /// The answer to the last step can get lost, with the connection that this then has to wait for.
    fn is_finished(&self, id: Uuid) -> bool {
        for wait in 1..=TRIES {
            match self.has_folder(id) {
                Err(DriveError::Network { .. }) if wait < TRIES => thread::sleep(Duration::from_secs(wait)),
                there => return there.unwrap_or(false),
            }
        }
        false
    }

    fn fill(
        &self,
        vault: &UnlockedVault,
        folder: Uuid,
        keys: &VaultKeys,
        root: Uuid,
        mut nodes: Vec<NodeResponse>,
        progress: Option<&Arc<dyn TransferProgress>>,
    ) -> Result<(), DriveError> {
        // At which version, and in which folder.
        let mut there: HashMap<Uuid, (i64, Option<Uuid>)> = HashMap::new();
        for round in 1.. {
            let all = inside(&nodes, root);
            let total = all.iter().map(|node| bytes_in(node)).sum();
            let missing = |node: &&NodeResponse| there.get(&node.id) != Some(&(node.version, node.parent_id));
            let (folders, files): (Vec<_>, Vec<_>) = all.into_iter().filter(missing).partition(|node| node.is_dir);
            let done = AtomicU64::new(total - files.iter().map(|node| bytes_in(node)).sum::<u64>());
            // Each folder has to be there before what is in it, but files do not wait for each other.
            let mut result = Ok(());
            for (width, items) in [(1, folders), (parallel::REQUESTS, files)] {
                let mut items = items.into_iter();
                result = result.and_then(|()| {
                    parallel::in_order(
                        width,
                        || Ok(items.next()),
                        |node| {
                            let stop = || report(progress, done.load(Relaxed), total).is_err();
                            Ok((node, self.bring(vault, folder, keys, root, node, &stop)?))
                        },
                        |(node, version)| {
                            there.insert(node.id, (version, node.parent_id));
                            let bytes = bytes_in(node);
                            report(progress, done.fetch_add(bytes, Relaxed) + bytes, total)
                        },
                    )
                });
            }
            let result = result.and_then(|()| {
                // From here on it cannot be stopped any more.
                report(progress, total, total)?;
                self.folders_post(&format!("/{folder}/finish"), &serde_json::json!({ "from": root }))
            });
            match result {
                Err(error) if is_changed(&error) && round < ROUNDS => nodes = self.get_json("nodes")?,
                Err(error) if is_changed(&error) => {
                    return Err(DriveError::Server {
                        status: CONFLICT,
                        message: "something in this folder keeps changing; try again when no device is uploading to it"
                            .to_string(),
                    });
                }
                done => return done.map(drop),
            }
        }
        unreachable!("it returns after the last round")
    }

    /// Takes one item over, and returns the version it was taken at.
    fn bring(
        &self,
        vault: &UnlockedVault,
        folder: Uuid,
        keys: &VaultKeys,
        root: Uuid,
        node: &NodeResponse,
        stop: &dyn Fn() -> bool,
    ) -> Result<i64, DriveError> {
        let mut binding = node_binding(node)?;
        binding.parent_id = binding.parent_id.filter(|parent| *parent != root);
        let sealed = match details(vault, node)? {
            NodeMetadata::File(file) => {
                let (mut file, version) = self.with_one_key(vault, node, file, binding.version)?;
                binding.version = version;
                // Stars and albums are the owner's alone, and an album's name can say a lot.
                file.starred = false;
                file.albums.clear();
                let aad = node_metadata_aad(node.id, version, NodeKind::File.as_u8());
                match &keys.pq_keypair {
                    Some(pair) => encrypt_metadata_pq(&pair.public, &file, &aad)?,
                    None => encrypt_metadata(&keys.master_key, &file, &aad)?,
                }
            }
            NodeMetadata::Directory(mut dir) => {
                dir.starred = false;
                let dir = NodeMetadata::Directory(dir);
                match &keys.pq_keypair {
                    Some(pair) => encrypt_node_metadata_pq(&pair.public, node.id, binding.version, &dir)?,
                    None => encrypt_node_metadata(&keys.master_key, node.id, binding.version, &dir)?,
                }
            }
        };
        let version = i64::try_from(binding.version)
            .map_err(|_| DriveError::Integrity { message: "version overflow".to_string() })?;
        let item = serde_json::json!({
            "id": node.id,
            "parent_id": binding.parent_id,
            "version": version,
            "encrypted_meta_b64": encode_b64(&authenticate_metadata(&keys.master_key, &binding, &sealed)),
        });
        let mut failed = 0;
        loop {
            if stop() {
                return Err(DriveError::Cancelled);
            }
            let answer = self
                .folders_post(&format!("/{folder}/items"), &item)
                .and_then(|answer| Ok(answer.json::<Brought>()?));
            match answer {
                Ok(Brought { left: 0 }) => return Ok(version),
                Ok(_) => failed = 0,
                Err(DriveError::Network { .. } | DriveError::Server { status: 502..=504, .. }) if failed + 1 < TRIES => {
                    failed += 1;
                    thread::sleep(Duration::from_secs(failed));
                }
                Err(error) => return Err(error),
            }
        }
    }
}
