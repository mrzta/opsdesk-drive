use serde::Deserialize;

use super::{check_response, DriveClient, DriveError};

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct UsageSummary {
    pub used_bytes: u64,
    pub reclaimable_bytes: u64,
    pub file_count: u64,
    pub folder_count: u64,
    pub free_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct UsageDto {
    used_bytes: u64,
    reclaimable_bytes: u64,
    file_count: u64,
    folder_count: u64,
    free_bytes: u64,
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
        })
    }
}
