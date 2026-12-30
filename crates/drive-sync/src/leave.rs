//! Taking the drive off this device when somebody signs out.
//!
//! What the vault has just as it is here goes without a question. What is only here, because it was never
//! stored or was changed since, goes only if the person was told and said yes.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use anyhow::Result;
use uuid::Uuid;

use crate::{
    engine::{LocalFolder, LocalItem},
    vault::Node,
};

/// Files of which the only copy may be on this device, relative to the folder. `stored` is what the vault
/// has now.
pub fn only_here(folder: &impl LocalFolder, stored: &HashMap<Uuid, Node>) -> Result<Vec<PathBuf>> {
    let items = folder.scan()?;
    let is_stored = stored_as_here(folder, &items, stored);
    let mut only: Vec<PathBuf> =
        items.iter().filter(|item| !item.is_dir && !is_stored(item)).map(|item| item.path.clone()).collect();
    only.sort();
    Ok(only)
}

/// Remove what the vault has from a folder that nothing syncs any more, and return the files that are still
/// there: those that are only here, and those that another program keeps open.
pub fn remove_stored(folder: &impl LocalFolder, stored: &HashMap<Uuid, Node>) -> Result<Vec<PathBuf>> {
    let mut items = folder.scan()?;
    // Deepest first, so that folders are empty by the time it is their turn.
    items.sort_by_key(|item| std::cmp::Reverse(item.path.components().count()));
    let is_stored = stored_as_here(folder, &items, stored);
    let mut left = Vec::new();
    for item in &items {
        let gone = is_stored(item)
            && item.tag.as_ref().is_some_and(|tag| folder.remove(&item.path, tag).is_ok());
        // A folder that stays has something in it that stays, or nothing worth telling.
        if !gone && !item.is_dir {
            left.push(item.path.clone());
        }
    }
    left.sort();
    Ok(left)
}

/// Tells whether the vault has an item with the contents that it has here.
fn stored_as_here(
    folder: &impl LocalFolder,
    items: &[LocalItem],
    stored: &HashMap<Uuid, Node>,
) -> impl Fn(&LocalItem) -> bool {
    // Of two items with the same tag, one is a copy that the vault does not know.
    let (mut seen, mut twice) = (HashSet::new(), HashSet::new());
    for tag in items.iter().filter_map(|item| item.tag.as_ref()) {
        if !seen.insert(tag.id) {
            twice.insert(tag.id);
        }
    }
    move |item| {
        let Some(tag) = item.tag.as_ref().filter(|tag| !item.edited && !twice.contains(&tag.id)) else {
            return false;
        };
        // Its contents were never on this device, so they are nowhere but in the vault.
        if !item.is_dir && !folder.is_here(&item.path) {
            return true;
        }
        stored.get(&tag.id).is_some_and(|node| {
            // An older version of a file is in its history.
            node.is_dir() == item.is_dir && (item.is_dir || node.content_version() >= tag.content_version)
        })
    }
}
