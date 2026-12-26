pub mod activity;
pub mod config;
pub mod devices;
pub mod dto;
pub mod error;
pub mod gc;
pub mod history;
pub mod invites;
pub mod limits;
pub mod live;
pub mod people;
pub mod quota;
pub mod recovery;
pub mod requests;
pub mod routes;
pub mod shares;
pub mod storage;
pub mod two_step;
pub mod upgrade;
pub mod usage;

use sqlx::PgPool;

pub use config::{Config, RegistrationMode, SignupMode};
pub use gc::{run_gc_once, spawn_gc_worker, GcStats, GC_LOCK_KEY};
pub use history::{
    NEVER_EXPIRES_AT, RETENTION_DAYS, TRASH_RETENTION_DAYS, VERSION_RETENTION_DAYS,
};
pub use routes::{build_router, build_router_with, Access, AppState};
pub use storage::BlobStore;

/// Run embedded PostgreSQL migrations from `crates/drive-server/migrations/`.
pub async fn run_migrations(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}
