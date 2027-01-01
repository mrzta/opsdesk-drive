//! Before syncing is turned on.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{bail, Context, Result};
use drive_desktop::{places::Places, session::Session, sync};
use drive_sync::{
    linux::{self, HIDDEN},
    vault::Vault,
};
use uuid::Uuid;

use crate::{
    desktop::{sign_in, SignIn},
    words,
};

pub fn connect(session: &Session) -> Result<Vault> {
    let (token, key) = session.keys();
    Vault::from_session(&session.server, token, key)
}

/// The folder for a vault, whether it is there already or not.
pub fn folder_of(places: &Places, session: &Session, vault: &Vault) -> Result<PathBuf> {
    let known = sync::known_folders(places);
    Ok(linux::folder_for(&places.home, &session.shown_server(), &vault.fingerprint(), &known))
}

fn open() -> Result<(Session, Arc<Vault>)> {
    let SignIn::Here(session) = sign_in() else {
        bail!(linux::FolderProblem(
            "The sign-in is not in the keyring of this computer. Sign out, sign in again, and try once more.".into()
        ));
    };
    let vault = Arc::new(connect(&session)?);
    Ok((session, vault))
}

pub fn check(places: &Places, left_out: &HashSet<String>) -> sync::Check {
    let mut answer =
        sync::Check { folder: PathBuf::new(), needed: 0, free: 0, has_files: false, problem: None };
    let result = (|| -> Result<()> {
        let (session, vault) = open()?;
        answer.folder = folder_of(places, &session, &vault)?;
        let hidden = left_out.iter().filter_map(|id| Uuid::parse_str(id).ok()).collect();
        let (nodes, _) = vault.list()?;
        let there = size_of(&answer.folder);
        answer.needed = linux::needed(&nodes, &hidden).saturating_sub(there);
        answer.free = linux::free_space(&answer.folder).context("could not ask for the free space")?;
        answer.has_files = there > 0;
        Ok(())
    })();
    answer.problem = result.err().map(|err| words::problem(&err));
    answer
}

pub fn prepare(places: &Places) -> Result<PathBuf> {
    let (session, vault) = open()?;
    let folder = folder_of(places, &session, &vault)?;
    if !folder.exists() {
        // Whoever deleted the folder itself wanted it away from here, and not its files from the server.
        linux::forget(&sync::state_dir(places, &vault.fingerprint()))?;
    }
    linux::prepare(&folder, &vault.fingerprint())?;
    sync::remember_folder(places, &vault.fingerprint(), &folder)?;
    Ok(folder)
}

/// What the files in a folder take. Follows no links.
fn size_of(folder: &Path) -> u64 {
    let mut bytes = 0;
    let mut next = vec![folder.to_path_buf()];
    while let Some(dir) = next.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(about) = entry.metadata() else { continue };
            if about.is_file() {
                bytes += about.len().next_multiple_of(4096);
            } else if about.is_dir() && entry.file_name() != HIDDEN {
                next.push(entry.path());
            }
        }
    }
    bytes
}
