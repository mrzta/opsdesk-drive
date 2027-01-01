//! Signing out: nothing of the drive stays on this computer but the server's address, the look of the app, and
//! the sealed notes about how new the server was, which protect the next sign-in.
//!
//! The program that syncs the folder also removes it. Here is what the two tell each other, what the person
//! is asked, and what the app removes itself.

use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};

use crate::{
    copies,
    places::Places,
    sync::{Choices, HIDDEN},
};

/// So many names fit into a question.
pub const NAMES: usize = 5;

/// Why nobody can tell whether everything in the folder is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Unsure {
    Unreachable,
    /// The server does not accept the sign-in any more.
    SignedOut,
    /// The server shows an older copy than this computer has seen.
    OlderCopy,
}

/// What is special about the files that the person is asked about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Why {
    /// Nobody could confirm that these are in the drive as they are here.
    #[default]
    NotStored,
    /// They are stored, but open in another program.
    InUse,
    /// They came or changed since the person was asked, or since somebody looked.
    JustNow,
}

/// What signing out would delete for good.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtRisk {
    pub unsure: Option<Unsure>,
    pub why: Why,
    /// How many files, and some of their names.
    pub files: usize,
    pub names: Vec<String>,
    /// Stands for all that was seen, which may go once the person agrees. `None` if there is nothing to remove, or
    /// if nobody could look: then nothing is removed.
    pub pass: Option<String>,
}

/// What came of removing the folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removed {
    /// Not everything could go without asking, so not everything is gone.
    pub ask: Option<AtRisk>,
    /// Why something of the drive is still on this computer, in words for the person.
    pub problem: Option<String>,
    /// Where the folder was, by every name that it can have in the desktop's list of recent files.
    pub was_at: Vec<PathBuf>,
}

/// What signing out means, before anybody has looked. `folder` says whether one was ever synced here, and `trash`
/// whether the app may go to the trash of this computer.
pub fn first_question(folder: bool, trash: bool) -> String {
    let more = match (folder, trash) {
        (false, _) => "",
        (true, true) => "What you deleted from your folder leaves the trash of this computer, too. ",
        (true, false) => "If you deleted something from your folder, empty the trash of this computer yourself: the app \
                          can't reach it. ",
    };
    format!(
        "Everything from your drive is removed from this computer. It stays in your drive and on your other devices. \
         {more}You need your password to sign in again."
    )
}

impl AtRisk {
    /// `paths` are those in the folder.
    pub fn of(paths: &[PathBuf], why: Why) -> Self {
        let name = |path: &PathBuf| {
            if path.starts_with(HIDDEN) {
                return "a file that was being saved when this computer stopped".to_string();
            }
            path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
        };
        Self { why, files: paths.len(), names: paths.iter().take(NAMES).map(name).collect(), ..Self::default() }
    }

    /// Both in one question. What is only here counts more than what is open.
    pub fn with(mut self, other: Self) -> Self {
        self.unsure = self.unsure.or(other.unsure);
        if self.files == 0 || other.files > 0 && other.why == Why::NotStored {
            self.why = other.why;
        }
        self.files += other.files;
        self.names.extend(other.names);
        self.names.truncate(NAMES);
        self
    }

    /// What the person has to know before anything is deleted, if there is something.
    pub fn question(&self) -> Option<(String, String)> {
        let last = "If the server is broken, this computer may have the last copies.\n\nSigning out deletes \
                    them from this computer.";
        let unsure = |why: &str| Some(("Your Files Can't Be Checked".to_string(), format!("{why} {last}")));
        match self.unsure {
            Some(Unsure::Unreachable) => {
                return unsure("Your server can't be reached, so nobody can check that your files are safe there.");
            }
            Some(Unsure::SignedOut) => {
                return unsure("Your server has ended this sign-in, so nobody can check that your files are safe there.");
            }
            Some(Unsure::OlderCopy) => {
                return unsure("Your server shows an older copy of your drive, which may lack your newest files.");
            }
            None if self.files == 0 => return None,
            None => {}
        }
        // What to say about one, and about more.
        let say = |one: &str, more: &str| if self.files == 1 { one.to_string() } else { more.to_string() };
        let count = self.files;
        let title = match self.why {
            Why::NotStored => say("1 File Is Not in Your Drive Yet", &format!("{count} Files Are Not in Your Drive Yet")),
            Why::InUse => say("1 File Is Open", &format!("{count} Files Are Open")),
            Why::JustNow => say("1 File Has Just Changed", &format!("{count} Files Have Just Changed")),
        };
        let mut names = self.names.join("\n");
        if count > self.names.len() {
            names += &format!("\nand {} more", count - self.names.len());
        }
        let text = match self.why {
            Why::NotStored => say("", ""),
            Why::InUse => say("Another program has it open. ", "Other programs have them open. "),
            Why::JustNow => say("It may not be in your drive yet. ", "They may not be in your drive yet. "),
        } + &say(
            "Signing out deletes it for good. To keep it, cancel, and wait until your folder is in sync or move it \
             elsewhere.",
            "Signing out deletes them for good. To keep them, cancel, and wait until your folder is in sync or move \
             them elsewhere.",
        );
        Some((title, format!("{names}\n\n{text}")))
    }
}

fn note(places: &Places) -> PathBuf {
    places.data.join("signing-out")
}

