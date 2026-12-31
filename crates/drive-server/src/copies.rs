//! Copies of the server that run side by side, on one database and one store of files.
//!
//! Each of them answers everybody, and keeps nothing to itself that another would have to know. What must
//! happen once, such as backups and the clean-up, is the duty of one of them. That is the one that holds a
//! lock in PostgreSQL. When it stops or breaks, the lock is free, and another copy takes over. One on a
//! weaker machine hands it over as soon as a stronger one is there and no work is going on.

use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use sqlx::{postgres::PgConnectOptions, Connection, PgConnection};
use tokio::{
    sync::{watch, OwnedRwLockReadGuard, RwLock},
    task::JoinHandle,
};
use uuid::Uuid;

use crate::{events, usage::VERSION, tables::Tables};

const DUTY_LOCK_KEY: i64 = 0x6f70_7364_6475;
/// How often a copy looks whether the duty is free, and the one that has it, whether it still does.
pub const LOOK_EVERY: Duration = Duration::from_secs(5);
/// A copy says this often that it is there.
pub(crate) const BEAT_EVERY: Duration = Duration::from_secs(15);
/// One that has not been heard of for this long is lost.
pub(crate) const LOST_AFTER: Duration = Duration::from_secs(60);
const FORGET_AFTER: Duration = Duration::from_secs(60 * 60);

/// How a container or a pod is called, or the machine.
static NAME: LazyLock<String> = LazyLock::new(|| {
    let name = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")).unwrap_or_default();
    if name.is_empty() { "server".to_string() } else { name }
});

/// How to reach PostgreSQL. It notices within half a minute when the machine of a copy is gone, instead of
/// after two hours, and gives back the locks that the copy had.
pub fn connect_options(url: &str) -> Result<PgConnectOptions, sqlx::Error> {
    Ok(url.parse::<PgConnectOptions>()?.options([
        ("tcp_keepalives_idle", "10"),
        ("tcp_keepalives_interval", "5"),
        ("tcp_keepalives_count", "4"),
    ]))
}

/// Whether this copy has the duty. It can only be sure up to a few seconds ago, so whatever is done on duty
/// must also be safe if two do it.
#[derive(Clone)]
pub struct Duty {
    on: watch::Receiver<bool>,
    at_work: Arc<RwLock<()>>,
}

impl Duty {
    pub(crate) fn is_on(&self) -> bool {
        *self.on.borrow()
    }

    /// Waits until this copy has the duty, and keeps it for as long as the caller has what this returns.
    /// `None` when the server stops first.
    pub(crate) async fn begin(&mut self, shutdown: &mut watch::Receiver<bool>) -> Option<OwnedRwLockReadGuard<()>> {
        loop {
            tokio::select! {
                // Whoever looked for it is gone, so nobody will find it any more.
                found = self.on.wait_for(|on| *on) => drop(found.ok()?),
                _ = shutdown.wait_for(|stop| *stop) => return None,
            }
            let at_work = self.at_work.clone().read_owned().await;
            // It may have been handed over just before.
            if self.is_on() {
                return Some(at_work);
            }
        }
    }
}

/// Tries to get the duty for the copy `id`, for as long as the server runs.
pub fn seek_duty(
    pool: impl Into<Tables>,
    id: Uuid,
    look_every: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> (Duty, JoinHandle<()>) {
    let pool = pool.into();
    let (duty, on) = watch::channel(false);
    let at_work = Arc::new(RwLock::new(()));
    let seeker = Seeker { pool, id, look_every, duty, at_work: at_work.clone() };
    let seeking = tokio::spawn(async move {
        tokio::select! {
            () = seeker.seek() => {}
            _ = shutdown.wait_for(|stop| *stop) => {}
        }
        seeker.duty.send_replace(false);
    });
    (Duty { on, at_work }, seeking)
}

struct Seeker {
    pool: Tables,
    id: Uuid,
    look_every: Duration,
    duty: watch::Sender<bool>,
    at_work: Arc<RwLock<()>>,
}

impl Seeker {
    async fn seek(&self) {
        loop {
            match self.hold().await {
                Ok(()) => tracing::info!("a stronger copy of the server does the work in the background from now on"),
                Err(err) if self.duty.send_replace(false) => {
                    tracing::warn!(error = %err, "another copy of the server may do the work in the background now");
                }
                Err(_) => {}
            }
            tokio::time::sleep(self.look_every).await;
        }
    }

    /// Returns once the duty was handed over.
    async fn hold(&self) -> Result<(), sqlx::Error> {
        // Its own connection, closed at the end, so that the lock always goes with it.
        let mut conn = self.pool.acquire().await?.detach();
        loop {
            let held = *self.duty.borrow();
            // A database that does not answer may have given the lock to somebody else.
            let longest = self.look_every.max(Duration::from_secs(5));
            let (stronger, has_it) = tokio::time::timeout(longest, self.look(&mut conn, held))
                .await
                .map_err(|_| sqlx::Error::PoolTimedOut)??;
            if has_it && !held {
                tracing::info!("this copy of the server does the work in the background");
                self.duty.send_replace(true);
            }
            if has_it && stronger
                // Not in the middle of something.
                && let Ok(_nothing_going_on) = self.at_work.try_write()
            {
                self.duty.send_replace(false);
                conn.close().await?;
                return Ok(());
            }
            tokio::time::sleep(self.look_every).await;
        }
    }

    /// Whether there is a copy on a stronger machine, and whether this one has the duty after all.
    async fn look(&self, conn: &mut PgConnection, held: bool) -> Result<(bool, bool), sqlx::Error> {
        let stronger: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1 FROM server_copies me JOIN server_copies other ON other.rank > me.rank
                WHERE me.id = $1 AND NOT other.lost AND other.seen_at > NOW() - make_interval(secs => $2)
            )
            "#,
        )
        .bind(self.id)
        .bind(LOST_AFTER.as_secs_f64())
        .fetch_one(&mut *conn)
        .await?;
        if held || stronger {
            return Ok((stronger, held));
        }
        let free = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)").bind(DUTY_LOCK_KEY).fetch_one(conn).await?;
        Ok((stronger, free))
    }
}

