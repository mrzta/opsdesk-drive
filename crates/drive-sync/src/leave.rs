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

/// The person is not in a shared folder any more, so nobody can ask what is in it. What came from there as it is
/// here goes where it can be got back from. The rest stays, and is returned: nobody else has it.
pub fn retire(folder: &impl LocalFolder) -> Result<Vec<PathBuf>> {
    let (mut came, mut left) = by_notes(folder)?;
    came.sort_by_key(|item| std::cmp::Reverse(item.path.components().count()));
    for item in came {
        let gone = item.tag.as_ref().is_some_and(|tag| folder.recycle(&item.path, tag).is_ok());
        if !gone && !item.is_dir {
            left.push(item.path);
        }
    }
    left.sort();
    Ok(left)
}

/// The server was put back from a backup, and does not have this shared folder. So from now on nothing that is here
/// counts as if it had come from there.
pub fn keep_all(folder: &impl LocalFolder) -> Result<()> {
    for item in folder.scan()? {
        if !item.is_dir && !item.edited && item.tag.is_some() && folder.is_here(&item.path) {
            folder.mark_edited(&item.path)?;
        }
    }
    Ok(())
}

/// Files that never went to a shared folder which nobody can ask about any more, or were changed since.
pub fn never_sent(folder: &impl LocalFolder) -> Result<Vec<PathBuf>> {
    let mut never = by_notes(folder)?.1;
    never.sort();
    Ok(never)
}

/// Like [`remove_stored`], for a folder that nobody can ask about any more.
pub fn remove_sent(folder: &impl LocalFolder) -> Result<()> {
    let mut came = by_notes(folder)?.0;
    came.sort_by_key(|item| std::cmp::Reverse(item.path.components().count()));
    for item in came {
        // One that another program has open stays, and is named afterwards.
        let _ = item.tag.as_ref().map(|tag| folder.remove(&item.path, tag));
    }
    Ok(())
}

/// What came from the vault and is as it came, and the files of which that is not known.
fn by_notes(folder: &impl LocalFolder) -> Result<(Vec<LocalItem>, Vec<PathBuf>)> {
    let items = folder.scan()?;
    let mut times: HashMap<Uuid, usize> = HashMap::new();
    for tag in items.iter().filter_map(|item| item.tag.as_ref()) {
        *times.entry(tag.id).or_default() += 1;
    }
    // Of two with the same tag, one is a copy that somebody made here.
    let came = |item: &LocalItem| item.tag.as_ref().is_some_and(|tag| !item.edited && times[&tag.id] == 1);
    let (came, rest): (Vec<_>, Vec<_>) = items.into_iter().partition(came);
    Ok((came, rest.into_iter().filter(|item| !item.is_dir).map(|item| item.path).collect()))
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
