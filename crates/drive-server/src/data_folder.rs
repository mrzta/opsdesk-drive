//! Which database the files in a data folder belong to.
//!
//! The clean-up deletes what the database does not know. After the database was lost, a new and empty
//! one knows nothing, and would have everything deleted while it could still be put back.

use std::{
    io,
    path::{Path, PathBuf},
};

use sqlx::PgPool;
use tokio::fs;
use uuid::Uuid;

use crate::{gc::blob_folders, gc::GcError};

/// Next to the folder with the files, so that it does not count as one.
const NOTE: &str = "database.txt";
/// Stays until a person deletes the note, or a backup is put back.
const NOT_OURS: &str = "These files were here before the database that the server uses now, which does not know \
them. The server deletes none of them. If they belong to a database that was lost, put its backup back. If \
nobody needs them any more, delete this file, and the server cleans up what is not in use.\n";

fn note_of(blobs_dir: &Path) -> PathBuf {
    blobs_dir.with_file_name(NOTE)
}

async fn id(pool: &PgPool) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM data_folder").fetch_one(pool).await
}

/// Whether the files in `blobs_dir` are those of this database. Settles it if nobody has yet, which is
/// why the server asks this as soon as it starts.
pub(crate) async fn is_ours(pool: &PgPool, blobs_dir: &Path) -> Result<bool, GcError> {
    let ours = id(pool).await?;
    match fs::read_to_string(note_of(blobs_dir)).await {
        Ok(note) if note.trim() == ours.to_string() => return Ok(true),
        // Without any files, there is nothing that the note could protect.
        Ok(_) if has_files(blobs_dir).await? => return Ok(false),
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    // From before there was a note, or new.
    let in_use: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM file_chunks) OR EXISTS (SELECT 1 FROM node_version_chunks)
             OR EXISTS (SELECT 1 FROM photo_search_packs)",
    )
    .fetch_one(pool)
    .await?;
    let mine = in_use || !has_files(blobs_dir).await?;
    if mine {
        claim(pool, blobs_dir).await?;
    } else {
        write(blobs_dir, NOT_OURS).await?;
        tracing::error!(
            note = %note_of(blobs_dir).display(),
            "the database is new, but there are files of another one. They are left alone, see the note"
        );
    }
    Ok(mine)
}

/// Notes that the files in `blobs_dir` belong to this database, such as after a backup was put back.
pub(crate) async fn claim(pool: &PgPool, blobs_dir: &Path) -> Result<(), GcError> {
    write(blobs_dir, &format!("{}\n", id(pool).await?)).await
}

async fn write(blobs_dir: &Path, note: &str) -> Result<(), GcError> {
    fs::create_dir_all(blobs_dir).await?;
    // Never half written.
    let unfinished = note_of(blobs_dir).with_extension("new");
    fs::write(&unfinished, note).await?;
    Ok(fs::rename(unfinished, note_of(blobs_dir)).await?)
}

async fn has_files(blobs_dir: &Path) -> io::Result<bool> {
    for folder in blob_folders(blobs_dir).await? {
        if fs::read_dir(folder).await?.next_entry().await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}
