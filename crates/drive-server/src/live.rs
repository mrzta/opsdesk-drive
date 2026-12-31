//! Tells waiting devices about changes as soon as they are committed.
//!
//! One PostgreSQL connection for each copy of the server listens for the changes in all drives. Every
//! transaction that adds to `sync_events` sends a notification that names the drive's schema (see
//! `history::lock_events`), which arrives only if it commits, and at every copy.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Once, OnceLock},
    time::Duration,
};

use axum::{
    extract::{Query, State},
    routing::get,
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Notify, Semaphore};

use crate::{error::AppError, routes::AppState, tables::Tables};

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
    following: Once,
    /// Rung when this drive has changed.
    bell: Arc<Notify>,
    hub: Arc<Hub>,
}

/// The one connection that listens, and whom to tell what it hears.
struct Hub {
    main: OnceLock<Tables>,
    listening: Once,
    /// Goes up with each new connection. 0 while there is none.
    connection: watch::Sender<u64>,
    /// By the name of the schema.
    bells: Mutex<HashMap<String, Arc<Notify>>>,
}

/// Shared by everyone waiting for changes in one drive.
#[derive(Clone)]
pub struct Live(Arc<Inner>);

impl Default for Live {
    fn default() -> Self {
        Self::with(Arc::new(Hub {
            main: OnceLock::new(),
            listening: Once::new(),
            connection: watch::Sender::new(0),
            bells: Mutex::default(),
        }))
    }
}

impl Live {
    fn with(hub: Arc<Hub>) -> Self {
        Self(Arc::new(Inner {
            status: watch::Sender::new(Status::default()),
            waiters: Semaphore::new(MAX_WAITERS),
            following: Once::new(),
            bell: Arc::default(),
            hub,
        }))
    }

    /// For another drive on the same server. The connection that listens is one to the database of `main`,
    /// which stays when that drive is gone.
    pub(crate) fn for_another_drive(&self, main: &Tables) -> Self {
        self.0.hub.main.get_or_init(|| main.clone());
        Self::with(self.0.hub.clone())
    }

    /// Answer everyone waiting now, so that they do not hold up a shutdown.
    pub fn stop(&self) {
        self.0.status.send_modify(|status| status.stopped = true);
    }

    /// How many devices are waiting right now.
    pub(crate) fn waiting(&self) -> usize {
        MAX_WAITERS - self.0.waiters.available_permits()
    }

    /// Start listening when first needed, so that a server nobody waits on keeps its connection.
    fn listen(&self, tables: &Tables) {
        let hub = &self.0.hub;
        hub.listening.call_once(|| {
            let main = hub.main.get_or_init(|| tables.clone()).clone();
            tokio::spawn(listen(main, hub.clone()));
        });
        self.0.following.call_once(|| {
            tokio::spawn(follow(tables.clone(), self.0.clone()));
        });
    }
}

async fn listen(main: Tables, hub: Arc<Hub>) {
    let mut connections = 0;
    while !main.is_closed() {
        connections += 1;
        if let Err(err) = hear(&main, &hub, connections).await
            && !main.is_closed()
        {
            tracing::warn!(error = %err, "lost the connection that listens for changes");
        }
        hub.connection.send_replace(0);
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

async fn hear(main: &Tables, hub: &Hub, connection: u64) -> Result<(), sqlx::Error> {
    let mut listener = main.listener().await?;
    listener.listen(CHANNEL).await?;
    hub.connection.send_replace(connection);
    // `None` when the connection broke, when notifications may have been missed.
    while let Some(heard) = listener.try_recv().await? {
        let bells = hub.bells.lock().unwrap();
        match bells.get(heard.payload()) {
            Some(bell) => bell.notify_one(),
            // From a server that did not say yet which drive it was.
            None if heard.payload().is_empty() => bells.values().for_each(|bell| bell.notify_one()),
            // Nobody here waits for that one.
            None => {}
        }
    }
    Ok(())
}

/// Keeps the status of one drive up to date, from the first time that somebody waits for it.
async fn follow(tables: Tables, live: Arc<Inner>) {
    let mut connection = live.hub.connection.subscribe();
    let mut name = None;
    let latest = async {
        while !tables.is_closed() {
            // Read only once listening, so that no change can fall between the two.
            let latest = if *connection.borrow_and_update() == 0 {
                Ok(None)
            } else {
                read_latest(&tables, &live, &mut name).await.map(Some)
            };
            let failed = latest.is_err();
            live.status.send_modify(|status| status.latest = latest.unwrap_or_default());
            tokio::select! {
                () = live.bell.notified() => {}
                _ = connection.changed() => {}
                () = tokio::time::sleep(RECONNECT_DELAY), if failed => {}
            }
        }
    };
    let mut status = live.status.subscribe();
    tokio::select! {
        () = latest => {}
        _ = status.wait_for(|status| status.stopped) => {}
        () = tables.closed() => {}
    }
    live.status.send_modify(|status| status.latest = None);
    if let Some(name) = name {
        live.hub.bells.lock().unwrap().retain(|other, bell| *other != name || !Arc::ptr_eq(bell, &live.bell));
    }
}

async fn read_latest(tables: &Tables, live: &Inner, name: &mut Option<String>) -> Result<i64, sqlx::Error> {
    if name.is_none() {
        let schema: String =
            sqlx::query_scalar("SELECT COALESCE(current_schema()::TEXT, '')").fetch_one(tables).await?;
        live.hub.bells.lock().unwrap().insert(schema.clone(), live.bell.clone());
        *name = Some(schema);
    }
    crate::history::latest_change(tables).await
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
                .unwrap()
                .into(),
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
