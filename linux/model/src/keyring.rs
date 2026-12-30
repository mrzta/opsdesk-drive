//! The session is in the desktop's keyring, which opens when the person logs in to the computer. Never
//! in a file: without a keyring, the app asks for the password at each start.

use crate::session::Session;

#[derive(Debug)]
pub struct NoKeyring;

#[cfg(unix)]
mod service {
    use super::{NoKeyring, Session};
    use crate::{APP_ID, APP_NAME};

    const ATTRIBUTES: [(&str, &str); 2] = [("application", APP_ID), ("kind", "session")];

    impl From<oo7::Error> for NoKeyring {
        fn from(_: oo7::Error) -> Self {
            Self
        }
    }

    async fn open() -> Result<oo7::Keyring, NoKeyring> {
        let keyring = oo7::Keyring::new().await?;
        // Asks for the keyring's password if it is locked.
        keyring.unlock().await?;
        Ok(keyring)
    }

    pub async fn load() -> Result<Option<Session>, NoKeyring> {
        find(&open().await?).await
    }

    /// Like [`load`], but asks the person nothing. `None` if the keyring is locked.
    pub async fn load_quietly() -> Result<Option<Option<Session>>, NoKeyring> {
        let keyring = oo7::Keyring::new().await?;
        if keyring.is_locked().await? {
            return Ok(None);
        }
        Ok(Some(find(&keyring).await?))
    }

    async fn find(keyring: &oo7::Keyring) -> Result<Option<Session>, NoKeyring> {
        for item in keyring.search_items(&ATTRIBUTES).await? {
            if let Some(session) = Session::from_secret(item.secret().await?.as_bytes()) {
                return Ok(Some(session));
            }
        }
        Ok(None)
    }

    pub async fn store(session: &Session) -> Result<(), NoKeyring> {
        let secret = oo7::Secret::text(session.secret());
        let label = format!("{APP_NAME}: {}", session.shown_server());
        open().await?.create_item(&label, &ATTRIBUTES, secret, true).await?;
        Ok(())
    }

    pub async fn forget() -> Result<(), NoKeyring> {
        open().await?.delete(&ATTRIBUTES).await?;
        Ok(())
    }
}

/// So that the windows can be worked on under Windows, where nothing is remembered.
#[cfg(not(unix))]
mod service {
    use super::{NoKeyring, Session};

    pub async fn load() -> Result<Option<Session>, NoKeyring> {
        Ok(None)
    }

    pub async fn load_quietly() -> Result<Option<Option<Session>>, NoKeyring> {
        Ok(None)
    }

    pub async fn store(_: &Session) -> Result<(), NoKeyring> {
        Err(NoKeyring)
    }

    pub async fn forget() -> Result<(), NoKeyring> {
        Ok(())
    }
}

pub use service::{forget, load, load_quietly, store};
