pub mod config;
pub mod dto;
pub mod error;
pub mod gc;
pub mod routes;
pub mod storage;

use sqlx::PgPool;

pub use config::Config;
pub use gc::{run_gc_once, spawn_gc_worker, sweep_blobs_dir, GcStats};
pub use routes::{build_router, AppState};
pub use storage::BlobStore;

/// Run embedded PostgreSQL migrations from `crates/drive-server/migrations/`.
pub async fn run_migrations(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}
