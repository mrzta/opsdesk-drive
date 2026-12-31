//! Which database the files in a data folder belong to.
//!
//! The clean-up deletes what the database does not know. After the database was lost, a new and empty
//! one knows nothing, and would have everything deleted while it could still be put back.

use std::{
    io,
    path::{Path, PathBuf},
};

use tokio::fs;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{copies::one_at_a_time, gc::blob_folders, gc::GcError, tables::Tables};

/// PostgreSQL advisory lock key: one at a time settles whose files there are.
const SETTLE_LOCK_KEY: i64 = 0x6f70_7364_6466;
/// Next to the folder with the files, so that it does not count as one.
const NOTE: &str = "database.txt";
/// Stays until a person deletes the note, or a backup is put back.
const NOT_OURS: &str = "These files were here before the database that the server uses now, which does not know \
them. The server deletes none of them. If they belong to a database that was lost, put its backup back. If \
nobody needs them any more, delete this file, and the server cleans up what is not in use.\n";

fn note_of(blobs_dir: &Path) -> PathBuf {
    blobs_dir.with_file_name(NOTE)
}

async fn id(conn: &mut PgConnection) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM data_folder").fetch_one(conn).await
}

/// Whether the files in `blobs_dir` are those of this database. Settles it if nobody has yet, which is
/// why the server asks this as soon as it starts.
pub(crate) async fn is_ours(pool: &Tables, blobs_dir: &Path) -> Result<bool, GcError> {
    // One connection for all of it, as nobody may wait for a second one while they have one.
    let mut turn = pool.begin().await?;
    let ours = id(&mut turn).await?.to_string();
    if fs::read_to_string(note_of(blobs_dir)).await.is_ok_and(|note| note.trim() == ours) {
        return Ok(true);
    }
    // One copy of the server at a time, as what somebody has just stored through another one would look
    // like files of another database.
    one_at_a_time(&mut turn, SETTLE_LOCK_KEY).await?;
    match fs::read_to_string(note_of(blobs_dir)).await {
        Ok(note) if note.trim() == ours => return Ok(true),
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
    .fetch_one(&mut *turn)
    .await?;
    let mine = in_use || !has_files(blobs_dir).await?;
    if mine {
        claim(&mut turn, blobs_dir).await?;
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
pub(crate) async fn claim(conn: &mut PgConnection, blobs_dir: &Path) -> Result<(), GcError> {
    write(blobs_dir, &format!("{}\n", id(conn).await?)).await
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
