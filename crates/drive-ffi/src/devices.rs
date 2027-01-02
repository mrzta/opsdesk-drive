//! The signed-in devices. A device's name and platform are sealed with the vault's master key, so
//! only the owner's devices can read them.

use drive_core::{
    client::{open_device_info as open, seal_device_info as seal, DeviceInfo},
    encode_b64,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{check_response, parse_uuid, DriveClient, DriveError};

const MAX_NAME_CHARS: usize = 100;
const MAX_PLATFORM_CHARS: usize = 40;

/// A device that is signed in to the account.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DeviceSummary {
    pub device_id: String,
    /// `None` if the device has not said, or what it said cannot be read with this vault's key.
    pub name: Option<String>,
    pub platform: Option<String>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    /// The device making this request.
    pub is_current: bool,
}


#[derive(Deserialize)]
struct DeviceDto {
    id: Uuid,
    encrypted_info_b64: Option<String>,
    created_at: i64,
    last_used_at: Option<i64>,
    current: bool,
}

#[derive(Serialize)]
struct DeviceInfoRequest {
    encrypted_info_b64: String,
}

fn clean(value: &str, max_chars: usize) -> String {
    let printable = value.trim().chars().filter(|c| !c.is_control());
    printable.take(max_chars).collect()
}

#[uniffi::export]
impl DriveClient {
    /// Every device signed in to the account. Needs a session, not the server's API token.
    pub fn list_devices(&self) -> Result<Vec<DeviceSummary>, DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let devices: Vec<DeviceDto> = self.get_json("devices")?;
        Ok(devices
            .into_iter()
            .map(|device| {
                let info = device
                    .encrypted_info_b64
                    .as_deref()
                    .and_then(|sealed| open(&vault.master_key, device.id, sealed));
                let (name, platform) = info.map(|i| (i.name, i.platform)).unzip();
                DeviceSummary {
                    device_id: device.id.to_string(),
                    name,
                    platform,
                    created_at: device.created_at,
                    last_used_at: device.last_used_at,
                    is_current: device.current,
                }
            })
            .collect())
    }

    /// Set the name and platform that the list shows for this device.
    pub fn register_device(&self, name: String, platform: String) -> Result<(), DriveError> {
        let info = DeviceInfo {
            name: clean(&name, MAX_NAME_CHARS),
            platform: clean(&platform, MAX_PLATFORM_CHARS),
        };
        if info.name.is_empty() {
            return Err(DriveError::InvalidArgument {
                message: "the device name must not be empty".to_string(),
            });
        }
        let vault = self.fetch_and_unlock_vault()?;
        let devices: Vec<DeviceDto> = self.get_json("devices")?;
        let id = devices
            .iter()
            .find(|device| device.current)
            .map(|device| device.id)
            .ok_or_else(|| DriveError::NotFound {
                message: "this device is not in the list".to_string(),
            })?;
        let request = DeviceInfoRequest {
            encrypted_info_b64: encode_b64(&seal(&vault.master_key, id, &info)?),
        };
        let url = format!("{}/api/v1/devices/{id}", self.base_url);
        check_response(self.with_auth(self.http.put(&url)).json(&request).send()?)?;
        Ok(())
    }

    /// Sign a device out. It needs the password to connect again.
    pub fn sign_out_device(&self, device_id: String) -> Result<(), DriveError> {
        let id = parse_uuid(&device_id, "device_id")?;
        let url = format!("{}/api/v1/devices/{id}", self.base_url);
        check_response(self.with_auth(self.http.delete(&url)).send()?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use drive_core::generate_key;

    use super::*;

    #[test]
    fn details_open_only_with_the_vault_key_and_for_their_own_device() {
        let key = generate_key();
        let id = Uuid::new_v4();
        let info = DeviceInfo {
            name: "Work laptop".into(),
            platform: "Windows".into(),
        };
        let sealed = encode_b64(&seal(&key, id, &info).unwrap());

        assert_eq!(open(&key, id, &sealed).unwrap().name, "Work laptop");
        assert!(open(&generate_key(), id, &sealed).is_none());
        assert!(open(&key, Uuid::new_v4(), &sealed).is_none());
        assert!(open(&key, id, "not base64!").is_none());
    }
}
