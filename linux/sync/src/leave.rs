//! Signing out: the folder goes from this computer. Nothing is synced by then.
//!
//! First the app asks for a look, which also writes down what is there. Then it asks to remove that, once the
//! person has agreed to whatever could not be confirmed.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use drive_desktop::{
    leave::{AtRisk, Removed, Unsure, Why},
    places::Places,
    session::Session,
    snap::Snap,
    sync::{self, Choices},
};
use drive_sync::{
    linux::{self, Desktop, Leaving},
    vault::{Node, Unauthorized},
};
use uuid::Uuid;

use crate::{log, runner, setup, words};

/// The app may have been closed in the middle of this and opened again.
const PATIENCE: Duration = Duration::from_secs(20);

/// Reads the sign-in from the app.
pub fn session() -> Result<Session> {
    Session::from_secret(io::read_to_string(io::stdin())?.as_bytes()).context("the app told no sign-in")
}

/// The folder of the account that is signed in, by the note about whose folder it is. Nothing is guessed: another
/// account may have left a folder here too, about which nobody was asked.
struct Mine {
    fingerprint: String,
    folder: Option<PathBuf>,
    state: PathBuf,
}

impl Mine {
    fn find(places: &Places, session: &Session) -> Option<Self> {
        let fingerprint = runner::vault_of_account(places, &sync::account_of(session))?;
        let folder = sync::known_folders(places).remove(&fingerprint);
        Some(Self { folder, state: sync::state_dir(places, &fingerprint), fingerprint })
    }
}

fn why(err: &anyhow::Error) -> Unsure {
    log::write(format_args!("could not ask the server: {err:#}"));
    if err.chain().any(|cause| cause.is::<Unauthorized>()) { Unsure::SignedOut } else { Unsure::Unreachable }
}

/// Finds out what would be lost. Removes nothing.
pub fn look(places: &Places, session: &Session) -> AtRisk {
    if sync::known_folders(places).is_empty() {
        return AtRisk::default();
    }
    let vault = setup::connect(session);
    if let Ok(vault) = &vault {
        // The server may have another address since that was noted.
        runner::remember_account(places, &sync::account_of(session), &vault.fingerprint());
    }
    let Some(Mine { fingerprint, folder: Some(folder), state }) = Mine::find(places, session) else {
        return AtRisk::default();
    };
    let looked = (|| -> Result<AtRisk> {
        // If it cannot be opened, it stays, which the person hears at the end.
        let Some(leaving) = Leaving::open(&folder, &fingerprint, &state, PATIENCE)? else {
            return Ok(AtRisk::default());
        };
        let stored: Result<HashMap<Uuid, Node>, Unsure> =
            match vault.and_then(|vault| linux::stored_now(&vault, &state)) {
                Ok(Some(stored)) => Ok(stored),
                Ok(None) => Err(Unsure::OlderCopy),
                Err(err) => Err(why(&err)),
            };
        let (found, pass) = leaving.look(stored.as_ref().ok())?;
        let risk = match stored {
            Err(why) => AtRisk { unsure: Some(why), ..AtRisk::default() },
            Ok(_) if found.only_here.is_empty() && !found.in_use.is_empty() => AtRisk::of(&found.in_use, Why::InUse),
            Ok(_) => AtRisk::of(&[found.only_here, found.in_use].concat(), Why::NotStored),
        };
        Ok(AtRisk { pass: Some(pass.to_string()), ..risk })
    })();
    looked.unwrap_or_else(|err| {
        log::write(format_args!("could not look at the folder: {err:#}"));
        AtRisk::default()
    })
}

/// The person has decided not to sign out.
pub fn stay(places: &Places, session: &Session) {
    if let Some(mine) = Mine::find(places, session) {
        linux::stays(&mine.state);
    }
}