/// Says that this copy has started. It takes the place of the one before it in the same container, which
/// cannot be running any more. Without containers, one that is says so again a few seconds later.
pub(crate) async fn arrive(pool: &Tables, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM server_copies WHERE name = $1").bind(&*NAME).execute(pool).await?;
    beat(pool, id, false, None, serde_json::json!({})).await?;
    let version = VERSION.as_deref().unwrap_or_default();
    let before = events::last_version(pool).await?;
    let kind = if before.is_some_and(|before| before != version) { "updated" } else { "started" };
    events::note(pool, kind, version).await
}

/// Says that this copy is still there, and how it is doing.
pub(crate) async fn beat(
    pool: &Tables,
    id: Uuid,
    on_duty: bool,
    rank: Option<i16>,
    report: serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO server_copies (id, name, version, on_duty, rank, report) VALUES ($1, $2, $3, $4, $5, $6)
        ON CONFLICT (id) DO UPDATE SET seen_at = NOW(), lost = FALSE, on_duty = EXCLUDED.on_duty,
            rank = EXCLUDED.rank, report = EXCLUDED.report
        "#,
    )
    .bind(id)
    .bind(&*NAME)
    .bind(VERSION.as_deref())
    .bind(on_duty)
    .bind(rank)
    .bind(report)
    .execute(pool)
    .await
    .map(drop)
}

/// Says that this copy has the duty now. That is only news if another one had it and did not say goodbye.
pub(crate) async fn take_over(pool: &Tables, id: Uuid) -> Result<(), sqlx::Error> {
    let others = sqlx::query("UPDATE server_copies SET on_duty = FALSE WHERE on_duty AND id <> $1")
        .bind(id)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE server_copies SET on_duty = TRUE WHERE id = $1").bind(id).execute(pool).await?;
    if others.rows_affected() > 0 {
        events::note(pool, "duty_moved", "").await?;
    }
    Ok(())
}

/// Says goodbye, so that nobody looks for this copy.
pub(crate) async fn leave(pool: &Tables, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM server_copies WHERE id = $1").bind(id).execute(pool).await?;
    events::note(pool, "stopped", "").await
}

/// Notes which copies have not been heard of any more, and forgets them after a while.
pub(crate) async fn miss_others(pool: &Tables) -> Result<(), sqlx::Error> {
    let lost: Vec<String> = sqlx::query_scalar(
        r#"
        UPDATE server_copies SET lost = TRUE, on_duty = FALSE
        WHERE NOT lost AND seen_at < NOW() - make_interval(secs => $1) RETURNING name
        "#,
    )
    .bind(LOST_AFTER.as_secs_f64())
    .fetch_all(pool)
    .await?;
    for name in lost {
        events::note(pool, "copy_lost", &name).await?;
    }
    sqlx::query("DELETE FROM server_copies WHERE lost AND seen_at < NOW() - make_interval(secs => $1)")
        .bind(FORGET_AFTER.as_secs_f64())
        .execute(pool)
        .await
        .map(drop)
}

