//! Sharing a file, view only, with another account on the same server.
//!
//! The first public key seen for an account is pinned; a different key is refused with a warning
//! and the safety number both sides can compare. The file key travels only inside a `PQ01`
//! envelope sealed to the recipient's hybrid post-quantum public key.

use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use drive_core::{
    decode_b64, decrypt_chunk, derive_account_id, encode_b64, open_person_share,
    safety_number, seal_person_share, PeopleError, PeopleTrust, PqPublicKey,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{check_response, parse_uuid, validate_email, DriveClient, DriveError};

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PersonKey {
    pub account_id: String,
    pub public_key_b64: String,
    pub safety_number: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PersonShare {
    pub share_id: String,
    pub node_id: String,
    pub recipient_account_id: String,
    pub safety_number: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OutgoingPersonShare {
    pub share_id: String,
    pub node_id: String,
    pub recipient_account_id: String,
    pub sender_public_key_b64: String,
    pub recipient_public_key_b64: String,
    pub safety_number: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SharedWithMe {
    pub share_id: String,
    pub node_id: String,
    pub node_version: u64,
    pub sender_account_id: String,
    pub sender_public_key_b64: String,
    pub recipient_public_key_b64: String,
    pub safety_number: String,
    pub name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub created_at: i64,
}

#[derive(Debug, Deserialize)]
struct PersonKeyDto {
    account_id: String,
    public_key_b64: String,
}

#[derive(Debug, Serialize)]
struct CreatePersonShareDto {
    node_id: Uuid,
    node_version: i64,
    recipient_account_id: String,
    recipient_public_key_b64: String,
    encrypted_payload_b64: String,
}

#[derive(Debug, Deserialize)]
struct PersonShareCreatedDto {
    id: Uuid,
    created_at: i64,
}

#[derive(Debug, Deserialize)]
struct PersonShareDto {
    id: Uuid,
    node_id: Uuid,
    node_version: i64,
    sender_account_id: String,
    recipient_account_id: String,
    sender_public_key_b64: String,
    recipient_public_key_b64: String,
    encrypted_payload_b64: String,
    created_at: i64,
}

#[derive(Debug, Deserialize)]
struct PersonChunkDto {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

#[derive(Debug, Deserialize)]
struct PersonShareManifestDto {
    #[serde(flatten)]
    share: PersonShareDto,
    chunks: Vec<PersonChunkDto>,
}

fn people_error(err: PeopleError) -> DriveError {
    let text = err.to_string();
    match err {
        PeopleError::KeyChanged { .. } => DriveError::KeyChanged {
            message: text.clone(),
        },
        PeopleError::Crypto(core) => DriveError::from(core),
        PeopleError::Io(io) => DriveError::Io {
            message: io.to_string(),
        },
        _ => DriveError::Integrity { message: text },
    }
}

fn trust_unavailable() -> DriveError {
    DriveError::Integrity {
        message: "the remembered public keys are unavailable".to_string(),
    }
}

fn parse_public_key(encoded: &str) -> Result<PqPublicKey, DriveError> {
    let bytes = decode_b64(encoded)?;
    PqPublicKey::from_bytes(&bytes).map_err(|err| DriveError::Integrity {
        message: format!("invalid post-quantum public key: {err}"),
    })
}

fn parse_node_version(value: i64) -> Result<u64, DriveError> {
    if value < 1 {
        return Err(DriveError::Integrity {
            message: "negative or zero node version from server".to_string(),
        });
    }
    u64::try_from(value).map_err(|_| DriveError::Integrity {
        message: "negative node version from server".to_string(),
    })
}

#[uniffi::export]
impl DriveClient {
    /// Keep pinned public keys in `path` so a changed key is still noticed after a restart.
    pub fn set_people_trust_path(&self, path: String) -> Result<(), DriveError> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(DriveError::InvalidArgument {
                message: "path must not be empty".to_string(),
            });
        }
        let path = PathBuf::from(trimmed);
        let trust = PeopleTrust::load(&path).map_err(people_error)?;
        *self
            .people_trust
            .lock()
            .map_err(|_| trust_unavailable())? = trust;
        *self
            .people_trust_path
            .lock()
            .map_err(|_| trust_unavailable())? = Some(path);
        Ok(())
    }

    /// Look up another account's public key by email and remember it the first time it is seen.
    pub fn lookup_person(&self, email: String) -> Result<PersonKey, DriveError> {
        let (account_id, recipient_pk, safety) = self.lookup_person_key(&email)?;
        Ok(PersonKey {
            account_id,
            public_key_b64: encode_b64(&recipient_pk.to_bytes()),
            safety_number: safety,
        })
    }

    /// Share a file with another account, view only. The file key is wrapped to their public key.
    pub fn share_file_with_person(
        &self,
        node_id: String,
        email: String,
    ) -> Result<PersonShare, DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let own_key = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| DriveError::InvalidArgument {
                message: "this vault has no post-quantum key for sharing with people".to_string(),
            })?;
        let node: crate::NodeResponse = self.get_json(&format!("nodes/{parsed_id}"))?;
        if node.deleted_at.is_some() {
            return Err(DriveError::NotFound {
                message: format!("node {parsed_id} is in the trash"),
            });
        }
        if node.is_dir {
            return Err(DriveError::InvalidArgument {
                message: "only files can be shared with people".to_string(),
            });
        }
        let node_version = parse_node_version(node.version)?;
        let metadata = crate::open_verified_file_metadata(&vault, &node)?;

        let (recipient_account_id, recipient_pk, safety) = self.lookup_person_key(&email)?;
        let sealed = seal_person_share(
            &metadata,
            parsed_id,
            node_version,
            &own_key.public,
            &recipient_pk,
        )?;
        let req = CreatePersonShareDto {
            node_id: parsed_id,
            node_version: node.version,
            recipient_account_id: recipient_account_id.clone(),
            recipient_public_key_b64: encode_b64(&recipient_pk.to_bytes()),
            encrypted_payload_b64: encode_b64(&sealed),
        };
        let url = format!("{}/api/v1/people/shares", self.base_url);
        let resp = self.with_auth(self.http.post(&url)).json(&req).send()?;
        let created: PersonShareCreatedDto = check_response(resp)?.json()?;
        Ok(PersonShare {
            share_id: created.id.to_string(),
            node_id: parsed_id.to_string(),
            recipient_account_id,
            safety_number: safety,
            created_at: created.created_at,
        })
    }

    /// List active file shares the signed-in account has sent.
    pub fn list_outgoing_person_shares(&self) -> Result<Vec<OutgoingPersonShare>, DriveError> {
        let entries: Vec<PersonShareDto> = self.get_json("people/shares")?;
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            let sender_pk = parse_public_key(&entry.sender_public_key_b64)?;
            let recipient_pk = parse_public_key(&entry.recipient_public_key_b64)?;
            let safety =
                self.pin_person_key(&entry.recipient_account_id, &recipient_pk, &sender_pk)?;
            out.push(OutgoingPersonShare {
                share_id: entry.id.to_string(),
                node_id: entry.node_id.to_string(),
                recipient_account_id: entry.recipient_account_id,
                sender_public_key_b64: entry.sender_public_key_b64,
                recipient_public_key_b64: entry.recipient_public_key_b64,
                safety_number: safety,
                created_at: entry.created_at,
            });
        }
        Ok(out)
    }

    /// List files other accounts have shared with the signed-in account.
    pub fn list_shared_with_me(&self) -> Result<Vec<SharedWithMe>, DriveError> {
        let entries: Vec<PersonShareDto> = self.get_json("people/shared-with-me")?;
        let vault = self.fetch_and_unlock_vault()?;
        let own_key = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| DriveError::Integrity {
                message: "this vault has no post-quantum key to open shared files".to_string(),
            })?;
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            let recipient_pk = parse_public_key(&entry.recipient_public_key_b64)?;
            if recipient_pk != own_key.public {
                return Err(DriveError::Integrity {
                    message: format!(
                        "share {} is addressed to a different or older key",
                        entry.id
                    ),
                });
            }
            let sender_pk = parse_public_key(&entry.sender_public_key_b64)?;
            let safety =
                self.pin_person_key(&entry.sender_account_id, &sender_pk, &own_key.public)?;
            let node_version = parse_node_version(entry.node_version)?;
            let envelope = decode_b64(&entry.encrypted_payload_b64)?;
            let payload = open_person_share(
                &envelope,
                &own_key.secret,
                entry.node_id,
                node_version,
                &sender_pk,
                &own_key.public,
            )?;
            out.push(SharedWithMe {
                share_id: entry.id.to_string(),
                node_id: entry.node_id.to_string(),
                node_version,
                sender_account_id: entry.sender_account_id,
                sender_public_key_b64: entry.sender_public_key_b64,
                recipient_public_key_b64: entry.recipient_public_key_b64,
                safety_number: safety,
                name: payload.metadata.name,
                size_bytes: payload.metadata.size_bytes,
                mime_type: payload.metadata.mime_type,
                created_at: entry.created_at,
            });
        }
        Ok(out)
    }

    /// Download a view-only file shared with the signed-in account, verifying its hash and size.
    pub fn download_shared_file(
        &self,
        share_id: String,
        dest_path: String,
    ) -> Result<(), DriveError> {
        let parsed_share = parse_uuid(&share_id, "share_id")?;
        let manifest: PersonShareManifestDto =
            self.get_json(&format!("people/shares/{parsed_share}"))?;
        let PersonShareManifestDto {
            share,
            mut chunks,
        } = manifest;
        let vault = self.fetch_and_unlock_vault()?;
        let own_key = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| DriveError::Integrity {
                message: "this vault has no post-quantum key to open shared files".to_string(),
            })?;
        let recipient_pk = parse_public_key(&share.recipient_public_key_b64)?;
        if recipient_pk != own_key.public {
            return Err(DriveError::Integrity {
                message: "this share is addressed to a different or older key".to_string(),
            });
        }
        let sender_pk = parse_public_key(&share.sender_public_key_b64)?;
        let _safety = self.pin_person_key(&share.sender_account_id, &sender_pk, &own_key.public)?;
        let node_version = parse_node_version(share.node_version)?;
        let envelope = decode_b64(&share.encrypted_payload_b64)?;
        let payload = open_person_share(
            &envelope,
            &own_key.secret,
            share.node_id,
            node_version,
            &sender_pk,
            &own_key.public,
        )?;
        let metadata = payload.metadata;
        chunks.sort_by_key(|chunk| chunk.chunk_index);

        let dest = Path::new(&dest_path);
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = crate::temp_output_path(dest);
        let download_res: Result<(), DriveError> = (|| {
            let tmp_file = File::create(&tmp_path)?;
            let mut writer = BufWriter::new(tmp_file);
            let mut hasher = blake3::Hasher::new();
            let mut total_written: u64 = 0;

            for (expected_idx, chunk) in chunks.iter().enumerate() {
                let chunk_index = u32::try_from(chunk.chunk_index).map_err(|_| {
                    DriveError::Integrity {
                        message: "negative chunk_index from server".to_string(),
                    }
                })?;
                if chunk_index as usize != expected_idx {
                    return Err(DriveError::Integrity {
                        message: format!(
                            "non-contiguous chunk index: expected {expected_idx}, got {chunk_index}"
                        ),
                    });
                }
                let url = format!(
                    "{}/api/v1/people/shares/{}/blobs/{}",
                    self.base_url, parsed_share, chunk.blob_id
                );
                let resp = self.with_auth(self.http.get(&url)).send()?;
                let encrypted = check_response(resp)?.bytes()?.to_vec();
                if i64::try_from(encrypted.len()).ok() != Some(chunk.size_bytes) {
                    return Err(DriveError::Integrity {
                        message: "shared chunk size does not match the manifest".to_string(),
                    });
                }
                let plaintext = Zeroizing::new(decrypt_chunk(
                    &metadata.file_key,
                    share.node_id,
                    chunk_index,
                    metadata.chunk_version(node_version),
                    &encrypted,
                )?);
                hasher.update(&plaintext);
                writer.write_all(&plaintext)?;
                total_written += plaintext.len() as u64;
            }

            writer.flush()?;
            writer.get_ref().sync_data()?;
            drop(writer);

            if total_written != metadata.size_bytes {
                return Err(DriveError::Integrity {
                    message: format!(
                        "size mismatch: expected {} bytes, got {total_written}",
                        metadata.size_bytes
                    ),
                });
            }
            let actual_hash = hasher.finalize().to_hex().to_string();
            if actual_hash != metadata.blake3_hash {
                return Err(DriveError::Integrity {
                    message: format!(
                        "BLAKE3 hash mismatch: expected {}, got {actual_hash}",
                        metadata.blake3_hash
                    ),
                });
            }

            #[cfg(windows)]
            if dest.exists() {
                let _ = fs::remove_file(dest);
            }
            fs::rename(&tmp_path, dest)?;
            Ok(())
        })();
        if download_res.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        download_res
    }

    /// Turn off a share the signed-in account created.
    pub fn revoke_person_share(&self, share_id: String) -> Result<(), DriveError> {
        let parsed_id = parse_uuid(&share_id, "share_id")?;
        let url = format!("{}/api/v1/people/shares/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.delete(&url)).send()?;
        check_response(resp)?;
        Ok(())
    }
}

