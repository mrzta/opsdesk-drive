use serde::Deserialize;

use super::{check_response, DriveClient, DriveError};

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct UsageSummary {
    pub used_bytes: u64,
    pub reclaimable_bytes: u64,
    pub file_count: u64,
    pub folder_count: u64,
    pub free_bytes: u64,
    /// Whether the server backs itself up. None for a server that does not say.
    pub backups_on: Option<bool>,
    /// When it last did, in milliseconds since 1970.
    pub last_backup_at: Option<i64>,
    /// The release that the server was installed from, such as `v0.1.26`. None if it does not say.
    pub server_version: Option<String>,
    /// Whether it installs newer versions by itself, and could the last time.
    pub server_updates_itself: bool,
    /// Whether this account manages the server. None for a server that does not say.
    pub is_admin: Option<bool>,
    /// The most that this account may store, if the admin set a limit.
    pub limit_bytes: Option<u64>,
    /// What the server tells the one who manages it, one plain line each: a backup that did not work, a disk
    /// that is nearly full. Empty for everybody else, and from a server that does not say.
    pub warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct WarningDto {
    text: String,
}

#[derive(Debug, Deserialize)]
struct UsageDto {
    used_bytes: u64,
    reclaimable_bytes: u64,
    file_count: u64,
    folder_count: u64,
    free_bytes: u64,
    #[serde(default)]
    backups_on: Option<bool>,
    #[serde(default)]
    last_backup_at: Option<i64>,
    #[serde(default)]
    server_version: Option<String>,
    #[serde(default)]
    updates_itself: bool,
    #[serde(default)]
    is_admin: Option<bool>,
    #[serde(default)]
    limit_bytes: Option<u64>,
    #[serde(default)]
    warnings: Vec<WarningDto>,
}

#[uniffi::export]
impl DriveClient {
    /// Fetch storage usage from `GET /api/v1/usage`.
    pub fn get_usage(&self) -> Result<UsageSummary, DriveError> {
        let url = format!("{}/api/v1/usage", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let dto: UsageDto = check_response(resp)?.json()?;
        Ok(UsageSummary {
            used_bytes: dto.used_bytes,
            reclaimable_bytes: dto.reclaimable_bytes,
            file_count: dto.file_count,
            folder_count: dto.folder_count,
            free_bytes: dto.free_bytes,
            backups_on: dto.backups_on,
            last_backup_at: dto.last_backup_at,
            server_version: dto.server_version,
            server_updates_itself: dto.updates_itself,
            is_admin: dto.is_admin,
            limit_bytes: dto.limit_bytes,
            warnings: dto.warnings.into_iter().map(|warning| warning.text).collect(),
        })
    }
}
