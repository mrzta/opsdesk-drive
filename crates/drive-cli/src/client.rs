use std::time::Duration;

use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header, StatusCode,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Limit for requests whose body lists every chunk of a file: with millions of chunks these can far
/// exceed the default 30 seconds.
const NODE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Request payload for `POST /api/v1/admin/invites`.
#[derive(Debug, Clone, Serialize)]
pub struct CreateInviteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
}

/// Response from `POST /api/v1/admin/invites`; `code` is shown only once.
#[derive(Debug, Clone, Deserialize)]
pub struct CreatedInviteResponse {
    pub id: Uuid,
    pub code: String,
    pub expires_at: i64,
}

/// Entry returned by `GET /api/v1/admin/invites`.
#[derive(Debug, Clone, Deserialize)]
pub struct InviteSummaryResponse {
    pub id: Uuid,
    pub expires_at: i64,
    pub used_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub active: bool,
}

/// Encrypted key bundle stored under `/api/v1/keystore/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyStoreDto {
    pub cipher_suite: String,
    pub salt_b64: String,
    pub wrapped_master_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_public_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_pq_secret_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

/// Ordered chunk reference associated with a file node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRefDto {
    pub chunk_index: i32,
    pub blob_id: Uuid,
    pub size_bytes: i64,
}

/// Request payload for `POST /api/v1/nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitNodeRequest {
    pub id: Uuid,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    #[serde(default)]
    pub is_dir: bool,
    pub encrypted_meta_b64: String,
    pub version: i64,
    #[serde(default)]
    pub chunks: Vec<ChunkRefDto>,
}

/// Response payload for `POST /api/v1/nodes` and `GET /api/v1/nodes/{node_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeResponse {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub is_dir: bool,
    pub encrypted_meta_b64: String,
    pub version: i64,
    pub chunks: Vec<ChunkRefDto>,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
}

/// Entry of `GET /api/v1/trash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashItemDto {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub is_dir: bool,
    pub encrypted_meta_b64: String,
    pub version: i64,
    pub deleted_at: i64,
    pub expires_at: i64,
}

/// Response payload for `POST /api/v1/trash/{node_id}/restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreResponse {
    pub restored: Vec<Uuid>,
    pub incomplete: Vec<Uuid>,
}

/// Response payload for `DELETE /api/v1/trash/{node_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeResponse {
    pub purged: u64,
}

/// Entry of `GET /api/v1/nodes/{node_id}/versions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeVersionDto {
    pub version: i64,
    pub parent_id: Option<Uuid>,
    pub encrypted_meta_b64: String,
    pub created_at: i64,
    pub replaced_at: i64,
    pub expires_at: i64,
}

/// Single event entry returned by `GET /api/v1/sync/changes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncEventDto {
    pub seq_id: i64,
    pub node_id: Uuid,
    pub action: String,
    pub created_at: i64,
}

/// Response payload for `GET /api/v1/sync/changes?since=<seq_id>&limit=<n>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesResponse {
    pub events: Vec<SyncEventDto>,
    pub latest_seq: i64,
}

/// Response payload for `PUT /api/v1/blobs/{blob_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobUploadResponse {
    pub blob_id: Uuid,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageResponse {
    pub used_bytes: u64,
    pub reclaimable_bytes: u64,
    pub file_count: u64,
    pub folder_count: u64,
    pub free_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    error: String,
}

/// Structured HTTP client error mapped cleanly from `drive-server` status codes and JSON errors.
#[derive(Debug, Error)]
pub enum ApiError {
    #[error("authentication failed (HTTP 401): {message}")]
    Unauthorized { message: String },

    #[error("resource not found (HTTP 404): {message}")]
    NotFound { message: String },

    #[error("bad request (HTTP 400): {message}")]
    BadRequest { message: String },

    #[error("request exceeds a size limit of the server or a proxy (HTTP 413): {message}")]
    PayloadTooLarge { message: String },

    #[error("conflict (HTTP 409): {message}")]
    Conflict { message: String },

    #[error("server error (HTTP {status}): {message}")]
    Server { status: u16, message: String },

    #[error("unexpected HTTP status {status}: {message}")]
    UnexpectedStatus { status: u16, message: String },

