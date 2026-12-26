//! Password-protected public links.

use super::{DriveClient, DriveError, ShareResult};

#[uniffi::export]
impl DriveClient {
    pub fn share_file_with_password(
        &self,
        node_id: String,
        expires_at: Option<i64>,
        password: Option<String>,
    ) -> Result<ShareResult, DriveError> {
        self.share_node(node_id, expires_at, password.as_deref())
    }

    pub fn share_folder_with_password(
        &self,
        node_id: String,
        expires_at: Option<i64>,
        password: Option<String>,
    ) -> Result<ShareResult, DriveError> {
        self.share_node(node_id, expires_at, password.as_deref())
    }
}
