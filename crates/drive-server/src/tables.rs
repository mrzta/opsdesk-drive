//! The tables of one drive.
//!
//! Every drive has a PostgreSQL schema of its own. The admin's drive has its own connections too. Those of
//! everybody else share a few, however many people there are, and a connection is told whose tables it is
//! for each time somebody gets it. While nobody has it, it sees no tables at all. So a mistake here could
//! make something fail, but not show somebody a drive that is not theirs.

use std::{sync::Arc, time::Duration};

use futures_util::{
    future::BoxFuture,
    stream::{self, BoxStream},
    StreamExt, TryStreamExt,
};
use sqlx::{
    pool::PoolConnection,
    postgres::{PgListener, PgPoolOptions, PgQueryResult, PgRow, PgStatement, PgTypeInfo},
    Describe, Either, Error, Execute, Executor, PgPool, Postgres, SqlStr, Transaction,
};

use crate::machine;

/// There is no schema of this name.
const NOBODY: &str = "nobody";

/// How long to wait for a connection. When the database moves to another machine, a try to connect may still go
/// to the old one, and it takes a new try to get to the new one.
pub const PATIENCE: Duration = Duration::from_secs(8);

/// What the drives of everybody but the admin have their connections from.
#[derive(Debug, Clone)]
pub(crate) struct Shared(PgPool);

impl Shared {
    /// To the same database as `main`. One would do, as nobody waits for a second one while they have one.
    /// PostgreSQL allows a hundred by default, for all copies of the server.
    pub(crate) fn beside(main: &Tables) -> Self {
        Self::with(main, machine::connections())
    }

    fn with(main: &Tables, connections: u32) -> Self {
        let place = (*main.pool.connect_options()).clone().options([("search_path", NOBODY)]);
        Self(
            PgPoolOptions::new()
                .max_connections(connections)
                .acquire_timeout(PATIENCE)
                .idle_timeout(Duration::from_secs(5 * 60))
                .after_release(|conn, _| {
                    // Back to seeing nothing. One where that fails is closed.
                    Box::pin(async move { conn.execute("RESET search_path").await.map(|_| true) })
                })
                .connect_lazy_with(place),
        )
    }

    pub(crate) fn tables(&self, schema: &str) -> Tables {
        Tables { pool: self.0.clone(), schema: Some(schema.into()) }
    }

    /// Open connections.
    pub(crate) fn size(&self) -> u32 {
        self.0.size()
    }

    pub(crate) async fn close(&self) {
        self.0.close().await;
    }
}

/// The tables of one drive, and nobody else's. Used like a [`PgPool`].
#[derive(Debug, Clone)]
pub struct Tables {
    pool: PgPool,
    /// `None` for connections that see nothing else anyway, as those of the admin.
    schema: Option<Arc<str>>,
}

impl From<PgPool> for Tables {
    fn from(pool: PgPool) -> Self {
        Self { pool, schema: None }
    }
}

impl From<&PgPool> for Tables {
    fn from(pool: &PgPool) -> Self {
        pool.clone().into()
    }
}

impl From<&Tables> for Tables {
    fn from(tables: &Tables) -> Self {
        tables.clone()
    }
}

impl Tables {
    pub async fn acquire(&self) -> Result<PoolConnection<Postgres>, Error> {
        let mut conn = self.pool.acquire().await?;
        if let Some(schema) = &self.schema {
            sqlx::query("SELECT set_config('search_path', $1, FALSE)")
                .bind(&**schema)
                .execute(&mut *conn)
                .await?;
        }
        Ok(conn)
    }

    pub async fn begin(&self) -> Result<Transaction<'static, Postgres>, Error> {
        Transaction::begin(self.acquire().await?, None).await
    }

    /// Hears what is sent to a channel, whatever drive it is about.
    pub(crate) async fn listener(&self) -> Result<PgListener, Error> {
        PgListener::connect_with(&self.pool).await
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.pool.is_closed()
    }

    pub(crate) async fn closed(&self) {
        self.pool.close_event().await;
    }

    /// Open connections, including those that this drive shares with others.
    pub(crate) fn connections(&self) -> u32 {
        self.pool.size()
    }
}

