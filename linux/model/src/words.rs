//! Errors in words that the person at the computer can act on. The same as in the Android app.

use drive_ffi::DriveError;

pub fn plain(error: &DriveError) -> String {
    let fixed = match error {
        DriveError::InvalidArgument { message } => return sentence(message),
        DriveError::Server { status, message } => return server(*status, message),
        DriveError::Network { .. } => {
            "Can't reach the server. Check your connection and the server address."
        }
        DriveError::Cancelled => "Cancelled.",
        DriveError::Unauthorized { .. } => "The username, password or key is not right.",
        DriveError::NotFound { .. } => "That is no longer there. Refresh to see what changed.",
        DriveError::Integrity { .. } => "This failed a security check, so it was not used.",
        DriveError::Crypto { .. } => {
            "Couldn't decrypt this. The password may be wrong or the data damaged."
        }
        DriveError::OlderCopy => {
            "The server is showing an older copy of your drive than this computer has seen."
        }
        DriveError::KeystoreAlreadyExists => "This account is already set up.",
        DriveError::Io { .. } => {
            "Couldn't read or save a file on this computer. Check the free space and whether you may write there."
        }
    };
    fixed.to_string()
}

/// A long key in lines of four groups, which are easier to write down. Without the breaks it is the same.
pub fn in_lines(key: &str) -> String {
    let groups: Vec<&str> = key.split('-').collect();
    groups.chunks(4).map(|line| line.join("-")).collect::<Vec<_>>().join("-\n")
}

/// The same for signing in.
pub fn plain_sign_in(error: &DriveError) -> String {
    match error {
        // The server does not say which of the two, so that strangers cannot find out who has an account.
        DriveError::Unauthorized { .. } => "The username or password is not right.".to_string(),
        _ => plain(error),
    }
}

fn server(status: u16, message: &str) -> String {
    let explained = message.trim().contains(' ');
    match status {
        409 if !explained => {
            "That clashes with something already there. Refresh and try again.".to_string()
        }
        413 => "The server refused it because it is too large.".to_string(),
        429 => "Too many attempts. Wait a little and try again.".to_string(),
        507 if !explained => "The server is out of space.".to_string(),
        _ => sentence(message),
    }
}

fn sentence(message: &str) -> String {
    let mut letters = message.trim().chars();
    let Some(first) = letters.next() else { return "Something went wrong.".to_string() };
    let mut text: String = first.to_uppercase().chain(letters).collect();
    if !text.ends_with('.') {
        text.push('.');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_whole_sentences_without_technical_words() {
        let server = |status, message: &str| {
            plain(&DriveError::Server { status, message: message.to_string() })
        };
        assert_eq!(server(409, "conflict"), "That clashes with something already there. Refresh and try again.");
        assert_eq!(server(409, "this item was just changed elsewhere; try again"), "This item was just changed elsewhere; try again.");
        assert_eq!(server(507, "full"), "The server is out of space.");
        assert_eq!(server(500, "  "), "Something went wrong.");
        assert_eq!(plain(&DriveError::InvalidArgument { message: "élan.".into() }), "Élan.");
        assert!(!plain(&DriveError::Io { message: "os error 28".into() }).contains("os error"));
    }

    #[test]
    fn a_key_is_shown_in_even_lines() {
        assert_eq!(in_lines("A-B-C-D-E-F"), "A-B-C-D-\nE-F");
        assert_eq!(in_lines("A-B-C-D").replace('\n', ""), "A-B-C-D");
    }

    #[test]
    fn a_failed_sign_in_does_not_say_which_part_was_wrong() {
        let refused = DriveError::Unauthorized { message: "no such account".into() };
        assert_eq!(plain_sign_in(&refused), "The username or password is not right.");
    }
}
