pub mod activity;
pub mod admin_login;
pub mod backup;
pub mod config;
mod data_folder;
pub mod delete_account;
pub mod devices;
pub mod dto;
pub mod error;
pub mod gc;
pub mod history;
pub mod limits;
pub mod live;
pub mod mail;
pub mod people;
mod photo_previews;
pub mod photo_search;
pub mod recovery;
pub mod requests;
pub mod routes;
pub mod shares;
pub mod storage;
pub mod two_step;
pub mod upgrade;
pub mod usage;
pub mod warnings;

use sqlx::PgPool;

pub use config::Config;
pub use gc::{run_gc, run_gc_once, spawn_gc_worker, GcStats, GC_LOCK_KEY};
pub use history::{
    NEVER_EXPIRES_AT, RETENTION_DAYS, TRASH_RETENTION_DAYS, VERSION_RETENTION_DAYS,
};
pub use people::{build_server, People};
pub use routes::{build_router, build_router_with, Access, AppState};
pub use storage::BlobStore;
pub use warnings::note_update;

/// Notes whose files are in the folder of `blobs`, unless that is known already. Until it is, nothing there is
/// cleaned up.
pub async fn settle_data_folder(pool: &PgPool, blobs: &BlobStore) {
    if let Err(err) = data_folder::is_ours(pool, blobs.blobs_dir()).await {
        tracing::error!(error = %err, "could not tell whose files are in the data folder");
    }
}

/// Run embedded PostgreSQL migrations from `crates/drive-server/migrations/`.
pub async fn run_migrations(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    migrator().run(pool).await
}

pub(crate) fn migrator() -> sqlx::migrate::Migrator {
    sqlx::migrate!("./migrations")
}
