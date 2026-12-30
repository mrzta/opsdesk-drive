//! The session is in the desktop's keyring, which opens when the person logs in to the computer. Never
//! in a file: without a keyring, the app asks for the password at each start.
//!
//! A snap may not use the keyring of all apps. The desktop gives it a key, which it keeps in that keyring,
//! and the session is in a file that opens with nothing else.

use crate::session::Session;

#[derive(Debug)]
pub struct NoKeyring;

#[cfg(unix)]
mod service {
    use std::path::PathBuf;

    use super::{NoKeyring, Session};
    use crate::{places::Places, snap::Snap, APP_ID, APP_NAME};

    const ATTRIBUTES: [(&str, &str); 2] = [("application", APP_ID), ("kind", "session")];

    impl From<oo7::Error> for NoKeyring {
        fn from(_: oo7::Error) -> Self {
            Self
        }
    }

    fn own_file() -> Option<PathBuf> {
        Some(Places::of_this_person()?.data.join("sign-in.keyring"))
    }

    /// `replace` says that an earlier sign-in is not needed any more.
    async fn find_keyring(replace: bool) -> Result<oo7::Keyring, NoKeyring> {
        if Snap::here().is_none() {
            return Ok(oo7::Keyring::new().await?);
        }
        let file = own_file().ok_or(NoKeyring)?;
        let key = oo7::Secret::sandboxed().await.map_err(|_| NoKeyring)?;
        match oo7::Keyring::sandboxed_with_path(&file, key.clone()).await {
            // The key is another one, such as after the person has made a new keyring.
            Err(_) if replace => {
                std::fs::remove_file(&file).map_err(|_| NoKeyring)?;
                Ok(oo7::Keyring::sandboxed_with_path(&file, key).await?)
            }
            opened => Ok(opened?),
        }
    }

    async fn open(replace: bool) -> Result<oo7::Keyring, NoKeyring> {
        let keyring = find_keyring(replace).await?;
        // Asks for the keyring's password if it is locked.
        keyring.unlock().await?;
        Ok(keyring)
    }

    pub async fn load() -> Result<Option<Session>, NoKeyring> {
        find(&open(false).await?).await
    }

    /// Like [`load`], but asks the person nothing, except in a snap, where the desktop decides about that.
    /// `None` if the keyring is locked.
    pub async fn load_quietly() -> Result<Option<Option<Session>>, NoKeyring> {
        let keyring = find_keyring(false).await?;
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
        open(true).await?.create_item(&label, &ATTRIBUTES, secret, true).await?;
        Ok(())
    }

    pub async fn forget() -> Result<(), NoKeyring> {
        if Snap::here().is_none() {
            open(false).await?.delete(&ATTRIBUTES).await?;
            return Ok(());
        }
        // Nothing else is in it, and this works without the key.
        match std::fs::remove_file(own_file().ok_or(NoKeyring)?) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(NoKeyring),
            _ => Ok(()),
        }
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
