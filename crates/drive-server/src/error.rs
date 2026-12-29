use axum::{
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use thiserror::Error;

use crate::storage::StorageError;

/// Centralized HTTP error type returning clean JSON `{ "error": "..." }` responses without
/// leaking internal stack traces or database details.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("unauthorized")]
    Unauthorized,

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("too many attempts; try again in {0} seconds")]
    TooManyRequests(u64),

    #[error("service unavailable: {0}")]
    ServiceUnavailable(String),

    #[error("storage error: {0}")]
    Storage(#[from] StorageError),

    #[error("the server is busy; try again in a moment")]
    Busy,

    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, message) = match &self {
            AppError::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized".to_string()),
            AppError::Forbidden(msg) => (StatusCode::FORBIDDEN, msg.clone()),
            AppError::NotFound(msg) => (StatusCode::NOT_FOUND, msg.clone()),
            AppError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg.clone()),
            AppError::Conflict(msg) => (StatusCode::CONFLICT, msg.clone()),
            AppError::TooManyRequests(seconds) => {
                let mut response = (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({ "error": self.to_string() })),
                )
                    .into_response();
                response.headers_mut().insert(header::RETRY_AFTER, (*seconds).into());
                return response;
            }
            AppError::Busy => {
                let mut response = (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": self.to_string() })),
                )
                    .into_response();
                response.headers_mut().insert(header::RETRY_AFTER, 1.into());
                return response;
            }
            AppError::ServiceUnavailable(msg) => (StatusCode::SERVICE_UNAVAILABLE, msg.clone()),
            AppError::Storage(StorageError::InvalidBlobId) => (
                StatusCode::BAD_REQUEST,
                "invalid blob_id: expected UUID".to_string(),
            ),
            AppError::Storage(StorageError::AlreadyStored) => (
                StatusCode::CONFLICT,
                "a different blob is already stored under this id".to_string(),
            ),
            AppError::Storage(StorageError::NotFound) => {
                (StatusCode::NOT_FOUND, "blob not found".to_string())
            }
            AppError::Storage(StorageError::NoRoom) => (
                StatusCode::INSUFFICIENT_STORAGE,
                "your space on this server is used up; delete something, or ask the admin for more"
                    .to_string(),
            ),
            AppError::Storage(StorageError::PayloadTooLarge { max_bytes }) => (
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("blob exceeds maximum size of {max_bytes} bytes"),
            ),
            AppError::Storage(err) => {
                tracing::error!(error = %err, "blob storage failure");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal storage error".to_string(),
                )
            }
            AppError::Database(err) => {
                if let sqlx::Error::Database(db_err) = err
                    && db_err.code().as_deref() == Some("23503")
                {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "invalid parent_id foreign key reference" })),
                    )
                        .into_response();
                }
                tracing::error!(error = %err, "database failure");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal database error".to_string(),
                )
            }
        };

        (status, Json(json!({ "error": message }))).into_response()
    }
}
