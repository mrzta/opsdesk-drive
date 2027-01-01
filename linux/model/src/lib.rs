//! Everything about the Linux app that is not a window. All talking to the server and all encryption is
//! in `drive-ffi`, which the Windows and Android apps use too.
//!
//! Most functions here wait for the server or the disk: never call them where windows are drawn.

pub mod account;
pub mod copies;
pub mod keyring;
pub mod leave;
pub mod library;
pub mod links;
#[cfg(unix)]
pub mod only_one;
pub mod people;
pub mod photos;
pub mod places;
pub mod session;
pub mod settings;
pub mod service;
pub mod sign_in;
pub mod snap;
pub mod sync;
pub mod transfers;
pub mod words;

/// Names the app to the desktop, in the keyring and for its windows.
pub const APP_ID: &str = "com.opsdesk.Drive";
pub const APP_NAME: &str = "OpsDesk Drive";
/// All apps and the server have the same version, which is given when a release is built.
pub const VERSION: &str = match option_env!("DRIVE_VERSION") {
    Some(version) => version,
    None => "development version",
};

pub use drive_ffi::{
    gallery::PhotoDetails,
    people::{Invitation, MailSettings, PersonSummary, ServerStats},
    qr::qr_code_for,
    shared_folders::{
        is_folder_invitation, FolderInvitation, FolderMember, FolderRole, OfferedFolder, OpenFolderInvite, SharedFolder,
    },
    DeviceSummary, DriveClient, DriveError, FileRequestResult, FileVersion, NodeSummary, RetentionSettings,
    TrashItem, UsageSummary,
};