impl DriveClient {
    fn lookup_person_key(
        &self,
        email: &str,
    ) -> Result<(String, PqPublicKey, String), DriveError> {
        let normalized = validate_email(email)?;
        let account_id = derive_account_id(&normalized);
        let vault = self.fetch_and_unlock_vault()?;
        let own_key = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| DriveError::InvalidArgument {
                message: "this vault has no post-quantum key for sharing with people".to_string(),
            })?;
        let url = format!("{}/api/v1/people/lookup/{account_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let dto: PersonKeyDto = check_response(resp)?.json()?;
        if dto.account_id != account_id {
            return Err(DriveError::Integrity {
                message: "the server returned a different account".to_string(),
            });
        }
        let recipient_pk = parse_public_key(&dto.public_key_b64)?;
        let safety = self.pin_person_key(&account_id, &recipient_pk, &own_key.public)?;
        Ok((account_id, recipient_pk, safety))
    }

    fn pin_person_key(
        &self,
        account_id: &str,
        key: &PqPublicKey,
        own_key: &PqPublicKey,
    ) -> Result<String, DriveError> {
        let path = self
            .people_trust_path
            .lock()
            .map_err(|_| trust_unavailable())?
            .clone();
        let mut trust = match &path {
            Some(path) => PeopleTrust::load(path).map_err(people_error)?,
            None => self
                .people_trust
                .lock()
                .map_err(|_| trust_unavailable())?
                .clone(),
        };
        let outcome = trust
            .verify_and_pin(account_id, key, own_key)
            .map_err(people_error)?;
        if outcome.newly_pinned
            && let Some(path) = &path
        {
            trust.save(path).map_err(people_error)?;
        }
        if let Ok(mut guard) = self.people_trust.lock() {
            *guard = trust;
        }
        Ok(outcome.safety_number)
    }
}

