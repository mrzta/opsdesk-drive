//! Everything slow: network, cryptography, Keystore and files. Runs on two threads so that a long
//! transfer does not stop browsing.

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    sync::{mpsc, Arc},
};

use drive_ffi::{
    account::{create_recovery_key, recover_account},
    register_account, sign_in_account, AuthSessionInfo, DriveClient, DriveError, NodeSummary,
    TrashItem,
};

use crate::{
    errors::plain,
    session::{self, StoredSession},
};

pub enum Auth {
    SignIn,
    Register,
    Recover { recovery_key: String },
}

pub enum Change {
    CreateFolder { name: String, parent: Option<String> },
    Rename { id: String, name: String, parent: Option<String> },
    Trash { id: String },
    Restore { id: String },
    DeleteForever { id: String },
}

pub enum Job {
    Restore,
    Authenticate { auth: Auth, server: String, email: String, password: String },
    SignOut(Option<Arc<DriveClient>>),
    List { drive: Arc<DriveClient>, with_trash: bool },
    Change { drive: Arc<DriveClient>, change: Change },
    Share { drive: Arc<DriveClient>, id: String },
    Upload { drive: Arc<DriveClient>, path: PathBuf, parent: Option<String> },
    Download { drive: Arc<DriveClient>, node: NodeSummary },
}

impl Job {
    pub fn is_transfer(&self) -> bool {
        matches!(self, Job::Upload { .. } | Job::Download { .. } | Job::SignOut(_))
    }
}

pub enum Reply {
    /// `None` when nobody is signed in.
    Restored(Option<Arc<DriveClient>>),
    SignedIn { drive: Arc<DriveClient>, recovery_key: String, note: String },
    SignedOut,
    Listed { nodes: Vec<NodeSummary>, trash: Option<Vec<TrashItem>> },
    Changed(&'static str),
    Shared(String),
    Uploaded,
    Downloaded(PathBuf),
    Failed(String),
    /// The server no longer accepts the session.
    Expired,
}

/// Start a thread that runs jobs in the order given and passes each result to `deliver`, with the
/// job's tag and whether it was a transfer.
pub fn lane(
    deliver: impl Fn(u64, bool, Reply) + Send + 'static,
) -> mpsc::Sender<(u64, Job)> {
    let (sender, jobs) = mpsc::channel::<(u64, Job)>();
    std::thread::spawn(move || {
        for (tag, job) in jobs {
            let transfer = job.is_transfer();
            // A panic must not leave the screen waiting for ever or stop later jobs.
            let reply = catch_unwind(AssertUnwindSafe(|| run(job))).unwrap_or_else(|_| {
                Reply::Failed("Something went wrong. Please try again.".into())
            });
            deliver(tag, transfer, reply);
        }
    });
    sender
}

fn run(job: Job) -> Reply {
    match job {
        Job::Restore => Reply::Restored(
            session::load_session()
                .and_then(|s| DriveClient::from_session(s.server, s.token, s.kek).ok()),
        ),
        Job::Authenticate { auth, server, email, password } => {
            authenticate(auth, server, email, password)
        }
        Job::SignOut(drive) => {
            session::clear_session();
            if let Some(drive) = drive {
                // Offline sign-out still forgets everything here; the token expires by itself.
                let _ = drive.sign_out();
            }
            Reply::SignedOut
        }
        Job::List { drive, with_trash } => result(
            drive.list_nodes().and_then(|nodes| {
                let trash = if with_trash { Some(drive.list_trash()?) } else { None };
                Ok((nodes, trash))
            }),
            "Couldn't load your files",
            |(nodes, trash)| Reply::Listed { nodes, trash },
        ),
        Job::Change { drive, change } => apply(&drive, change),
        Job::Share { drive, id } => result(
            drive.share_file(id, None),
            "Couldn't share",
            |share| Reply::Shared(share.url),
        ),
        Job::Upload { drive, path, parent } => {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let local = path.to_string_lossy().into_owned();
            let uploaded = drive.upload_file(local, name, String::new(), parent, false);
            result(uploaded, "Upload failed", |_| {
                session::discard_picked(&path, &session::cache_dir());
                Reply::Uploaded
            })
        }
        Job::Download { drive, node } => {
            let dest = session::open_path(&node.node_id, &node.name);
            let local = dest.to_string_lossy().into_owned();
            result(
                drive.download_file(node.node_id, local),
                "Couldn't open the file",
                |()| Reply::Downloaded(dest),
            )
        }
    }
}

fn result<T>(
    outcome: Result<T, DriveError>,
    what: &str,
    then: impl FnOnce(T) -> Reply,
) -> Reply {
    match outcome {
        Ok(value) => then(value),
        Err(DriveError::Unauthorized { .. }) => Reply::Expired,
        Err(e) => Reply::Failed(format!("{what}. {}", plain(&e))),
    }
}

fn apply(drive: &DriveClient, change: Change) -> Reply {
    let (outcome, done, failed) = match change {
        Change::CreateFolder { name, parent } => (
            drive.create_folder(name, parent).map(drop),
            "Folder created.",
            "Couldn't create the folder",
        ),
        Change::Rename { id, name, parent } => (
            drive.rename_node(id, name, parent),
            "Renamed.",
            "Couldn't rename",
        ),
        Change::Trash { id } => (
            drive.delete_node(id),
            "Moved to Trash.",
            "Couldn't move it to Trash",
        ),
        Change::Restore { id } => match drive.restore_from_trash(id, true) {
            Ok(r) if !r.incomplete.is_empty() => (
                Ok(()),
                "Restored, but some contents could not be recovered and are still in Trash.",
                "",
            ),
            other => (other.map(drop), "Restored.", "Couldn't restore"),
        },
        Change::DeleteForever { id } => (
            drive.delete_forever(id).map(drop),
            "Permanently deleted.",
            "Couldn't delete",
        ),
    };
    result(outcome, failed, |()| Reply::Changed(done))
}

fn authenticate(auth: Auth, server: String, email: String, password: String) -> Reply {
    let registering = matches!(auth, Auth::Register);
    let signed: Result<AuthSessionInfo, DriveError> = match auth {
        Auth::SignIn => sign_in_account(server.clone(), email.clone(), password.clone()),
        Auth::Register => register_account(server.clone(), email.clone(), password.clone()),
        Auth::Recover { recovery_key } => {
            recover_account(server.clone(), email.clone(), recovery_key, password.clone())
        }
    };
    let started = signed.and_then(|info| {
        let drive = DriveClient::from_session(
            server.clone(),
            info.session_token.clone(),
            info.kek_b64.clone(),
        )?;
        Ok((drive, info))
    });
    let (drive, info) = match started {
        Ok(started) => started,
        Err(e) => return Reply::Failed(plain(&e)),
    };

    let mut note = String::new();
    let stored = StoredSession {
        server: server.clone(),
        token: info.session_token.clone(),
        kek: info.kek_b64,
        android_encrypted: false,
    };
    if session::save_session(&stored).is_err() {
        note = "Signed in, but this device couldn't remember it for next time.".into();
    }
    let mut recovery_key = String::new();
    if registering {
        match create_recovery_key(server, info.session_token, email, password) {
            Ok(key) => recovery_key = key,
            Err(e) => note = format!("Account created, but no recovery key. {}", plain(&e)),
        }
    }
    Reply::SignedIn { drive, recovery_key, note }
}
