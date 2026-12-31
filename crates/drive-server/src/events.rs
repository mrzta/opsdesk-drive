//! What happened to the server lately, for its owner to look back. Nothing about who or what.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::FromRow;

use crate::tables::Tables;

const SHOWN: i64 = 50;
const KEPT_DAYS: i32 = 30;

#[derive(Debug, Clone, Serialize, FromRow)]
pub(crate) struct Event {
    #[serde(serialize_with = "chrono::serde::ts_milliseconds::serialize")]
    pub at: DateTime<Utc>,
    pub kind: String,
    #[sqlx(default)]
    pub text: String,
    pub detail: String,
}

pub(crate) async fn note(pool: &Tables, kind: &str, detail: &str) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO server_events (kind, detail) VALUES ($1, $2)")
        .bind(kind)
        .bind(detail.chars().take(300).collect::<String>())
        .execute(pool)
        .await
        .map(drop)
}

/// The same, where there is nobody to tell that it could not be written down.
pub(crate) async fn note_or_log(pool: &Tables, kind: &str, detail: &str) {
    if let Err(err) = note(pool, kind, detail).await {
        tracing::warn!(error = %err, kind, "an event was not written down");
    }
}

fn text(kind: &str) -> &'static str {
    match kind {
        "started" => "Server started",
        "stopped" => "Server stopped",
        "updated" => "Updated to a new version",
        "copy_lost" => "A copy of the server is gone",
        "duty_moved" => "Another copy took over the backups and the clean-up",
        "backup_made" => "Backup made",
        "backup_failed" => "Backup failed",
        "cleaned_up" => "Cleaned up",
        "problem" => "Problem",
        "problem_over" => "Problem over",
        _ => "Something happened",
    }
}

/// The newest first.
pub(crate) async fn lately(pool: &Tables) -> Result<Vec<Event>, sqlx::Error> {
    let mut events: Vec<Event> =
        sqlx::query_as("SELECT at, kind, detail FROM server_events ORDER BY id DESC LIMIT $1")
            .bind(SHOWN)
            .fetch_all(pool)
            .await?;
    for event in &mut events {
        event.text = text(&event.kind).to_string();
    }
    Ok(events)
}

/// Which version the server had when it last started. `None` if nobody knows.
pub(crate) async fn last_version(pool: &Tables) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT detail FROM server_events WHERE kind IN ('started', 'updated') ORDER BY id DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await
}

pub(crate) async fn forget_old(pool: &Tables) -> Result<(), sqlx::Error> {
    // The last start stays, as it says which version that was.
    sqlx::query(
        r#"
        DELETE FROM server_events WHERE at < NOW() - make_interval(days => $1) AND id <> (
            SELECT COALESCE(MAX(id), 0) FROM server_events WHERE kind IN ('started', 'updated')
        )
        "#,
    )
    .bind(KEPT_DAYS)
    .execute(pool)
    .await
    .map(drop)
}