/// Exposed for hosts that already hold both public keys and want to compare the same number.
#[uniffi::export]
pub fn people_safety_number(
    first_public_key_b64: String,
    second_public_key_b64: String,
) -> Result<String, DriveError> {
    let first = parse_public_key(&first_public_key_b64)?;
    let second = parse_public_key(&second_public_key_b64)?;
    Ok(safety_number(&first, &second))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_changed_becomes_a_typed_warning() {
        let err = people_error(PeopleError::KeyChanged {
            account_id: "a".repeat(64),
            old_safety: "00000 00000 00000 00000 00000 00000".into(),
            new_safety: "11111 11111 11111 11111 11111 11111".into(),
        });
        assert!(matches!(err, DriveError::KeyChanged { .. }));
        assert!(err.to_string().contains("changed"));
    }

    #[test]
    fn trust_path_rejects_empty_and_damaged_files() {
        let client = DriveClient::new(
            "https://drive.local".into(),
            Some("token".into()),
            "strong-password".into(),
        )
        .unwrap();
        assert!(matches!(
            client.set_people_trust_path("  ".into()),
            Err(DriveError::InvalidArgument { .. })
        ));

        let path = std::env::temp_dir().join(format!(
            "opsdesk-people-damaged-{}.json",
            Uuid::new_v4()
        ));
        std::fs::write(&path, b"not json").unwrap();
        assert!(client
            .set_people_trust_path(path.to_string_lossy().into_owned())
            .is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn safety_number_round_trips_through_ffi_helper() {
        let a = drive_core::generate_pq_keypair().public;
        let b = drive_core::generate_pq_keypair().public;
        let a_b64 = encode_b64(&a.to_bytes());
        let b_b64 = encode_b64(&b.to_bytes());
        let from_ffi = people_safety_number(a_b64.clone(), b_b64.clone()).unwrap();
        assert_eq!(from_ffi, safety_number(&a, &b));
        assert!(people_safety_number("AAAA".into(), b_b64).is_err());
    }
}
