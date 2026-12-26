//! Errors in words the person holding the phone can act on.

use drive_ffi::DriveError;

pub fn plain(error: &DriveError) -> String {
    match error {
        DriveError::Network { .. } => {
            "Can't reach the server. Check your connection and the server address.".into()
        }
        DriveError::Cancelled => "Cancelled.".into(),
        DriveError::Unauthorized { .. } => "The email, password or key is not right.".into(),
        DriveError::NotFound { .. } => {
            "That is no longer there. Refresh to see what changed.".into()
        }
        DriveError::InvalidArgument { message } => sentence(message),
        DriveError::Server { status: 409, .. } => {
            "That clashes with something already there. Refresh and try again.".into()
        }
        DriveError::Server { status: 413, .. } => {
            "The server refused it because it is too large.".into()
        }
        DriveError::Server { status: 429, .. } => {
            "Too many attempts. Wait a little and try again.".into()
        }
        DriveError::Server { status: 507, .. } => "The server is out of space.".into(),
        DriveError::Server { message, .. } => sentence(message),
        DriveError::Integrity { .. } => "This failed a security check, so it was not used.".into(),
        DriveError::KeyChanged { message } => sentence(message),
        DriveError::Crypto { .. } => {
            "Couldn't decrypt this. The password may be wrong or the data damaged.".into()
        }
        DriveError::Io { .. } => {
            "Couldn't read or save a file on this device. Check the free space.".into()
        }
        DriveError::KeystoreAlreadyExists => "This account is already set up.".into(),
    }
}

fn sentence(message: &str) -> String {
    let mut chars = message.chars();
    match chars.next() {
        Some(first) => {
            let end = if message.ends_with('.') { "" } else { "." };
            format!("{}{}{end}", first.to_uppercase(), chars.as_str())
        }
        None => "Something went wrong.".into(),
    }
}
