//! Tells waiting devices about changes as soon as they are committed.
//!
//! One PostgreSQL connection listens for all of them. Every transaction that adds to `sync_events`
//! sends a notification (see `history::lock_events`), which arrives only if it commits.

use std::{
    sync::{Arc, Once},
    time::Duration,
};

use axum::{
    extract::{Query, State},
    routing::get,
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};
use sqlx::{postgres::PgListener, PgPool};
use tokio::sync::{watch, Semaphore};

use crate::{error::AppError, routes::AppState};

/// The PostgreSQL channel that says `sync_events` has grown.
pub(crate) const CHANNEL: &str = "opsdesk_sync";

/// Short enough that proxies and clients do not give up on a quiet request first.
const WAIT: Duration = Duration::from_secs(25);
/// Each waiter holds a connection open, so there is a limit. Those over it fall back to polling.
const MAX_WAITERS: usize = 256;
const RECONNECT_DELAY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Default)]
struct Status {
    /// The newest change. `None` while not listening, when it could be out of date.
    latest: Option<i64>,
    stopped: bool,
}

struct Inner {
    status: watch::Sender<Status>,
    waiters: Semaphore,
    listening: Once,
}

/// Shared by everyone waiting for changes on one server.
#[derive(Clone)]
pub struct Live(Arc<Inner>);

impl Default for Live {
    fn default() -> Self {
        Self(Arc::new(Inner {
            status: watch::Sender::new(Status::default()),
            waiters: Semaphore::new(MAX_WAITERS),
            listening: Once::new(),
        }))
    }
}

impl Live {
    /// Answer everyone waiting now, so that they do not hold up a shutdown.
    pub fn stop(&self) {
        self.0.status.send_modify(|status| status.stopped = true);
    }

    /// Start listening when first needed, so that a server nobody waits on keeps its connection.
    fn listen(&self, pool: &PgPool) {
        self.0.listening.call_once(|| {
            tokio::spawn(listen(pool.clone(), self.0.status.clone()));
        });
    }
}

async fn listen(pool: PgPool, status: watch::Sender<Status>) {
    while !pool.is_closed() {
        if let Err(err) = follow(&pool, &status).await
            && !pool.is_closed()
        {
            tracing::warn!(error = %err, "lost the connection that listens for changes");
        }
        status.send_modify(|status| status.latest = None);
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

async fn follow(pool: &PgPool, status: &watch::Sender<Status>) -> Result<(), sqlx::Error> {
    let mut listener = PgListener::connect_with(pool).await?;
    listener.listen(CHANNEL).await?;
    loop {
        // Read only once listening, so that no change can fall between the two.
        let latest: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq_id), 0) FROM sync_events")
            .fetch_one(pool)
            .await?;
        status.send_modify(|status| status.latest = Some(latest));
        // Also returns after reconnecting, when notifications may have been missed. Either way,
        // read again.
        listener.try_recv().await?;
    }
}

/// The route, to be put behind the same authentication as the rest of the API.
pub(crate) fn routes(live: Live) -> Router<AppState> {
    Router::new()
        .route("/api/v1/sync/wait", get(wait))
        .layer(Extension(live))
}

#[derive(Deserialize)]
struct WaitQuery {
    since: Option<i64>,
}

#[derive(Serialize)]
struct WaitResponse {
    latest_seq: i64,
}

/// `GET /api/v1/sync/wait?since=<seq_id>` — answer with `latest_seq` as soon as it is greater than
/// `since`, or after 25 seconds. Returns `503` if this server cannot tell right now, and the client
/// should poll `sync/changes` instead.
async fn wait(
    State(state): State<AppState>,
    Extension(live): Extension<Live>,
    Query(query): Query<WaitQuery>,
) -> Result<Json<WaitResponse>, AppError> {
    let _place = live.0.waiters.try_acquire().map_err(|_| {
        AppError::ServiceUnavailable("too many devices are waiting for changes".to_string())
    })?;
    live.listen(&state.pool);

    let since = query.since.unwrap_or(0);
    let mut status = live.0.status.subscribe();
    // Running out of time is an ordinary answer, so the result does not matter.
    let _ = tokio::time::timeout(
        WAIT,
        status.wait_for(|s| s.stopped || s.latest.is_some_and(|latest| latest > since)),
    )
    .await;
    let now = *status.borrow();
    match now.latest {
        Some(latest_seq) if !now.stopped => Ok(Json(WaitResponse { latest_seq })),
        _ => Err(AppError::ServiceUnavailable(
            "cannot wait for changes right now".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use axum::{http::StatusCode, response::IntoResponse};
    use sqlx::postgres::PgPoolOptions;

    use super::*;

    #[tokio::test]
    async fn only_so_many_may_wait() {
        let live = Live::default();
        let _taken = live.0.waiters.try_acquire_many(MAX_WAITERS as u32).unwrap();
        // Never connected to: a request over the limit is turned away before that.
        let state = AppState {
            pool: PgPoolOptions::new()
                .connect_lazy("postgres://nobody@127.0.0.1:1/none")
                .unwrap(),
            blobs: crate::BlobStore::new(std::env::temp_dir(), 1),
            api_token: String::new(),
        };
        let refused = wait(
            State(state),
            Extension(live.clone()),
            Query(WaitQuery { since: None }),
        )
        .await;
        let Err(err) = refused else {
            panic!("let in over the limit");
        };
        assert_eq!(err.into_response().status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