/// Removes the folder with what was there at the look with this pass, and everything that is noted about it.
/// Without one, the folder stays.
pub fn remove(places: &Places, session: &Session, pass: Option<Uuid>) -> Removed {
    let Some(mine) = Mine::find(places, session) else {
        // Of folders that are nobody's, as far as anybody can tell now.
        let others: Vec<String> =
            sync::known_folders(places).into_values().filter(|it| it.exists()).map(|it| it.display().to_string()).collect();
        let problem = (!others.is_empty()).then(|| {
            format!("Nobody could tell whether {} has files of your drive, so it is still there.", others.join(", "))
        });
        return Removed { problem, ..Removed::default() };
    };
    let mut problem = None;
    let mut was_at = Vec::new();
    if let Some(folder) = &mine.folder {
        let place = folder.display();
        let was_begun = linux::has_begun(&mine.state);
        was_at = linux::names_of(folder, linux::real_place(&mine.state));
        let left = Leaving::open(folder, &mine.fingerprint, &mine.state, PATIENCE)
            .and_then(|leaving| leaving.map(|leaving| leaving.remove(pass.unwrap_or_default())).transpose());
        problem = match left {
            Ok(Some(left)) if !left.changed.is_empty() => {
                let pass = left.pass.map(|pass| pass.to_string());
                let ask = Some(AtRisk { pass, ..AtRisk::of(&left.changed, Why::JustNow) });
                return Removed { ask, ..Removed::default() };
            }
            Ok(Some(left)) if !left.stuck.is_empty() => {
                let more = if left.stuck.len() > 1 { format!(" and {} more", left.stuck.len() - 1) } else { String::new() };
                let first = folder.join(&left.stuck[0]);
                Some(format!("This computer did not let go of {}{more}. Look into the folder.", first.display()))
            }
            Ok(None) if !was_begun => Some(format!(
                "The folder {place} is not there. If you moved it, or its disk is not connected, your files are still \
                 in it."
            )),
            Ok(_) => None,
            // Not a word about deleting it by hand: if another program still syncs it, that would delete the files
            // everywhere.
            Err(err) => {
                // Nobody knows whose files the desktop has traces of, then.
                was_at.clear();
                Some(format!("The folder {place} is still there. {}", words::problem(&err)))
            }
        };
        // A snap may not go where the desktop keeps these.
        if let (None, Some(data), Some(cache)) = (Snap::here(), places.data.parent(), places.cache.parent()) {
            let desktop = Desktop { data: data.to_path_buf(), cache: cache.to_path_buf() };
            let traces = desktop.forget(&was_at);
            if traces.was_thrown_away && !folder.exists() {
                // That is why it was not there.
                problem = None;
            }
            if let Some(first) = traces.stuck.first() {
                problem.get_or_insert_with(|| {
                    format!("{} could not be removed from the trash of this computer. Empty it yourself.", first.display())
                });
            }
        }
    }
    if let Err(err) = forget(places, &mine) {
        log::write(format_args!("could not remove the notes about the folder: {err:#}"));
        problem.get_or_insert_with(|| {
            format!("Notes about your files could not be removed from {}.", places.data.join("sync").display())
        });
    }
    Removed { ask: None, problem, was_at }
}

/// The notes about whose folder it is go last, as a next try needs them. There can be more than one, if the
/// server has had more than one address.
fn forget(places: &Places, mine: &Mine) -> io::Result<()> {
    linux::forget(&mine.state)?;
    sync::forget_folder(places, &mine.fingerprint)?;
    let is_mine = |file: &Path| fs::read_to_string(file).is_ok_and(|vault| vault == mine.fingerprint);
    let mut choices = Choices::load(places);
    let before = choices.clone();
    choices.forget_if(|account| is_mine(&runner::account_file(places, account)));
    if choices != before {
        choices.store(places)?;
    }
    for entry in fs::read_dir(places.data.join("sync"))? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("account-") && is_mine(&entry.path()) {
            fs::remove_file(entry.path())?;
        }
    }
    log::forget();
    Ok(())
}
