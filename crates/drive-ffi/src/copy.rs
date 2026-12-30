//! A second copy of a file in the drive. Each piece of a file opens only for that file, so the contents are
//! read from the server and sealed anew, piece by piece, without touching the disk of this device.

use std::{collections::HashSet, sync::Arc};

use drive_core::{generate_key, Marks};
use uuid::Uuid;

use super::{
    move_node::name_key, names, node_binding, open_verified_file_metadata, parse_uuid, reader, DriveClient,
    DriveError, NewFile, TransferProgress, UploadResult, DEFAULT_FILE_VERSION,
};

/// `name` with "copy" before its ending, and with a number if that is taken too.
pub(crate) fn copy_name(name: &str, taken: &HashSet<String>) -> String {
    let dot = name.rfind('.').filter(|at| *at > 0).unwrap_or(name.len());
    let (stem, ending) = name.split_at(dot);
    // A copy of a copy is the next copy.
    let stem = match stem.rsplit_once(" copy") {
        Some((before, number))
            if !before.is_empty()
                && (number.is_empty() || number.strip_prefix(' ').is_some_and(|n| n.parse::<u32>().is_ok())) =>
        {
            before
        }
        _ => stem,
    };
    (1u64..)
        .map(|number| match number {
            1 => format!("{stem} copy{ending}"),
            _ => format!("{stem} copy {number}{ending}"),
        })
        .find(|free| !taken.contains(&name_key(free)))
        .expect("there are more numbers than names")
}

#[uniffi::export]
impl DriveClient {
    /// Store a file a second time, next to the first one, as "name copy". Stars and albums stay with the
    /// first one. Cancelling stores nothing.
    pub fn copy_file(
        &self,
        node_id: String,
        progress: Option<Arc<dyn TransferProgress>>,
    ) -> Result<UploadResult, DriveError> {
        let id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let node = self.find_node(id)?.filter(|node| node.deleted_at.is_none() && !node.is_dir).ok_or_else(
            || DriveError::NotFound { message: "only a file that is in the drive can be copied".to_string() },
        )?;
        self.refuse_older_copy(Some(&node))?;
        let metadata = open_verified_file_metadata(&vault, &node)?;
        let version = node_binding(&node)?.version;

        let folder = node.parent_id.map(|id| id.to_string());
        let beside = self.list_known()?;
        let taken = beside.iter().filter(|other| other.parent_id == folder).map(|other| name_key(&other.name));
        let name = copy_name(&metadata.name, &taken.collect());
        // An upload of this name waits until the copy is there, and then becomes its next version.
        let _claim = self.names.claim(names::Place { parent: node.parent_id, is_dir: false, name: name.clone() });
        let new = NewFile {
            node_id: Uuid::new_v4(),
            version: DEFAULT_FILE_VERSION,
            parent_id: node.parent_id,
            name,
            mime_type: metadata.mime_type.clone(),
            size_bytes: metadata.size_bytes,
            file_key: generate_key(),
            marks: Marks {
                taken_at: metadata.taken_at,
                dated_by_owner: metadata.dated_by_owner,
                ..Marks::default()
            },
            taken_at: metadata.taken_at,
            resume_digest: None,
        };
        // Reading to the end fails if the contents are not what was stored, and then nothing is kept.
        let contents = reader::Contents::new(self, &node, &metadata, version);
        self.store_contents(&vault, new, contents, progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_gets_a_name_that_is_free() {
        let taken = |names: &[&str]| names.iter().map(|name| name_key(name)).collect::<HashSet<_>>();
        assert_eq!(copy_name("Plan.pdf", &taken(&["Plan.pdf"])), "Plan copy.pdf");
        assert_eq!(copy_name("Plan.pdf", &taken(&["plan COPY.pdf"])), "Plan copy 2.pdf");
        assert_eq!(copy_name("Plan copy.pdf", &taken(&["Plan copy.pdf"])), "Plan copy 2.pdf");
        assert_eq!(copy_name("Plan copy 2.pdf", &taken(&["plan copy.pdf", "plan copy 2.pdf"])), "Plan copy 3.pdf");
        assert_eq!(copy_name("notes", &taken(&[])), "notes copy");
        assert_eq!(copy_name(".profile", &taken(&[])), ".profile copy");
        assert_eq!(copy_name("archive.tar.gz", &taken(&[])), "archive.tar copy.gz");
        // Not every "copy" in a name is one of ours.
        assert_eq!(copy_name("Hard copy.pdf", &taken(&["Hard copy.pdf"])), "Hard copy 2.pdf");
        assert_eq!(copy_name(" copy.pdf", &taken(&[])), " copy copy.pdf");
        assert_eq!(copy_name("My copybook.txt", &taken(&[])), "My copybook copy.txt");
    }
}
