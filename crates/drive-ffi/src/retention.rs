//! How long the signed-in account keeps old versions and trash.

use serde::{Deserialize, Serialize};

use super::{check_response, DriveClient, DriveError};

const VERSION_DAY_OPTIONS: [u32; 3] = [30, 90, 365];
const TRASH_DAY_OPTIONS: [u32; 2] = [30, 90];

/// How long this account keeps replaced versions and deleted items. `None` means forever.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RetentionSettings {
    pub versions_days: Option<u32>,
    pub trash_days: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RetentionDto {
    versions_days: Option<i32>,
    trash_days: Option<i32>,
}

impl RetentionDto {
    fn into_settings(self) -> Result<RetentionSettings, DriveError> {
        let convert =
            |days: Option<i32>, allowed: &[u32], what: &str| -> Result<Option<u32>, DriveError> {
                let Some(days) = days else {
                    return Ok(None);
                };
                let days = u32::try_from(days).ok().filter(|days| allowed.contains(days)).ok_or_else(
                    || DriveError::Integrity {
                        message: format!("the server sent an invalid {what} retention period"),
                    },
                )?;
                Ok(Some(days))
            };
        Ok(RetentionSettings {
            versions_days: convert(self.versions_days, &VERSION_DAY_OPTIONS, "version")?,
            trash_days: convert(self.trash_days, &TRASH_DAY_OPTIONS, "trash")?,
        })
    }
}

fn checked_days(
    days: Option<u32>,
    allowed: &[u32],
    what: &str,
) -> Result<Option<i32>, DriveError> {
    let Some(days) = days else {
        return Ok(None);
    };
    if !allowed.contains(&days) {
        let choices = allowed
            .iter()
            .map(|days| days.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(DriveError::InvalidArgument {
            message: format!("{what} can be kept for {choices} days, or always"),
        });
    }
    i32::try_from(days).map(Some).map_err(|_| DriveError::InvalidArgument {
        message: format!("{what} retention is out of range"),
    })
}

#[uniffi::export]
impl DriveClient {
    /// How long the signed-in account keeps old versions and trash.
    pub fn get_retention(&self) -> Result<RetentionSettings, DriveError> {
        let dto: RetentionDto = self.get_json("retention")?;
        dto.into_settings()
    }

    /// Change how long the signed-in account keeps old versions and trash. `None` keeps forever;
    /// the change applies at the next cleanup sweep.
    pub fn set_retention(
        &self,
        versions_days: Option<u32>,
        trash_days: Option<u32>,
    ) -> Result<RetentionSettings, DriveError> {
        let request = RetentionDto {
            versions_days: checked_days(versions_days, &VERSION_DAY_OPTIONS, "old versions")?,
            trash_days: checked_days(trash_days, &TRASH_DAY_OPTIONS, "the trash")?,
        };
        let url = format!("{}/api/v1/retention", self.base_url);
        let resp = self.with_auth(self.http.put(&url)).json(&request).send()?;
        let dto: RetentionDto = check_response(resp)?.json()?;
        dto.into_settings()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_periods_are_rejected_before_connecting() {
        let client = DriveClient::new(
            "https://drive.local".into(),
            Some("token".into()),
            "strong-password".into(),
        )
        .unwrap();
        assert!(matches!(
            client.set_retention(Some(31), Some(30)),
            Err(DriveError::InvalidArgument { .. })
        ));
        assert!(matches!(
            client.set_retention(Some(30), Some(365)),
            Err(DriveError::InvalidArgument { .. })
        ));
        assert_eq!(
            checked_days(Some(365), &VERSION_DAY_OPTIONS, "old versions").unwrap(),
            Some(365)
        );
        assert_eq!(
            checked_days(None, &TRASH_DAY_OPTIONS, "the trash").unwrap(),
            None
        );
    }

    #[test]
    fn server_periods_are_converted_and_invalid_values_refused() {
        let settings = RetentionDto {
            versions_days: Some(90),
            trash_days: None,
        }
        .into_settings()
        .unwrap();
        assert_eq!(
            settings,
            RetentionSettings {
                versions_days: Some(90),
                trash_days: None,
            }
        );
        for dto in [
            RetentionDto {
                versions_days: Some(-1),
                trash_days: Some(30),
            },
            RetentionDto {
                versions_days: Some(45),
                trash_days: Some(30),
            },
            RetentionDto {
                versions_days: Some(30),
                trash_days: Some(365),
            },
        ] {
            assert!(matches!(
                dto.into_settings(),
                Err(DriveError::Integrity { .. })
            ));
        }
    }
}