/// Written down before the first file is removed, so that signing out goes on after a power cut. As long as it is
/// there, nothing is synced. `account` is by [`crate::sync::account_of`].
pub fn begin(places: &Places, account: &str) -> io::Result<()> {
    fs::create_dir_all(&places.data)?;
    let next = note(places).with_extension("tmp");
    let mut file = fs::File::create(&next)?;
    file.write_all(account.as_bytes())?;
    file.sync_all()?;
    fs::rename(next, note(places))
}

/// Whose signing out was begun and is not done.
pub fn begun(places: &Places) -> Option<String> {
    let read = fs::read(note(places)).ok()?;
    Some(String::from_utf8_lossy(&read).into_owned())
}

/// It is done, or the person decided to stay.
pub fn end(places: &Places) -> io::Result<()> {
    match fs::remove_file(note(places)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Removes what the app itself keeps about the drive, and the choices of this account.
pub fn forget(places: &Places, account: &str) -> io::Result<()> {
    let mut choices = Choices::load(places);
    choices.forget_if(|one| one == account);
    let stored = if choices == Choices::default() {
        match fs::remove_file(places.sync_choices()) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    } else {
        choices.store(places)
    };
    // One that fails is no reason to keep the others.
    stored.and(copies::clear(places)).and(copies::clear_previews(places))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::sync::Account;

    fn places(dir: &Path) -> Places {
        let of = |name: &str| dir.join(name);
        Places { config: of("config"), data: of("data"), cache: of("cache"), runtime: of("run"), home: of("home") }
    }

    #[test]
    fn the_person_hears_what_would_be_lost() {
        assert_eq!(AtRisk::default().question(), None);
        let ask = |paths: &[PathBuf], why: Why| AtRisk::of(paths, why).question().unwrap();
        let one = ["Work/plan.odt".into()];
        let (title, text) = ask(&one, Why::NotStored);
        assert_eq!(title, "1 File Is Not in Your Drive Yet");
        assert!(text.starts_with("plan.odt\n\nSigning out deletes it for good."), "{text}");
        let (title, text) = ask(&one, Why::InUse);
        assert_eq!(title, "1 File Is Open");
        assert!(text.starts_with("plan.odt\n\nAnother program has it open. Signing out deletes it for good."), "{text}");
        assert_eq!(ask(&one, Why::JustNow).0, "1 File Has Just Changed");

        let mut paths: Vec<PathBuf> = (1..=1234).map(|number| format!("{number}.txt").into()).collect();
        paths[0] = Path::new(HIDDEN).join("outgoing/b1946ac9");
        let (title, text) = ask(&paths, Why::NotStored);
        assert_eq!(title, "1234 Files Are Not in Your Drive Yet");
        assert!(text.contains("being saved") && !text.contains("b1946"), "{text}");
        assert!(text.contains("5.txt\nand 1229 more\n\nSigning out deletes them for good."), "{text}");

        for unsure in [Unsure::Unreachable, Unsure::SignedOut, Unsure::OlderCopy] {
            let (_, text) = AtRisk { unsure: Some(unsure), ..AtRisk::default() }.question().unwrap();
            assert!(text.contains("last copies") && text.contains("deletes them"), "{text}");
        }
    }

    #[test]
    fn the_trash_is_only_spoken_of_if_there_was_a_folder() {
        assert!(!first_question(false, true).contains("trash") && !first_question(false, false).contains("trash"));
        assert!(first_question(true, true).contains("leaves the trash"));
        assert!(first_question(true, false).contains("empty the trash"));
    }

    #[test]
    fn signing_out_goes_on_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        assert_eq!(begun(&places), None);
        end(&places).unwrap();
        begin(&places, "anna@drive.example.com").unwrap();
        assert_eq!(begun(&places).as_deref(), Some("anna@drive.example.com"));
        end(&places).unwrap();
        assert_eq!(begun(&places), None);
    }

    #[test]
    fn nothing_of_the_drive_stays_and_other_accounts_keep_theirs() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        // With nothing there yet, too.
        forget(&places, "anna@here").unwrap();

        for file in [places.previews().join("ab/cd"), places.opened().join("id-1/letter.pdf"), places.history().join("x")] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
        }
        let of = |ids: &[&str]| Account { left_out: ids.iter().map(ToString::to_string).collect() };
        let mut choices = Choices { on_for: Some("anna@here".into()), paused: true, ..Choices::default() };
        choices.accounts.insert("anna@here".into(), of(&["1"]));
        choices.accounts.insert("ben@here".into(), of(&["2"]));
        choices.store(&places).unwrap();

        forget(&places, "anna@here").unwrap();
        assert!(!places.previews().exists() && !places.opened().exists() && places.history().exists());
        let left = Choices::load(&places);
        assert_eq!((left.on_for, left.paused), (None, false));
        assert_eq!(left.accounts.into_keys().collect::<Vec<_>>(), ["ben@here"]);
        // Somebody else's folder goes on.
        let on = Choices { on_for: Some("ben@here".into()), ..Choices::default() };
        on.store(&places).unwrap();
        forget(&places, "anna@here").unwrap();
        assert_eq!(Choices::load(&places), on);
        forget(&places, "ben@here").unwrap();
        assert!(!places.sync_choices().exists());
    }
}