/// Only one copy at a time gets past this, until the transaction of `conn` ends.
pub(crate) async fn one_at_a_time(conn: &mut PgConnection, key: i64) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(key).execute(conn).await.map(drop)
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;

    const SOON: Duration = Duration::from_secs(10);
    const QUICK: Duration = Duration::from_millis(50);

    struct Running {
        id: Uuid,
        stop: watch::Sender<bool>,
        duty: Duty,
        task: JoinHandle<()>,
    }

    fn run(pool: &Tables) -> Running {
        let (stop, stopped) = watch::channel(false);
        let id = Uuid::new_v4();
        let (duty, task) = seek_duty(pool, id, QUICK, stopped);
        Running { id, stop, duty, task }
    }

    /// The one of them that has the duty, once it is exactly one.
    async fn one_on_duty(copies: &[Running]) -> usize {
        let found = async {
            loop {
                let on: Vec<usize> = (0..copies.len()).filter(|n| copies[*n].duty.is_on()).collect();
                if let [one] = on[..] {
                    return one;
                }
                tokio::time::sleep(QUICK).await;
            }
        };
        tokio::time::timeout(SOON, found).await.expect("one with the duty")
    }

    async fn stop(copy: Running) {
        copy.stop.send_replace(true);
        copy.task.await.unwrap();
        assert!(!copy.duty.is_on());
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn one_copy_has_the_duty_and_another_takes_over(pool: PgPool) {
        let pool = Tables::from(pool);
        let mut copies: Vec<_> = (0..3).map(|_| run(&pool)).collect();
        let first = one_on_duty(&copies).await;
        tokio::time::sleep(QUICK * 10).await;
        assert_eq!(one_on_duty(&copies).await, first, "it stays with the one that has it");

        // The connection breaks, as when the machine is gone. Any of them may get it, but only one.
        sqlx::query(
            "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND granted
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .execute(&pool)
        .await
        .unwrap();
        copies[first].duty.on.wait_for(|on| !*on).await.unwrap();
        let second = one_on_duty(&copies).await;
        stop(copies.remove(second)).await;
        one_on_duty(&copies).await;
        for copy in copies {
            stop(copy).await;
        }
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn the_duty_goes_to_the_strongest_but_not_in_the_middle_of_something(pool: PgPool) {
        let pool = Tables::from(pool);
        let there = async |copy: &Running, rank| {
            beat(&pool, copy.id, copy.duty.is_on(), Some(rank), serde_json::json!({})).await.unwrap();
        };
        let mut copies = vec![run(&pool)];
        there(&copies[0], 1).await;
        one_on_duty(&copies).await;
        let (_stop, mut stopped) = watch::channel(false);
        let mut weak = copies[0].duty.clone();
        let work = weak.begin(&mut stopped).await.unwrap();

        copies.push(run(&pool));
        there(&copies[1], 22).await;
        tokio::time::sleep(QUICK * 10).await;
        assert_eq!(one_on_duty(&copies).await, 0, "it finishes what it has begun");
        drop(work);
        let handed_over = async {
            while !copies[1].duty.is_on() {
                tokio::time::sleep(QUICK).await;
            }
        };
        tokio::time::timeout(SOON, handed_over).await.expect("the stronger one has it");
        tokio::time::sleep(QUICK * 10).await;
        assert_eq!(one_on_duty(&copies).await, 1);
        // The weaker one waits for its turn again.
        assert!(tokio::time::timeout(QUICK * 5, weak.begin(&mut stopped)).await.is_err());

        // One that is just as strong changes nothing, and without the strong one the weak one has to do.
        copies.push(run(&pool));
        there(&copies[2], 22).await;
        tokio::time::sleep(QUICK * 10).await;
        assert_eq!(one_on_duty(&copies).await, 1);
        for _ in 0..2 {
            let gone = copies.remove(1);
            let id = gone.id;
            stop(gone).await;
            leave(&pool, id).await.unwrap();
        }
        assert_eq!(one_on_duty(&copies).await, 0);
        stop(copies.remove(0)).await;
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn a_copy_that_is_gone_is_noticed_once(pool: PgPool) {
        let pool = Tables::from(pool);
        let kinds = async || {
            let all: Vec<String> =
                sqlx::query_scalar("SELECT kind FROM server_events ORDER BY id").fetch_all(&pool).await.unwrap();
            all
        };
        let quiet = async |id: Uuid, name: &str, seconds: f64| {
            sqlx::query("UPDATE server_copies SET name = $2, seen_at = NOW() - make_interval(secs => $3) WHERE id = $1")
                .bind(id).bind(name).bind(seconds).execute(&pool).await.unwrap();
        };
        let left = async || {
            let all: Vec<bool> =
                sqlx::query_scalar("SELECT lost FROM server_copies ORDER BY name").fetch_all(&pool).await.unwrap();
            all
        };
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        arrive(&pool, a).await.unwrap();
        quiet(a, "a", 0.0).await;
        arrive(&pool, b).await.unwrap();
        quiet(b, "b", 61.0).await;
        miss_others(&pool).await.unwrap();
        miss_others(&pool).await.unwrap();
        assert_eq!(kinds().await, ["started", "started", "copy_lost"]);
        assert_eq!(left().await, [false, true]);

        // It was only slow.
        beat(&pool, b, false, None, serde_json::json!({})).await.unwrap();
        assert_eq!(left().await, [false, false]);

        // The same one, started again after a power cut, takes the place of the old one.
        quiet(b, &NAME, 50.0).await;
        let again = Uuid::new_v4();
        arrive(&pool, again).await.unwrap();
        miss_others(&pool).await.unwrap();
        assert_eq!((kinds().await.len(), left().await), (4, vec![false, false]));

        quiet(a, "a", 3700.0).await;
        miss_others(&pool).await.unwrap();
        assert_eq!(left().await, [false]);
        leave(&pool, again).await.unwrap();
        assert_eq!(kinds().await[4..], ["copy_lost", "stopped"]);
    }
}
