//! Signing out: the folder goes from this computer. Nothing is synced by then.
//!
//! First the app asks for a look, which also writes down what is there. Then it asks to remove that, once the
//! person has agreed to whatever could not be confirmed.

use std::{
    collections::{BTreeMap, HashMap},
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
    sync::{self, Choices, SharedPlace},
};
use drive_sync::{
    linux::{self, Desktop, Leaving},
    vault::{Node, Unauthorized, Vault},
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

    /// The shared folders that this person has had here.
    fn shared(&self, places: &Places) -> BTreeMap<String, SharedPlace> {
        sync::shared_places(places).into_iter().filter(|(_, place)| place.owner == self.fingerprint).collect()
    }
}

fn why(err: &anyhow::Error) -> Unsure {
    log::write(format_args!("could not ask the server: {err:#}"));
    if err.chain().any(|cause| cause.is::<Unauthorized>()) { Unsure::SignedOut } else { Unsure::Unreachable }
}

/// Stands for what was seen in each folder, by its vault. The app only passes it on.
#[derive(Default)]
struct Passes(BTreeMap<String, Uuid>);

impl Passes {
    fn read(text: Option<&str>) -> Self {
        let one = |part: &str| {
            let (vault, pass) = part.split_once('=')?;
            Some((vault.to_string(), pass.parse().ok()?))
        };
        Self(text.unwrap_or_default().split(',').filter_map(one).collect())
    }

    fn write(&self) -> Option<String> {
        let parts: Vec<String> = self.0.iter().map(|(vault, pass)| format!("{vault}={pass}")).collect();
        (!parts.is_empty()).then(|| parts.join(","))
    }
}

/// What the server has of a shared folder. Nothing that this computer can tell of one that the person is not in any
/// more: what came from there went when that was noticed.
fn stored_shared(vault: &Vault, place: &SharedPlace, state: &Path) -> Result<Option<HashMap<Uuid, Node>>> {
    let folders = vault.shared_folders()?.context("the server knows no shared folders")?;
    match folders.iter().find(|folder| folder.id.to_string() == place.id) {
        Some(folder) => linux::stored_now(&vault.open_shared(folder)?, state),
        None => Ok(Some(HashMap::new())),
    }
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
    let Some(mine) = Mine::find(places, session) else { return AtRisk::default() };
    // The reason counts for all of them, and is told once.
    let vault = vault.map_err(|err| why(&err));
    let mut passes = Passes::default();
    let mut risk = AtRisk::default();
    if let Some(folder) = &mine.folder {
        let stored = vault.as_ref().map_err(|why| *why).and_then(|vault| settle(linux::stored_now(vault, &mine.state)));
        risk = look_at(folder, &mine.fingerprint, &mine.state, stored, &mut passes);
    }
    for (fingerprint, place) in mine.shared(places) {
        let state = sync::state_dir(places, &fingerprint);
        let stored = vault.as_ref().map_err(|why| *why).and_then(|vault| settle(stored_shared(vault, &place, &state)));
        risk = risk.with(look_at(&place.path, &fingerprint, &state, stored, &mut passes));
    }
    AtRisk { pass: passes.write(), ..risk }
}

fn settle(stored: Result<Option<HashMap<Uuid, Node>>>) -> Result<HashMap<Uuid, Node>, Unsure> {
    stored.map_err(|err| why(&err))?.ok_or(Unsure::OlderCopy)
}

