pub mod activity;
pub mod admin_login;
pub mod backup;
mod backup_place;
pub mod commands;
pub mod config;
pub mod copies;
mod data_folder;
pub mod delete_account;
mod device_links;
pub mod devices;
pub mod dto;
pub mod error;
mod events;
pub mod gc;
mod health;
pub mod history;
pub mod limits;
pub mod live;
pub mod lost;
pub mod machine;
pub mod mail;
pub mod people;
mod photo_previews;
pub mod photo_search;
mod pieces;
pub mod recovery;
pub mod requests;
pub mod routes;
pub mod s3;
mod share_existing;
mod shared_folders;
pub mod shares;
pub mod storage;
pub mod store;
pub mod tables;
pub mod two_step;
pub mod upgrade;
pub mod usage;
pub mod warnings;
mod web;


pub use config::Config;
pub use gc::{delete_leftovers, run_gc, run_gc_once, GcStats, GC_LOCK_KEY};
pub use history::{
    NEVER_EXPIRES_AT, RETENTION_DAYS, TRASH_RETENTION_DAYS, VERSION_RETENTION_DAYS,
};
pub use people::{build_server, build_server_with, People};
pub use routes::{build_router, build_router_with, Access, AppState};
pub use s3::S3Settings;
pub use storage::BlobStore;
pub use tables::Tables;
pub use warnings::note_update;

/// Notes whose files are in the folder of `blobs`, unless that is known already. Until it is, nothing there is
/// cleaned up.
pub async fn settle_data_folder(tables: impl Into<Tables>, blobs: &BlobStore) {
    if blobs.s3().is_some() {
        return;
    }
    if let Err(err) = data_folder::is_ours(&tables.into(), blobs.dir()).await {
        tracing::error!(error = %err, "could not tell whose files are in the data folder");
    }
}

/// Run embedded PostgreSQL migrations from `crates/drive-server/migrations/`.
///
/// Tables that a newer version has changed already are fine. While several copies are updated one after the
/// other, or after a step back, an older one has to work with them. So a release only ever adds to the tables,
/// and what is not needed any more goes with a later one.
pub async fn run_migrations(tables: impl Into<Tables>) -> Result<(), sqlx::migrate::MigrateError> {
    // What `run` does too. `false`: they are run and not only noted as run.
    migrator().set_ignore_missing(true).run_direct(None, &mut *tables.into().acquire().await?, false).await
}

/// Whether a newer version of the server has changed these tables. This one then does not know everything
/// that may need a file piece.
pub(crate) async fn is_behind(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    let known = migrator().iter().map(|migration| migration.version).max().unwrap_or_default();
    Ok(backup::newest_migration(conn).await?.is_some_and(|newest| newest > known))
}

pub(crate) fn migrator() -> sqlx::migrate::Migrator {
    sqlx::migrate!("./migrations")
}
