//! Offline backup of the vault's encrypted key bundle.
//!
//! The backup holds exactly what the server stores: keys wrapped by the vault password. It is
//! useless without that password, and the password is useless without the keys.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    client::{DriveApiClient, KeyStoreDto},
    unlock_keystore, DEFAULT_KEYSTORE_ID,
};

const BACKUP_FORMAT: &str = "opsdesk-drive-keystore-v1";

#[derive(Debug, Serialize, Deserialize)]
struct KeystoreBackup {
    format: String,
    keystore: KeyStoreDto,
}

/// Save the server's key bundle to `out`, after proving that `password` opens it.
pub fn cmd_backup_key(api: &DriveApiClient, password: &str, out: &Path) -> Result<()> {
    let keystore = api
        .get_keystore(DEFAULT_KEYSTORE_ID)?
        .context("there is no keystore on the server to back up")?;
    unlock_keystore(&keystore, password)
        .context("not backed up: this password does not open the keystore")?;
    write_backup(out, keystore)?;
    println!("Backed up keystore to {}", out.display());
    println!("Restoring needs this file AND the current vault password. Keep both off the server.");
    Ok(())
}

/// Put the key bundle in `input` back on the server, after proving that `password` opens it.
pub fn cmd_restore_key(
    api: &DriveApiClient,
    password: &str,
    input: &Path,
    force: bool,
) -> Result<()> {
    let backup = read_backup(input)?;
    unlock_keystore(&backup, password)
        .context("not restored: this password does not open the backup")?;

    if let Some(current) = api.get_keystore(DEFAULT_KEYSTORE_ID)? {
        if same_keys(&current, &backup) {
            println!("The server already has this keystore; nothing to do.");
            return Ok(());
        }
        if !force {
            bail!(
                "the server has a different keystore; files uploaded with it will be unreadable \
                 after restoring this one (re-run with --force to replace it)"
            );
        }
    }

    api.put_keystore(DEFAULT_KEYSTORE_ID, &backup)?;
    println!("Restored keystore '{DEFAULT_KEYSTORE_ID}' from {}", input.display());
    Ok(())
}

fn same_keys(a: &KeyStoreDto, b: &KeyStoreDto) -> bool {
    let without_time = |k: &KeyStoreDto| KeyStoreDto {
        updated_at: None,
        ..k.clone()
    };
    without_time(a) == without_time(b)
}

/// Write a new owner-only file; never overwrites, so an older backup cannot be lost.
fn write_backup(out: &Path, keystore: KeyStoreDto) -> Result<()> {
    let backup = KeystoreBackup {
        format: BACKUP_FORMAT.to_string(),
        keystore,
    };
    let json = serde_json::to_vec_pretty(&backup)?;

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(out)
        .with_context(|| format!("cannot create backup file {}", out.display()))?;
    file.write_all(&json)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("failed to write backup file {}", out.display()))
}

fn read_backup(input: &Path) -> Result<KeyStoreDto> {
    let raw = fs::read(input).with_context(|| format!("cannot read {}", input.display()))?;
    let backup: KeystoreBackup = serde_json::from_slice(&raw)
        .with_context(|| format!("{} is not a keystore backup", input.display()))?;
    if backup.format != BACKUP_FORMAT {
        bail!("unsupported keystore backup format '{}'", backup.format);
    }
    Ok(backup.keystore)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::new_keystore;

    #[test]
    fn backup_reopens_with_the_same_keys_and_is_never_overwritten() {
        let path = std::env::temp_dir().join(format!("opsdesk-backup-{}", uuid::Uuid::new_v4()));
        let keystore = new_keystore("correct").unwrap();
        write_backup(&path, keystore.clone()).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let restored = read_backup(&path).unwrap();
        assert!(same_keys(&restored, &keystore));
        let original = unlock_keystore(&keystore, "correct").unwrap();
        let reopened = unlock_keystore(&restored, "correct").unwrap();
        assert!(original.master_key == reopened.master_key);
        assert!(reopened.pq_keypair.is_some());
        assert!(unlock_keystore(&restored, "wrong").is_err());

        let other = new_keystore("correct").unwrap();
        assert!(!same_keys(&other, &keystore));
        assert!(write_backup(&path, other).is_err());
        assert!(same_keys(&read_backup(&path).unwrap(), &keystore));

        fs::write(&path, b"{}").unwrap();
        assert!(read_backup(&path).is_err());
        fs::remove_file(&path).unwrap();
    }
}
