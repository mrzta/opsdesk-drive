//! The synced folder on Linux: an ordinary folder with all files on the disk.
//!
//! `docs/linux-sync-folder.md` says in plain words what it does in unusual cases.

mod downloads;
mod files;
mod folder;
mod leave;
mod mirror;
mod notes;
mod traces;
mod trash;
mod watch;

pub use downloads::Left;
pub use files::DiskProblem;
pub use folder::{free_space, prepare, vault_of, FolderProblem, HomeFolder, LeftOut, HIDDEN};
pub use leave::{forget, has_begun, real_place, stays, stored_now, Found, Leaving, Left as LeftBehind};
pub use mirror::{folder_for, needed, Answer, Done, Fetching, Interrupted, Local, Mirror};
pub use traces::{names_of, Desktop, Forgotten};
pub use trash::{local_time, Ask, Bin};

/// Something was in the way that passes by itself, such as a program that has just changed the file.
/// The engine leaves such an item for the next run without calling it a problem.
fn later() -> anyhow::Error {
    crate::vault::ChangedDuringUpload.into()
}