/// Runs one statement on a connection of its own, as a [`PgPool`] does.
impl<'p> Executor<'p> for &Tables {
    type Database = Postgres;

    fn fetch_many<'e, 'q: 'e, E>(self, query: E) -> BoxStream<'e, Result<Either<PgQueryResult, PgRow>, Error>>
    where
        E: 'q + Execute<'q, Postgres>,
    {
        let tables = self.clone();
        let all = async move {
            let mut conn = tables.acquire().await?;
            let all: Vec<_> = conn.fetch_many(query).try_collect().await?;
            Ok::<_, Error>(stream::iter(all).map(Ok))
        };
        stream::once(all).try_flatten().boxed()
    }

    fn fetch_optional<'e, 'q: 'e, E>(self, query: E) -> BoxFuture<'e, Result<Option<PgRow>, Error>>
    where
        E: 'q + Execute<'q, Postgres>,
    {
        let tables = self.clone();
        Box::pin(async move { tables.acquire().await?.fetch_optional(query).await })
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        parameters: &'e [PgTypeInfo],
    ) -> BoxFuture<'e, Result<PgStatement, Error>>
    where
        'p: 'e,
    {
        let tables = self.clone();
        Box::pin(async move { tables.acquire().await?.prepare_with(sql, parameters).await })
    }

    fn describe<'e>(self, sql: SqlStr) -> BoxFuture<'e, Result<Describe<Postgres>, Error>>
    where
        'p: 'e,
    {
        let tables = self.clone();
        Box::pin(async move { tables.acquire().await?.describe(sql).await })
    }
}

#[cfg(test)]
mod tests {
    use futures_util::future::join_all;

    use super::*;

    async fn note(tables: &Tables) -> Result<String, Error> {
        sqlx::query_scalar("SELECT note FROM notes").fetch_one(tables).await
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn nobody_sees_the_tables_of_somebody_else(pool: PgPool) {
        for schema in ["public", "a", "b", "c"] {
            let text = format!(
                "CREATE SCHEMA IF NOT EXISTS {schema};
                 CREATE TABLE {schema}.notes AS SELECT 'of {schema}'::TEXT AS note"
            );
            sqlx::raw_sql(sqlx::AssertSqlSafe(text)).execute(&pool).await.unwrap();
        }
        let main = Tables::from(&pool);
        // Fewer connections than drives, so that each one is handed around.
        let shared = Shared::with(&main, 2);
        let (names, drives) = (["a", "b", "c"], ["a", "b", "c"].map(|name| shared.tables(name)));
        let looks = (0..300).map(|n| {
            let (name, drive) = (names[n % 3], &drives[n % 3]);
            async move {
                match n % 4 {
                    0 => assert_eq!(note(drive).await.unwrap(), format!("of {name}")),
                    1 => {
                        let mut tx = drive.begin().await.unwrap();
                        let seen: Vec<String> =
                            sqlx::query_scalar("SELECT note FROM notes").fetch_all(&mut *tx).await.unwrap();
                        assert_eq!(seen, [format!("of {name}")]);
                        // Half of them are broken off.
                        if n % 8 == 1 {
                            tx.commit().await.unwrap();
                        }
                    }
                    2 => {
                        let mut conn = drive.acquire().await.unwrap();
                        assert_eq!(
                            sqlx::query_scalar::<_, String>("SELECT note FROM notes").fetch_one(&mut *conn).await.unwrap(),
                            format!("of {name}")
                        );
                        sqlx::query("SELECT nonsense").execute(&mut *conn).await.unwrap_err();
                    }
                    // Given up in the middle.
                    _ => drop(tokio::time::timeout(Duration::from_micros(n as u64 * 3), note(drive)).await),
                }
            }
        });
        join_all(looks).await;
        assert_eq!(note(&main).await.unwrap(), "of public");
        assert!(shared.size() <= 2);

        // One that nobody told whose it is sees nothing.
        for _ in 0..5 {
            let mut conn = shared.0.acquire().await.unwrap();
            let seen = sqlx::query_scalar::<_, String>("SELECT note FROM notes").fetch_one(&mut *conn).await;
            assert!(seen.is_err(), "{seen:?}");
        }
        assert!(note(&shared.tables("d")).await.is_err());
        shared.close().await;
    }
}