fn look_at(
    folder: &Path,
    fingerprint: &str,
    state: &Path,
    stored: Result<HashMap<Uuid, Node>, Unsure>,
    passes: &mut Passes,
) -> AtRisk {
    let looked = (|| -> Result<AtRisk> {
        // If it cannot be opened, it stays, which the person hears at the end.
        let Some(leaving) = Leaving::open(folder, fingerprint, state, PATIENCE)? else {
            return Ok(AtRisk::default());
        };
        let (found, pass) = leaving.look(stored.as_ref().ok())?;
        passes.0.insert(fingerprint.to_string(), pass);
        Ok(match stored {
            Err(why) => AtRisk { unsure: Some(why), ..AtRisk::default() },
            Ok(_) if found.only_here.is_empty() && !found.in_use.is_empty() => AtRisk::of(&found.in_use, Why::InUse),
            Ok(_) => AtRisk::of(&[found.only_here, found.in_use].concat(), Why::NotStored),
        })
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
        for fingerprint in mine.shared(places).keys() {
            linux::stays(&sync::state_dir(places, fingerprint));
        }
    }
}

/// Removes the folders with what was there at the look with this pass, and everything that is noted about them.
/// Without one, a folder stays.
pub fn remove(places: &Places, session: &Session, pass: Option<&str>) -> Removed {
    let Some(mine) = Mine::find(places, session) else {
        // Of folders that are nobody's, as far as anybody can tell now.
        let others: Vec<String> =
            sync::known_folders(places).into_values().filter(|it| it.exists()).map(|it| it.display().to_string()).collect();
        let problem = (!others.is_empty()).then(|| {
            format!("Nobody could tell whether {} has files of your drive, so it is still there.", others.join(", "))
        });
        return Removed { problem, ..Removed::default() };
    };
    let mut passes = Passes::read(pass);
    let mut all = Removed::default();
    let shared = mine.shared(places);
    let mut gone = Vec::new();
    for (fingerprint, place) in &shared {
        let state = sync::state_dir(places, fingerprint);
        let removed = remove_one(&place.path, fingerprint, &state, place.gone, &mut passes);
        if removed.ask.is_some() {
            return removed;
        }
        gone.push((&place.path, removed));
        // Only if nothing is left in it.
        let _ = place.path.parent().map(fs::remove_dir);
    }
    if let Some(folder) = &mine.folder {
        let removed = remove_one(folder, &mine.fingerprint, &mine.state, false, &mut passes);
        if removed.ask.is_some() {
            return removed;
        }
        gone.push((folder, removed));
    }
    // Only now that there is nothing left to ask, as the person may decide to stay, and this does not come back.
    for (folder, removed) in gone {
        let removed = forget_traces(places, folder, removed);
        all.problem = all.problem.or(removed.problem);
        all.was_at.extend(removed.was_at);
    }
    let forgotten = shared.keys().try_for_each(|fingerprint| {
        linux::forget(&sync::state_dir(places, fingerprint))?;
        sync::forget_shared_place(places, fingerprint)
    });
    if let Err(err) = forgotten.and_then(|()| forget(places, &mine)) {
        log::write(format_args!("could not remove the notes about the folder: {err:#}"));
        all.problem.get_or_insert_with(|| {
            format!("Notes about your files could not be removed from {}.", places.data.join("sync").display())
        });
    }
    all
}

/// One folder. If something `may_be_missing`, nobody has to hear that it is not there.
fn remove_one(
    folder: &Path,
    fingerprint: &str,
    state: &Path,
    may_be_missing: bool,
    passes: &mut Passes,
) -> Removed {
    let place = folder.display();
    let was_begun = linux::has_begun(state);
    let mut was_at = linux::names_of(folder, linux::real_place(state));
    let pass = passes.0.get(fingerprint).copied().unwrap_or_default();
    let left = Leaving::open(folder, fingerprint, state, PATIENCE)
        .and_then(|leaving| leaving.map(|leaving| leaving.remove(pass)).transpose());
    let problem = match left {
        Ok(Some(left)) if !left.changed.is_empty() => {
            passes.0.remove(fingerprint);
            passes.0.extend(left.pass.map(|pass| (fingerprint.to_string(), pass)));
            let ask = Some(AtRisk { pass: passes.write(), ..AtRisk::of(&left.changed, Why::JustNow) });
            return Removed { ask, ..Removed::default() };
        }
        Ok(Some(left)) if !left.stuck.is_empty() => {
            let more = if left.stuck.len() > 1 { format!(" and {} more", left.stuck.len() - 1) } else { String::new() };
            let first = folder.join(&left.stuck[0]);
            Some(format!("This computer did not let go of {}{more}. Look into the folder.", first.display()))
        }
        Ok(None) if !was_begun && !may_be_missing => Some(format!(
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
    Removed { ask: None, problem, was_at }
}

/// What of a folder is in the trash, and what else the desktop remembers of it.
fn forget_traces(places: &Places, folder: &Path, removed: Removed) -> Removed {
    let Removed { mut problem, was_at, .. } = removed;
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
