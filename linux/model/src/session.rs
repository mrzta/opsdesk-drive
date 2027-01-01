//! What reaches the vault without the password. It belongs in the keyring and nowhere else.

use std::{fmt, sync::Arc};

use drive_ffi::{account, AuthSessionInfo, DriveClient, DriveError};
use serde::{Deserialize, Serialize};

use crate::places::Places;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub server: String,
    pub username: String,
    pub(crate) token: String,
    kek: String,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Session")
    }
}

impl Session {
    pub fn new(server: &str, username: &str, made: AuthSessionInfo) -> Self {
        Self {
            server: server.to_string(),
            // As the account's id is made from it.
            username: username.trim().to_ascii_lowercase(),
            token: made.session_token,
            kek: made.kek_b64,
        }
    }

    /// What the sync engine opens the vault with: the token, and the key that never leaves this computer.
    pub fn keys(&self) -> (&str, &str) {
        (&self.token, &self.kek)
    }

    pub fn connect(&self, places: &Places) -> Result<Arc<DriveClient>, DriveError> {
        let drive =
            DriveClient::from_session(self.server.clone(), self.token.clone(), self.kek.clone())?;
        drive.remember_history_in(places.history().to_string_lossy().into_owned())?;
        Ok(drive)
    }

    /// In the clear, so only for the keyring.
    pub fn secret(&self) -> String {
        serde_json::to_string(self).expect("a session is only text")
    }

    pub fn from_secret(secret: &[u8]) -> Option<Self> {
        serde_json::from_slice(secret).ok()
    }

    /// The address without the certificate that it may hold.
    pub fn shown_server(&self) -> String {
        shown(&self.server)
    }

    /// Whether this is the place, such as `drive.example.com:8443`, that the session is for.
    pub fn is_at(&self, place: &str) -> bool {
        let plain = |place: &str| {
            let place = place.strip_prefix("http://").unwrap_or(place).trim_end_matches('/').to_lowercase();
            place.strip_suffix(":443").unwrap_or(&place).to_string()
        };
        plain(&self.shown_server()) == plain(place)
    }

    pub(crate) fn recovery_key(&self, password: &str) -> Result<String, DriveError> {
        account::create_recovery_key(
            self.server.clone(),
            self.token.clone(),
            self.username.clone(),
            password.to_string(),
        )
    }
}

/// An address as people write it, for a window.
pub fn shown(server: &str) -> String {
    let address = drive_ffi::trust::shown_address(server.to_string());
    address.strip_prefix("https://").unwrap_or(&address).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        let made = AuthSessionInfo {
            session_token: "secret-token".into(),
            kek_b64: "secret-kek".into(),
            expires_at: 0,
        };
        Session::new("https://drive.example.com#cert=abc", " Anna ", made)
    }

    #[test]
    fn the_keyring_gives_back_what_it_got() {
        let session = session();
        assert_eq!(Session::from_secret(session.secret().as_bytes()), Some(session));
        assert_eq!(Session::from_secret(b"something else"), None);
    }

    #[test]
    fn secrets_stay_out_of_logs() {
        assert_eq!(format!("{:?}", session()), "Session");
    }

    #[test]
    fn the_address_is_shown_as_people_write_it() {
        assert_eq!(session().shown_server(), "drive.example.com");
        assert_eq!(shown("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
    }
}
