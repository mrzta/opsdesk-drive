//! Moving a node to another folder, with destination checks on decrypted metadata.

use super::{
    decrypt_node_summary, DriveClient, DriveError, NodeResponse,
};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(crate) fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

fn is_descendant(nodes: &[NodeResponse], ancestor: Uuid, candidate: Uuid) -> bool {
    if candidate == ancestor {
        return true;
    }
    let parents: HashMap<Uuid, Option<Uuid>> =
        nodes.iter().map(|node| (node.id, node.parent_id)).collect();
    let mut seen = HashSet::new();
    let mut id = candidate;
    while seen.insert(id) {
        let Some(&Some(parent)) = parents.get(&id) else {
            return false;
        };
        if parent == ancestor {
            return true;
        }
        id = parent;
    }
    false
}

fn find_name(vault: &super::UnlockedVault, node: &NodeResponse) -> Result<String, DriveError> {
    Ok(decrypt_node_summary(vault, node)?.0.name)
}

#[uniffi::export]
impl DriveClient {
    /// Move or rename a node using its existing name.
    pub fn move_node(
        &self,
        node_id: String,
        parent_id: Option<String>,
    ) -> Result<(), DriveError> {
        let parsed_id = parse_move_uuid(&node_id, "node_id")?;
        let parsed_parent = match parent_id {
            Some(id) if !id.trim().is_empty() => Some(parse_move_uuid(&id, "parent_id")?),
            _ => None,
        };
        // First, as it goes on by itself if the keys were replaced.
        self.list_known()?;
        let vault = self.fetch_and_unlock_vault()?;
        let nodes: Vec<NodeResponse> = self
            .get_json("nodes")?;

        let current = nodes
            .iter()
            .find(|node| node.id == parsed_id)
            .ok_or_else(|| DriveError::NotFound {
                message: "the item could not be found".to_string(),
            })?;
        let moving_name = find_name(&vault, current)?;

        if let Some(target_id) = parsed_parent {
            let target = nodes
                .iter()
                .find(|node| node.id == target_id)
                .ok_or_else(|| DriveError::NotFound {
                    message: "the destination folder could not be found".to_string(),
                })?;
            if !target.is_dir {
                return Err(DriveError::InvalidArgument {
                    message: "the destination must be a folder".to_string(),
                });
            }
            if current.is_dir && is_descendant(&nodes, parsed_id, target_id) {
                return Err(DriveError::InvalidArgument {
                    message: "a folder cannot be moved into itself or one of its folders"
                        .to_string(),
                });
            }
        }

        for sibling in nodes.iter().filter(|node| {
            node.id != parsed_id && node.parent_id == parsed_parent
        }) {
            let sibling_name = find_name(&vault, sibling)?;
            if name_key(&sibling_name) == name_key(&moving_name) {
                return Err(DriveError::InvalidArgument {
                    message: "an item with that name already exists in the destination"
                        .to_string(),
                });
            }
        }

        self.rename_node(node_id, moving_name, parsed_parent.map(|id| id.to_string()))
    }
}

fn parse_move_uuid(value: &str, field: &str) -> Result<Uuid, DriveError> {
    Uuid::parse_str(value.trim()).map_err(|_| DriveError::InvalidArgument {
        message: format!("{field} is not valid"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::ChunkRefDto;

    #[test]
    fn name_keys_ignore_case_and_surrounding_space() {
        assert_eq!(name_key(" Report.TXT "), name_key("report.txt"));
    }

    fn node(id: Uuid, parent_id: Option<Uuid>, is_dir: bool) -> NodeResponse {
        NodeResponse {
            id,
            parent_id,
            is_dir,
            encrypted_meta_b64: String::new(),
            version: 1,
            chunks: Vec::<ChunkRefDto>::new(),
            created_at: None,
            contents_at: None,
            updated_at: 0,
            deleted_at: None,
        }
    }

    #[test]
    fn descendant_check_catches_self_and_nested_folders() {
        let folder = Uuid::new_v4();
        let child = Uuid::new_v4();
        let grandchild = Uuid::new_v4();
        let nodes = vec![
            node(folder, None, true),
            node(child, Some(folder), true),
            node(grandchild, Some(child), true),
        ];
        assert!(is_descendant(&nodes, folder, folder));
        assert!(is_descendant(&nodes, folder, child));
        assert!(is_descendant(&nodes, folder, grandchild));
        assert!(!is_descendant(&nodes, grandchild, folder));
    }
}
