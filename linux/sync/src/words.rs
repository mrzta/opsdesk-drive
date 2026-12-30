//! Turns what went wrong into words for the person. The full text can quote the server, and goes to the
//! program's own log only.

use std::io::ErrorKind;

use drive_desktop::sync::State;
use drive_sync::{
    linux::{DiskProblem, FolderProblem},
    status::plain,
    vault::{ServerStatus, Unauthorized},
};

/// Why nothing at all can be synced.
pub fn problem(err: &anyhow::Error) -> String {
    for cause in err.chain() {
        if cause.is::<FolderProblem>() || cause.is::<DiskProblem>() {
            return cause.to_string();
        }
        if let Some(err) = cause.downcast_ref::<std::io::Error>()
            && matches!(err.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded)
        {
            return "There is no space left on this computer.".to_string();
        }
    }
    plain(&format!("{err:#}"))
}

pub fn state_of(err: &anyhow::Error) -> State {
    let any = |is: fn(&(dyn std::error::Error + 'static)) -> bool| err.chain().any(is);
    if any(|cause| cause.is::<Unauthorized>()) {
        State::SignedOut
    } else if any(|cause| cause.is::<FolderProblem>() || cause.is::<DiskProblem>()) {
        State::Problem
    } else if any(|cause| cause.downcast_ref::<ServerStatus>().is_some_and(|answer| answer.status >= 500))
        || format!("{err:#}").contains("error sending request")
        || format!("{err:#}").contains("error decoding response body")
        || format!("{err:#}").contains("timed out")
    {
        State::Offline
    } else {
        State::Problem
    }
}

/// One line of a report. Where the reason helps, it is kept.
pub fn line(problem: &str) -> String {
    const REASONS: [(&str, &str); 6] = [
        ("Permission denied", "You may not read or change it."),
        ("something that is not synced has this name", "Something that is not synced has this name."),
        ("the trash of this computer", "The trash of this computer does not take it, so it stays."),
        ("there is something in it that is not stored", "There is something in it that is not stored."),
        ("the contents are not what was stored", "The server has it damaged."),
        ("File name too long", "Its name, or the names of its folders, are too long."),
    ];
    let general = plain(problem);
    let Some((_, reason)) = REASONS.iter().find(|(sign, _)| problem.contains(sign)) else {
        return if problem.starts_with("There is not enough space") { problem.to_string() } else { general };
    };
    match general.split_once(". ") {
        // It is tried again all the same, but that alone helps nobody.
        Some((what, _)) => format!("{what}. {reason}"),
        None => general,
    }
}

/// What was done, as the engine says it, which speaks of folders in a list and not on a disk.
pub fn activity(line: &str) -> String {
    match line.strip_prefix("Hidden ") {
        Some(name) => format!("Left out {name}"),
        None => line.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problems_name_the_file_and_the_reason_but_not_the_server() {
        for (problem, shown) in [
            (
                "could not upload Work/plan.txt: Permission denied (os error 13)",
                "Could not upload plan.txt. You may not read or change it.",
            ),
            (
                "could not add private.txt: something that is not synced has this name",
                "Could not add private.txt. Something that is not synced has this name.",
            ),
            (
                "could not upload a.txt: the server answered 500: secret-id",
                "Could not upload a.txt. It will be tried again.",
            ),
            (
                "There is not enough space on this computer for all files.",
                "There is not enough space on this computer for all files.",
            ),
        ] {
            assert_eq!(line(problem), shown);
        }
    }

    #[test]
    fn a_missing_folder_is_not_a_missing_server() {
        let gone = anyhow::Error::from(FolderProblem("The folder /x is not there.".into())).context("run");
        assert_eq!((state_of(&gone), problem(&gone)), (State::Problem, "The folder /x is not there.".into()));
        let away = anyhow::anyhow!("error sending request for url (https://host/x)");
        assert_eq!(state_of(&away), State::Offline);
        assert_eq!(problem(&away), "Cannot reach the server. Syncing will carry on when it can.");
        assert_eq!(state_of(&Unauthorized.into()), State::SignedOut);
    }
}
