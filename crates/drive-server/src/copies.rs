//! That one server runs: what it says about itself every few seconds, and the lock that keeps a second one on the same
//! database from doing the same work.

use std::{
    sync::LazyLock,
    time::Duration,
};

use sqlx::{postgres::PgConnectOptions, PgConnection};
use tokio::{
    sync::watch,
    task::JoinHandle,
};
use uuid::Uuid;

use crate::{events, usage::VERSION, tables::Tables};

const DUTY_LOCK_KEY: i64 = 0x6f70_7364_6475;
/// How often it looks whether the duty is free, or whether it still has it.
pub const LOOK_EVERY: Duration = Duration::from_secs(5);
/// The server says this often that it is there.
pub(crate) const BEAT_EVERY: Duration = Duration::from_secs(15);

/// How the container is called, or the machine.
static NAME: LazyLock<String> = LazyLock::new(|| {
    let name = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")).unwrap_or_default();
    if name.is_empty() { "server".to_string() } else { name }
});

/// How to reach PostgreSQL. It notices within half a minute when the server is gone, instead of
/// after two hours, and gives back the locks that it had.
pub fn connect_options(url: &str) -> Result<PgConnectOptions, sqlx::Error> {
    Ok(url.parse::<PgConnectOptions>()?.options([
        ("tcp_keepalives_idle", "10"),
        ("tcp_keepalives_interval", "5"),
        ("tcp_keepalives_count", "4"),
    ]))
}

/// The right to do what must happen once, such as backups and the clean-up. There is one server, but during an
/// update or after a mistake a second one may run on the same database for a moment. It can only be sure up to a
/// few seconds ago, so whatever is done with it must also be safe if two do it.
#[derive(Clone)]
pub struct Duty(watch::Receiver<bool>);

impl Duty {
    pub(crate) fn is_on(&self) -> bool {
        *self.0.borrow()
    }

    /// Waits until this server has the duty. `None` when it stops first.
    pub(crate) async fn begin(&mut self, shutdown: &mut watch::Receiver<bool>) -> Option<()> {
        tokio::select! {
            // Whoever looked for it is gone, so nobody will find it any more.
            found = self.0.wait_for(|on| *on) => found.ok().map(drop),
            _ = shutdown.wait_for(|stop| *stop) => None,
        }
    }
}

/// Holds the duty for as long as the server runs: a lock in PostgreSQL, which is free as soon as the server or its
/// connection is gone.
pub fn seek_duty(
    pool: impl Into<Tables>,
    look_every: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> (Duty, JoinHandle<()>) {
    let pool = pool.into();
    let (duty, on) = watch::channel(false);
    let seeking = tokio::spawn(async move {
        let seek = async {
            loop {
                if let Err(err) = hold(&pool, look_every, &duty).await
                    && duty.send_replace(false)
                {
                    tracing::warn!(error = %err, "the work in the background waits for the database");
                }
                tokio::time::sleep(look_every).await;
            }
        };
        tokio::select! {
            () = seek => {}
            _ = shutdown.wait_for(|stop| *stop) => {}
        }
        duty.send_replace(false);
    });
    (Duty(on), seeking)
}

/// Returns once the connection breaks, and the lock with it.
async fn hold(pool: &Tables, look_every: Duration, duty: &watch::Sender<bool>) -> Result<(), sqlx::Error> {
    // Its own connection, closed at the end, so that the lock always goes with it.
    let mut conn = pool.acquire().await?.detach();
    loop {
        let held = *duty.borrow();
        let ask = if held { "SELECT TRUE" } else { "SELECT pg_try_advisory_lock($1)" };
        let asked = sqlx::query_scalar::<_, bool>(ask);
        let asked = if held { asked } else { asked.bind(DUTY_LOCK_KEY) };
        // A database that does not answer may have given the lock to somebody else.
        let has_it = tokio::time::timeout(look_every.max(Duration::from_secs(5)), asked.fetch_one(&mut conn))
            .await
            .map_err(|_| sqlx::Error::PoolTimedOut)??;
        if has_it && !held {
            duty.send_replace(true);
        }
        tokio::time::sleep(look_every).await;
    }
}

/// Says that the server has started. It takes the place of the one before it.
pub(crate) async fn arrive(pool: &Tables, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM server_copies WHERE name = $1 OR seen_at < NOW() - INTERVAL '1 minute'")
        .bind(&*NAME)
        .execute(pool)
        .await?;
    beat(pool, id, false, serde_json::json!({})).await?;
    let version = VERSION.as_deref().unwrap_or_default();
    let before = events::last_version(pool).await?;
    let kind = if before.is_some_and(|before| before != version) { "updated" } else { "started" };
    events::note(pool, kind, version).await
}

/// Says that the server is still there, and how it is doing.
pub(crate) async fn beat(
    pool: &Tables,
    id: Uuid,
    on_duty: bool,
    report: serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO server_copies (id, name, version, on_duty, report) VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (id) DO UPDATE SET seen_at = NOW(), lost = FALSE, on_duty = EXCLUDED.on_duty,
            report = EXCLUDED.report
        "#,
    )
    .bind(id)
    .bind(&*NAME)
    .bind(VERSION.as_deref())
    .bind(on_duty)
    .bind(report)
    .execute(pool)
    .await
    .map(drop)
}

/// Says goodbye.
pub(crate) async fn leave(pool: &Tables, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM server_copies WHERE id = $1").bind(id).execute(pool).await?;
    events::note(pool, "stopped", "").await
}

/// Only one at a time gets past this, until the transaction of `conn` ends.
pub(crate) async fn one_at_a_time(conn: &mut PgConnection, key: i64) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(key).execute(conn).await.map(drop)
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;

    const SOON: Duration = Duration::from_secs(10);
    const QUICK: Duration = Duration::from_millis(50);

    async fn until(duty: &mut Duty, wanted: bool) {
        tokio::time::timeout(SOON, duty.0.wait_for(|on| *on == wanted)).await.expect("in time").unwrap();
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn what_happens_once_is_done_by_one(pool: PgPool) {
        let pool = Tables::from(pool);
        let (stop, stopped) = watch::channel(false);
        let (mut first, task) = seek_duty(pool.clone(), QUICK, stopped);
        until(&mut first, true).await;
        // As during an update: the new one waits until the old one is gone.
        let (stop_second, stopped) = watch::channel(false);
        let (mut second, second_task) = seek_duty(pool.clone(), QUICK, stopped);
        tokio::time::sleep(QUICK * 10).await;
        assert_eq!((first.is_on(), second.is_on()), (true, false));
        stop.send_replace(true);
        task.await.unwrap();
        assert!(!first.is_on());
        until(&mut second, true).await;

        // The database goes away, and comes back.
        sqlx::query(
            "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND granted
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .execute(&pool)
        .await
        .unwrap();
        until(&mut second, false).await;
        until(&mut second, true).await;
        stop_second.send_replace(true);
        second_task.await.unwrap();
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn the_server_writes_down_when_it_starts_and_stops(pool: PgPool) {
        let pool = Tables::from(pool);
        let (before, now) = (Uuid::new_v4(), Uuid::new_v4());
        arrive(&pool, before).await.unwrap();
        // After a power cut, nobody said goodbye.
        arrive(&pool, now).await.unwrap();
        leave(&pool, now).await.unwrap();
        let kinds: Vec<String> =
            sqlx::query_scalar("SELECT kind FROM server_events ORDER BY id").fetch_all(&pool).await.unwrap();
        assert_eq!(kinds, ["started", "started", "stopped"]);
    }
}