    #[error("HTTP transport error: {0}")]
    Transport(#[from] reqwest::Error),
}

/// Map an HTTP error status and raw response body into a typed [`ApiError`].
pub fn map_http_error(status: StatusCode, raw_body: &str) -> ApiError {
    let message = serde_json::from_str::<ErrorEnvelope>(raw_body)
        .map(|env| env.error)
        .unwrap_or_else(|_| {
            let trimmed = raw_body.trim();
            if trimmed.is_empty() {
                status
                    .canonical_reason()
                    .unwrap_or("unknown error")
                    .to_string()
            } else {
                trimmed.to_string()
            }
        });

    match status {
        StatusCode::UNAUTHORIZED => ApiError::Unauthorized { message },
        StatusCode::NOT_FOUND => ApiError::NotFound { message },
        StatusCode::BAD_REQUEST => ApiError::BadRequest { message },
        StatusCode::PAYLOAD_TOO_LARGE => ApiError::PayloadTooLarge { message },
        StatusCode::CONFLICT => ApiError::Conflict { message },
        s if s.is_server_error() => ApiError::Server {
            status: s.as_u16(),
            message,
        },
        s => ApiError::UnexpectedStatus {
            status: s.as_u16(),
            message,
        },
    }
}

/// Blocking HTTP client for talking to `drive-server`.
pub struct DriveApiClient {
    base_url: String,
    api_token: Option<String>,
    http: Client,
}

impl DriveApiClient {
    pub fn new(server_url: &str, api_token: Option<String>) -> Result<Self, ApiError> {
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            base_url: server_url.trim().trim_end_matches('/').to_string(),
            api_token: api_token.filter(|t| !t.is_empty()),
            http,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn get_keystore(&self, id: &str) -> Result<Option<KeyStoreDto>, ApiError> {
        let url = format!("{}/api/v1/keystore/{id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = check_response(resp)?;
        Ok(Some(resp.json()?))
    }

    pub fn put_keystore(&self, id: &str, dto: &KeyStoreDto) -> Result<KeyStoreDto, ApiError> {
        let url = format!("{}/api/v1/keystore/{id}", self.base_url);
        let resp = self.with_auth(self.http.put(&url)).json(dto).send()?;
        let resp = check_response(resp)?;
        Ok(resp.json()?)
    }

    /// Check if `blob_id` already exists on the server via `HEAD /api/v1/blobs/{blob_id}`.
    /// Returns `Ok(Some(content_length))` when present or `Ok(None)` on `404`.
    pub fn head_blob(&self, blob_id: Uuid) -> Result<Option<u64>, ApiError> {
        let url = format!("{}/api/v1/blobs/{blob_id}", self.base_url);
        let resp = self.with_auth(self.http.head(&url)).send()?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = check_response(resp)?;
        let len = resp
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        Ok(Some(len))
    }

    pub fn put_blob(
        &self,
        blob_id: Uuid,
        ciphertext: Vec<u8>,
    ) -> Result<BlobUploadResponse, ApiError> {
        let url = format!("{}/api/v1/blobs/{blob_id}", self.base_url);
        let resp = self
            .with_auth(self.http.put(&url))
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(ciphertext)
            .send()?;
        let resp = check_response(resp)?;
        Ok(resp.json()?)
    }

    pub fn get_blob(&self, blob_id: Uuid) -> Result<Vec<u8>, ApiError> {
        let url = format!("{}/api/v1/blobs/{blob_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let resp = check_response(resp)?;
        Ok(resp.bytes()?.to_vec())
    }

    pub fn get_usage(&self) -> Result<UsageResponse, ApiError> {
        let url = format!("{}/api/v1/usage", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let resp = check_response(resp)?;
        Ok(resp.json()?)
    }

    pub fn commit_node(&self, req: &CommitNodeRequest) -> Result<NodeResponse, ApiError> {
        let url = format!("{}/api/v1/nodes", self.base_url);
        let resp = self.with_auth(self.http.post(&url)).json(req).timeout(NODE_REQUEST_TIMEOUT).send()?;
        let resp = check_response(resp)?;
        Ok(resp.json()?)
    }

    pub fn get_node(&self, node_id: Uuid) -> Result<NodeResponse, ApiError> {
        let url = format!("{}/api/v1/nodes/{node_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).timeout(NODE_REQUEST_TIMEOUT).send()?;
        let resp = check_response(resp)?;
        Ok(resp.json()?)
    }

    /// Like [`DriveApiClient::get_node`], but `Ok(None)` when the node has never existed.
    pub fn find_node(&self, node_id: Uuid) -> Result<Option<NodeResponse>, ApiError> {
        match self.get_node(node_id) {
            Ok(node) => Ok(Some(node)),
            Err(ApiError::NotFound { .. }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn list_nodes(&self) -> Result<Vec<NodeResponse>, ApiError> {
        let url = format!("{}/api/v1/nodes", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).timeout(NODE_REQUEST_TIMEOUT).send()?;
        let resp = check_response(resp)?;
        Ok(resp.json()?)
    }

    pub fn list_trash(&self) -> Result<Vec<TrashItemDto>, ApiError> {
        self.send_node_request(self.http.get(self.url("trash")))
    }

    pub fn restore_node(&self, node_id: Uuid, contents: bool) -> Result<RestoreResponse, ApiError> {
        let url = self.url(&format!("trash/{node_id}/restore?contents={contents}"));
        self.send_node_request(self.http.post(url))
    }

    pub fn purge_node(&self, node_id: Uuid) -> Result<PurgeResponse, ApiError> {
        self.send_node_request(self.http.delete(self.url(&format!("trash/{node_id}"))))
    }

    pub fn list_versions(&self, node_id: Uuid) -> Result<Vec<NodeVersionDto>, ApiError> {
        self.send_node_request(self.http.get(self.url(&format!("nodes/{node_id}/versions"))))
    }

    pub fn get_version(&self, node_id: Uuid, version: u64) -> Result<NodeResponse, ApiError> {
        let url = self.url(&format!("nodes/{node_id}/versions/{version}"));
        self.send_node_request(self.http.get(url))
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/{path}", self.base_url)
    }

    fn send_node_request<T: DeserializeOwned>(&self, req: RequestBuilder) -> Result<T, ApiError> {
        let resp = self.with_auth(req).timeout(NODE_REQUEST_TIMEOUT).send()?;
        Ok(check_response(resp)?.json()?)
    }

    pub fn get_sync_changes(
        &self,
        since: i64,
        limit: Option<i64>,
    ) -> Result<ChangesResponse, ApiError> {
        let mut url = format!("{}/api/v1/sync/changes?since={since}", self.base_url);
        if let Some(lim) = limit {
            url.push_str(&format!("&limit={lim}"));
        }
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let resp = check_response(resp)?;
        Ok(resp.json()?)
    }

    pub fn create_share(
        &self,
        req: &crate::shares::CreateShareRequest,
    ) -> Result<crate::shares::CreateShareResponse, ApiError> {
        let url = format!("{}/api/v1/shares", self.base_url);
        let resp = self.with_auth(self.http.post(&url)).json(req).send()?;
        let resp = check_response(resp)?;
        Ok(resp.json()?)
    }

    pub fn revoke_share(&self, share_id: Uuid) -> Result<(), ApiError> {
        let url = format!("{}/api/v1/shares/{share_id}", self.base_url);
        let resp = self.with_auth(self.http.delete(&url)).send()?;
        check_response(resp)?;
        Ok(())
    }

    /// Create a single-use invitation code through the admin endpoint.
    pub fn create_invite(
        &self,
        expires_at: Option<i64>,
        expires_in: Option<u64>,
    ) -> Result<CreatedInviteResponse, ApiError> {
        let url = format!("{}/api/v1/admin/invites", self.base_url);
        let req = CreateInviteRequest {
            expires_at,
            expires_in,
        };
        let resp = self.with_auth(self.http.post(&url)).json(&req).send()?;
        let resp = check_response(resp)?;
        Ok(resp.json()?)
    }

    /// List invitation metadata; plaintext codes are never returned again.
    pub fn list_invites(&self) -> Result<Vec<InviteSummaryResponse>, ApiError> {
        let url = format!("{}/api/v1/admin/invites", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let resp = check_response(resp)?;
        Ok(resp.json()?)
    }

    /// Revoke an invitation so it cannot be used.
    pub fn revoke_invite(&self, invite_id: Uuid) -> Result<(), ApiError> {
        let url = format!("{}/api/v1/admin/invites/{invite_id}", self.base_url);
        let resp = self.with_auth(self.http.delete(&url)).send()?;
        check_response(resp)?;
        Ok(())
    }

    fn with_auth(&self, builder: RequestBuilder) -> RequestBuilder {
        match self.api_token.as_deref() {
            Some(token) => builder.bearer_auth(token),
            None => builder,
        }
    }
}

fn check_response(resp: Response) -> Result<Response, ApiError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().unwrap_or_default();
    Err(map_http_error(status, &body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_http_statuses_and_json_errors_cleanly() {
        let err = map_http_error(StatusCode::UNAUTHORIZED, r#"{"error":"unauthorized"}"#);
        assert!(matches!(err, ApiError::Unauthorized { ref message } if message == "unauthorized"));

        let err = map_http_error(StatusCode::NOT_FOUND, r#"{"error":"node not found"}"#);
        assert!(matches!(err, ApiError::NotFound { ref message } if message == "node not found"));

        let err = map_http_error(StatusCode::BAD_REQUEST, r#"{"error":"invalid blob_id"}"#);
        assert!(matches!(err, ApiError::BadRequest { ref message } if message == "invalid blob_id"));

        let err = map_http_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            r#"{"error":"blob exceeds maximum size"}"#,
        );
        assert!(
            matches!(err, ApiError::PayloadTooLarge { ref message } if message.contains("maximum size"))
        );

        let err = map_http_error(StatusCode::INTERNAL_SERVER_ERROR, "plain gateway timeout");
        assert!(
            matches!(err, ApiError::Server { status: 500, ref message } if message == "plain gateway timeout")
        );

        let err = map_http_error(StatusCode::CONFLICT, "");
        assert!(
            matches!(err, ApiError::Conflict { ref message } if message == "Conflict")
        );
    }
}
