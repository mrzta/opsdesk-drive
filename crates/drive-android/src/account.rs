//! Two-step sign-in, version history, signed-in devices, password change, moving, and two-step
//! setup. Every request runs on its own worker thread; results return to the UI thread here.

use std::{
    collections::HashSet,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Sender},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use drive_ffi::{
    AuthSessionInfo, DeviceSummary, DriveClient, DriveError, FileVersion, NodeSummary,
    account::change_password,
    two_step::{
        TwoStepSetup, TwoStepStatus, begin_two_step_sign_in, complete_two_step_sign_in,
        confirm_two_step_setup, disable_two_step, get_two_step_status, start_two_step_setup,
    },
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{
    AccountDevice, AccountFolder, AccountPanel, AccountUI, AccountVersion, App, Controller,
    errors::plain, platform, session, worker::Reply,
};

static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static SIGN_IN_BUSY: AtomicBool = AtomicBool::new(false);
static VERSIONS_ID: AtomicU64 = AtomicU64::new(0);
static DEVICES_ID: AtomicU64 = AtomicU64::new(0);
static TWOSTEP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
struct Pending {
    epoch: u64,
    server: String,
    email: String,
    password: String,
    challenge_token: String,
}

enum Job {
    BeginSignIn {
        epoch: u64,
        server: String,
        email: String,
        password: String,
    },
    CompleteSignIn {
        epoch: u64,
        server: String,
        email: String,
        password: String,
        challenge_token: String,
        code: String,
    },
    ListVersions {
        epoch: u64,
        req: u64,
        node_id: String,
        notice: String,
    },
    RestoreVersion {
        epoch: u64,
        node_id: String,
        version: u64,
    },
    ListDevices {
        epoch: u64,
        req: u64,
        notice: String,
    },
    SignOutDevice {
        epoch: u64,
        device_id: String,
        title: String,
    },
    ChangePassword {
        epoch: u64,
        email: String,
        current: String,
        new: String,
    },
    Move {
        epoch: u64,
        node_id: String,
        parent_id: Option<String>,
    },
    TwoStepStatus {
        epoch: u64,
        req: u64,
    },
    TwoStepStart {
        epoch: u64,
        req: u64,
        email: String,
        password: String,
    },
    TwoStepConfirm {
        epoch: u64,
        req: u64,
        code: String,
    },
    TwoStepDisable {
        epoch: u64,
        req: u64,
        email: String,
        password: String,
        code: String,
    },
}

enum Done {
    SignInCode {
        epoch: u64,
        server: String,
        email: String,
        password: String,
        challenge_token: String,
    },
    SignedIn {
        epoch: u64,
        drive: Arc<DriveClient>,
        note: String,
    },
    SignInFailed {
        epoch: u64,
        message: String,
    },
    CodeFailed {
        epoch: u64,
        message: String,
    },
    Versions {
        epoch: u64,
        req: u64,
        node_id: String,
        notice: String,
        result: Result<Vec<FileVersion>, DriveError>,
    },
    VersionRestored {
        epoch: u64,
        node_id: String,
        version: u64,
        result: Result<u64, DriveError>,
    },
    Devices {
        epoch: u64,
        req: u64,
        notice: String,
        result: Result<Vec<DeviceSummary>, DriveError>,
    },
    DeviceSignedOut {
        epoch: u64,
        title: String,
        result: Result<(), DriveError>,
    },
    PasswordChanged {
        epoch: u64,
        result: Result<(Arc<DriveClient>, String), DriveError>,
    },
    Moved {
        epoch: u64,
        result: Result<(), DriveError>,
    },
    TwoStepStatus {
        epoch: u64,
        req: u64,
        result: Result<TwoStepStatus, DriveError>,
    },
    TwoStepStarted {
        epoch: u64,
        req: u64,
        result: Result<TwoStepSetup, DriveError>,
    },
    TwoStepConfirmed {
        epoch: u64,
        req: u64,
        result: Result<Vec<String>, DriveError>,
    },
    TwoStepDisabled {
        epoch: u64,
        req: u64,
        result: Result<(), DriveError>,
    },
    Crashed,
}

pub(crate) fn install(app: &App) {
    let (tx, rx) = mpsc::channel::<Job>();
    if let Ok(mut slot) = WORKER.lock() {
        *slot = Some(tx);
    }
    std::thread::spawn(move || {
        for job in rx {
            let done =
                catch_unwind(AssertUnwindSafe(|| run(job))).unwrap_or(Done::Crashed);
            let _ = slint::invoke_from_event_loop(move || handle(done));
        }
    });

    let ui = app.global::<AccountUI>();
    ui.on_open_versions(|node_id| {
        crate::update(|c, app| open_versions(c, app, node_id.to_string()));
    });
    ui.on_versions_restore(|node_id, version| {
        crate::update(|c, app| {
            restore_version(c, app, node_id.to_string(), version.to_string());
        });
    });
    ui.on_open_devices(|| {
        crate::update(open_devices);
    });
    ui.on_devices_sign_out(|device_id| {
        crate::update(|c, app| sign_out_device(c, app, device_id.to_string()));
    });
    ui.on_open_change_password(|| {
        crate::update(open_change_password);
    });
    ui.on_change_password(|| {
        crate::update(change_password_now);
    });
    ui.on_open_move(|node_id| {
        crate::update(|c, app| open_move(c, app, node_id.to_string()));
    });
    ui.on_move_confirm(|node_id, parent_id| {
        crate::update(|c, app| {
            confirm_move(c, app, node_id.to_string(), parent_id.to_string());
        });
    });
    ui.on_open_two_step(|| {
        crate::update(open_two_step);
    });
    ui.on_two_step_begin(|| {
        crate::update(two_step_begin);
    });
    ui.on_two_step_setup_confirm(|| {
        crate::update(two_step_setup_confirm);
    });
    ui.on_two_step_disable(|| {
        crate::update(two_step_disable);
    });
    ui.on_two_step_saved(|| {
        crate::update(two_step_saved);
    });
    ui.on_two_step_share_setup(|| {
        crate::update(two_step_share_setup);
    });
    ui.on_two_step_share_codes(|| {
        crate::update(two_step_share_codes);
    });
    ui.on_code_submit(|code| {
        crate::update(|_, app| submit_code(app, code.to_string()));
    });
    ui.on_close(|| {
        crate::update(|_, app| close(app));
    });
}

pub(crate) fn submit_sign_in(
    c: &mut Controller,
    server: String,
    email: String,
    password: String,
) {
    if c.state.busy != 0 {
        return;
    }
    c.state.busy += 1;
    c.state.status.clear();
    if let Ok(mut pending) = PENDING.lock() {
        *pending = None;
    }
    SIGN_IN_BUSY.store(true, Ordering::SeqCst);
    send(Job::BeginSignIn { epoch: c.epoch, server, email, password });
}

/// The Android back button. True when it was used to leave an account screen.
pub(crate) fn back(app: &App) -> bool {
    let ui = app.global::<AccountUI>();
    if ui.get_panel() == AccountPanel::None {
        return false;
    }
    if ui.get_busy() || ui.get_code_busy() {
        return true;
    }
    if ui.get_panel() == AccountPanel::TwoStep && ui.get_two_step_stage() == 3 {
        return true;
    }
    close(app);
    true
}

pub(crate) fn signed_out(app: &App) {
    SIGN_IN_BUSY.store(false, Ordering::SeqCst);
    if let Ok(mut pending) = PENDING.lock() {
        *pending = None;
    }
    reset_ui(app);
}

/// App lock resets the signed-in state without signing out; drop any open account screen.
pub(crate) fn locked(app: &App) {
    let ui = app.global::<AccountUI>();
    if ui.get_panel() != AccountPanel::None && ui.get_panel() != AccountPanel::Code {
        reset_ui(app);
    }
}

fn reset_ui(app: &App) {
    let ui = app.global::<AccountUI>();
    ui.set_panel(AccountPanel::None);
    ui.set_busy(false);
    ui.set_message("".into());
    ui.set_failed(false);
    ui.set_code_busy(false);
    ui.set_code_message("".into());
    ui.set_sign_in_code("".into());
    ui.set_versions_title("".into());
    ui.set_versions(ModelRc::default());
    ui.set_devices(ModelRc::default());
    ui.set_confirm_device_id("".into());
    ui.set_confirm_device_title("".into());
    ui.set_current_password("".into());
    ui.set_new_password("".into());
    ui.set_confirm_password("".into());
    ui.set_move_node_id("".into());
    ui.set_move_from("".into());
    ui.set_move_title("".into());
    ui.set_folders(ModelRc::default());
    ui.set_move_destination("".into());
    ui.set_two_step_enabled(false);
    ui.set_two_step_ready(false);
    ui.set_two_step_stage(0);
    ui.set_two_step_summary("".into());
    ui.set_two_step_secret("".into());
    ui.set_two_step_uri("".into());
    ui.set_two_step_password("".into());
    ui.set_two_step_code("".into());
    ui.set_backup_codes(ModelRc::default());
}

fn close(app: &App) {
    let ui = app.global::<AccountUI>();
    if ui.get_panel() == AccountPanel::None || ui.get_busy() || ui.get_code_busy() {
        return;
    }
    if ui.get_panel() == AccountPanel::TwoStep && ui.get_two_step_stage() == 3 {
        return;
    }
    if ui.get_panel() == AccountPanel::Code {
        if let Ok(mut pending) = PENDING.lock() {
            *pending = None;
        }
        ui.set_code_busy(false);
        ui.set_code_message("".into());
        ui.set_sign_in_code("".into());
    }
    ui.set_panel(AccountPanel::None);
    ui.set_message("".into());
    ui.set_failed(false);
    ui.set_busy(false);
    ui.set_current_password("".into());
    ui.set_new_password("".into());
    ui.set_confirm_password("".into());
    ui.set_two_step_password("".into());
    ui.set_two_step_code("".into());
    ui.set_two_step_secret("".into());
    ui.set_two_step_uri("".into());
    ui.set_two_step_stage(0);
    ui.set_two_step_summary("".into());
    ui.set_two_step_enabled(false);
    ui.set_two_step_ready(false);
    ui.set_backup_codes(ModelRc::default());
    ui.set_confirm_device_id("".into());
    ui.set_confirm_device_title("".into());
    ui.set_versions_title("".into());
    ui.set_versions(ModelRc::default());
    ui.set_devices(ModelRc::default());
    ui.set_move_node_id("".into());
    ui.set_move_from("".into());
    ui.set_move_title("".into());
    ui.set_folders(ModelRc::default());
    ui.set_move_destination("".into());
}

fn send(job: Job) {
    if let Ok(slot) = WORKER.lock()
        && let Some(tx) = slot.as_ref()
    {
        let _ = tx.send(job);
    }
}

fn run(job: Job) -> Done {
    match job {
        Job::BeginSignIn { epoch, server, email, password } => {
            match begin_two_step_sign_in(server.clone(), email.clone(), password.clone()) {
                Ok(sign_in) if sign_in.two_step_required => {
                    match sign_in.challenge_token.filter(|token| !token.is_empty()) {
                        Some(challenge_token) => Done::SignInCode {
                            epoch,
                            server,
                            email,
                            password,
                            challenge_token,
                        },
                        None => Done::SignInFailed {
                            epoch,
                            message: "The server asked for a code but sent no challenge.".into(),
                        },
                    }
                }
                Ok(sign_in) => match sign_in.session {
                    Some(info) => match finish_session(&server, info) {
                        Ok((drive, note)) => Done::SignedIn { epoch, drive, note },
                        Err(error) => Done::SignInFailed {
                            epoch,
                            message: plain(&error),
                        },
                    },
                    None => Done::SignInFailed {
                        epoch,
                        message: "The server returned no sign-in session.".into(),
                    },
                },
                Err(error) => Done::SignInFailed {
                    epoch,
                    message: plain(&error),
                },
            }
        }
        Job::CompleteSignIn {
            epoch,
            server,
            email,
            password,
            challenge_token,
            code,
        } => match complete_two_step_sign_in(server.clone(), email, password, challenge_token, code)
        {
            Ok(info) => match finish_session(&server, info) {
                Ok((drive, note)) => Done::SignedIn { epoch, drive, note },
                Err(error) => Done::CodeFailed {
                    epoch,
                    message: plain(&error),
                },
            },
            Err(error) => Done::CodeFailed {
                epoch,
                message: code_error(&error),
            },
        },
        Job::ListVersions { epoch, req, node_id, notice } => {
            let result = current_drive().and_then(|drive| drive.list_versions(node_id.clone()));
            Done::Versions { epoch, req, node_id, notice, result }
        }
        Job::RestoreVersion { epoch, node_id, version } => {
            let result =
                current_drive().and_then(|drive| drive.restore_version(node_id.clone(), version));
            Done::VersionRestored { epoch, node_id, version, result }
        }
        Job::ListDevices { epoch, req, notice } => {
            let result = current_drive().and_then(|drive| {
                let mut devices = drive.list_devices()?;
                if devices.iter().any(|device| device.is_current && device.name.is_none())
                    && drive
                        .register_device("Android device".into(), "Android".into())
                        .is_ok()
                {
                    devices = drive.list_devices()?;
                }
                Ok(devices)
            });
            Done::Devices { epoch, req, notice, result }
        }
        Job::SignOutDevice { epoch, device_id, title } => {
            let result = current_drive().and_then(|drive| drive.sign_out_device(device_id));
            Done::DeviceSignedOut { epoch, title, result }
        }
        Job::ChangePassword { epoch, email, current, new } => {
            let result = current_session().and_then(|saved| {
                let info =
                    change_password(saved.server.clone(), saved.token, email, current, new)?;
                password_changed(saved.server, info)
            });
            Done::PasswordChanged { epoch, result }
        }
        Job::Move { epoch, node_id, parent_id } => {
            let result = current_drive().and_then(|drive| drive.move_node(node_id, parent_id));
            Done::Moved { epoch, result }
        }
        Job::TwoStepStatus { epoch, req } => {
            let result = current_session()
                .and_then(|saved| get_two_step_status(saved.server, saved.token));
            Done::TwoStepStatus { epoch, req, result }
        }
        Job::TwoStepStart { epoch, req, email, password } => {
            let result = current_session().and_then(|saved| {
                start_two_step_setup(saved.server, saved.token, email, password)
            });
            Done::TwoStepStarted { epoch, req, result }
        }
        Job::TwoStepConfirm { epoch, req, code } => {
            let result = current_session()
                .and_then(|saved| confirm_two_step_setup(saved.server, saved.token, code));
            Done::TwoStepConfirmed { epoch, req, result }
        }
        Job::TwoStepDisable { epoch, req, email, password, code } => {
            let result = current_session().and_then(|saved| {
                disable_two_step(saved.server, saved.token, email, password, code)
            });
            Done::TwoStepDisabled { epoch, req, result }
        }
    }
}

fn finish_session(
    server: &str,
    info: AuthSessionInfo,
) -> Result<(Arc<DriveClient>, String), DriveError> {
    let drive =
        DriveClient::from_session(server.to_string(), info.session_token.clone(), info.kek_b64.clone())?;
    let stored = session::StoredSession {
        server: server.to_string(),
        token: info.session_token,
        kek: info.kek_b64,
        android_encrypted: false,
    };
    let note = if session::save_session(&stored).is_err() {
        "Signed in, but this device couldn't remember it for next time.".to_string()
    } else {
        String::new()
    };
    Ok((drive, note))
}

fn password_changed(
    server: String,
    info: AuthSessionInfo,
) -> Result<(Arc<DriveClient>, String), DriveError> {
    let stored = session::StoredSession {
        server: server.clone(),
        token: info.session_token.clone(),
        kek: info.kek_b64.clone(),
        android_encrypted: false,
    };
    let drive = DriveClient::from_session(server, info.session_token, info.kek_b64)?;
    let note = if session::save_session(&stored).is_err() {
        "Password changed, but this device couldn't remember the new session. Sign in again next time."
            .to_string()
    } else {
        String::new()
    };
    Ok((drive, note))
}

fn current_session() -> Result<session::StoredSession, DriveError> {
    session::load_session().ok_or_else(|| DriveError::Unauthorized {
        message: "no saved session".into(),
    })
}

fn current_drive() -> Result<Arc<DriveClient>, DriveError> {
    let saved = current_session()?;
    DriveClient::from_session(saved.server, saved.token, saved.kek)
}

fn code_error(error: &DriveError) -> String {
    match error {
        DriveError::Unauthorized { .. } => {
            "That code is not right, or the sign-in expired. Try again, or cancel and sign in again."
                .into()
        }
        other => plain(other),
    }
}

fn handle(done: Done) {
    match done {
        Done::SignInCode { epoch, server, email, password, challenge_token } => {
            crate::update(|c, app| {
                if epoch != c.epoch {
                    return;
                }
                SIGN_IN_BUSY.store(false, Ordering::SeqCst);
                c.state.busy = c.state.busy.saturating_sub(1);
                if let Ok(mut pending) = PENDING.lock() {
                    *pending = Some(Pending {
                        epoch,
                        server,
                        email,
                        password,
                        challenge_token,
                    });
                }
                let ui = app.global::<AccountUI>();
                ui.set_panel(AccountPanel::Code);
                ui.set_code_busy(false);
                ui.set_code_message("".into());
                ui.set_sign_in_code("".into());
            });
        }
        Done::SignedIn { epoch, drive, note } => {
            crate::update(|c, app| {
                if epoch != c.epoch {
                    return;
                }
                SIGN_IN_BUSY.store(false, Ordering::SeqCst);
                if let Ok(mut pending) = PENDING.lock() {
                    *pending = None;
                }
                let ui = app.global::<AccountUI>();
                ui.set_panel(AccountPanel::None);
                ui.set_code_busy(false);
                ui.set_code_message("".into());
                ui.set_sign_in_code("".into());
                c.receive(
                    epoch,
                    false,
                    Reply::SignedIn { drive, recovery_key: String::new(), note },
                );
            });
        }
        Done::SignInFailed { epoch, message } => {
            crate::update(|c, _| {
                if epoch != c.epoch {
                    return;
                }
                SIGN_IN_BUSY.store(false, Ordering::SeqCst);
                c.receive(epoch, false, Reply::Failed(message));
            });
        }
        Done::CodeFailed { epoch, message } => {
            crate::update(|c, app| {
                if epoch != c.epoch {
                    return;
                }
                let ui = app.global::<AccountUI>();
                if ui.get_panel() == AccountPanel::Code {
                    ui.set_code_busy(false);
                    ui.set_code_message(message.into());
                }
            });
        }
        Done::Versions { epoch, req, node_id, notice, result } => {
            crate::update(|c, app| {
                if epoch != c.epoch || req != VERSIONS_ID.load(Ordering::SeqCst) {
                    return;
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                if ui.get_panel() != AccountPanel::Versions {
                    return;
                }
                match result {
                    Ok(versions) => {
                        ui.set_versions(ModelRc::new(VecModel::from(version_rows(
                            &versions, &node_id,
                        ))));
                        ui.set_message(notice.into());
                        ui.set_failed(false);
                    }
                    Err(error) if expired(&error) => sign_out_expired(c, app),
                    Err(error) => {
                        ui.set_message(plain(&error).into());
                        ui.set_failed(true);
                    }
                }
            });
        }
        Done::VersionRestored { epoch, node_id, version, result } => {
            crate::update(|c, app| {
                if epoch != c.epoch {
                    return;
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                match result {
                    Ok(new_version) => {
                        c.state.status = format!("Restored version {version}.");
                        c.list();
                        if ui.get_panel() == AccountPanel::Versions {
                            ui.set_versions(ModelRc::default());
                            ui.set_busy(true);
                            ui.set_message("Loading versions…".into());
                            ui.set_failed(false);
                            request_versions(
                                c.epoch,
                                node_id,
                                format!(
                                    "Restored version {version}. It is now version {new_version}."
                                ),
                            );
                        }
                    }
                    Err(error) if expired(&error) => sign_out_expired(c, app),
                    Err(error) => {
                        if ui.get_panel() == AccountPanel::Versions {
                            ui.set_message(plain(&error).into());
                            ui.set_failed(true);
                        } else {
                            c.state.status = format!("Couldn't restore the version. {}", plain(&error));
                        }
                    }
                }
            });
        }
        Done::Devices { epoch, req, notice, result } => {
            crate::update(|c, app| {
                if epoch != c.epoch || req != DEVICES_ID.load(Ordering::SeqCst) {
                    return;
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                if ui.get_panel() != AccountPanel::Devices {
                    return;
                }
                match result {
                    Ok(devices) => {
                        ui.set_devices(ModelRc::new(VecModel::from(device_rows(&devices))));
                        ui.set_message(notice.into());
                        ui.set_failed(false);
                    }
                    Err(error) if expired(&error) => sign_out_expired(c, app),
                    Err(error) => {
                        ui.set_message(plain(&error).into());
                        ui.set_failed(true);
                    }
                }
            });
        }
        Done::DeviceSignedOut { epoch, title, result } => {
            crate::update(|c, app| {
                if epoch != c.epoch {
                    return;
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                match result {
                    Ok(()) => {
                        if ui.get_panel() == AccountPanel::Devices {
                            let notice = if title.is_empty() {
                                "Device signed out.".to_string()
                            } else {
                                format!("Signed out {title}. It can no longer reach your drive.")
                            };
                            ui.set_devices(ModelRc::default());
                            ui.set_busy(true);
                            ui.set_message("Loading devices…".into());
                            ui.set_failed(false);
                            request_devices(c.epoch, notice);
                        } else {
                            c.state.status = format!("Signed out {title}.");
                        }
                    }
                    Err(error) if expired(&error) => sign_out_expired(c, app),
                    Err(error) => {
                        if ui.get_panel() == AccountPanel::Devices {
                            ui.set_message(plain(&error).into());
                            ui.set_failed(true);
                        } else {
                            c.state.status = format!("Couldn't sign out the device. {}", plain(&error));
                        }
                    }
                }
            });
        }
        Done::PasswordChanged { epoch, result } => {
            crate::update(|c, app| {
                if epoch != c.epoch {
                    return;
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                match result {
                    Ok((drive, note)) => {
                        c.drive = Some(drive.clone());
                        *c.client.lock().unwrap() = Some(drive);
                        ui.set_panel(AccountPanel::None);
                        ui.set_message("".into());
                        ui.set_failed(false);
                        ui.set_current_password("".into());
                        ui.set_new_password("".into());
                        ui.set_confirm_password("".into());
                        let mut status =
                            "Password changed. Your other devices were signed out.".to_string();
                        if !note.is_empty() {
                            status.push(' ');
                            status.push_str(&note);
                        }
                        c.state.status = status;
                    }
                    Err(DriveError::Unauthorized { .. }) => {
                        ui.set_message(
                            "The current password is not right, or your session expired. If it is not the password, sign out and sign in again."
                                .into(),
                        );
                        ui.set_failed(true);
                    }
                    Err(error) => {
                        ui.set_message(plain(&error).into());
                        ui.set_failed(true);
                    }
                }
            });
        }
        Done::Moved { epoch, result } => {
            crate::update(|c, app| {
                if epoch != c.epoch {
                    return;
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                match result {
                    Ok(()) => {
                        ui.set_panel(AccountPanel::None);
                        ui.set_message("".into());
                        ui.set_failed(false);
                        c.state.status = "Moved.".into();
                        c.list();
                    }
                    Err(error) if expired(&error) => sign_out_expired(c, app),
                    Err(error) => {
                        if ui.get_panel() == AccountPanel::Move {
                            ui.set_message(plain(&error).into());
                            ui.set_failed(true);
                        } else {
                            c.state.status = format!("Couldn't move it. {}", plain(&error));
                        }
                    }
                }
            });
        }
        Done::TwoStepStatus { epoch, req, result } => {
            crate::update(|c, app| {
                if epoch != c.epoch || req != TWOSTEP_ID.load(Ordering::SeqCst) {
                    return;
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                if ui.get_panel() != AccountPanel::TwoStep {
                    return;
                }
                match result {
                    Ok(status) => {
                        ui.set_two_step_enabled(status.enabled);
                        ui.set_two_step_ready(true);
                        let summary = if status.enabled {
                            format!("On - {} backup codes remaining", status.backup_codes_remaining)
                        } else if status.setup_pending {
                            "Setup was started but not finished.".to_string()
                        } else {
                            "Off".to_string()
                        };
                        ui.set_two_step_summary(summary.into());
                        ui.set_message("".into());
                        ui.set_failed(false);
                    }
                    Err(error) if expired(&error) => sign_out_expired(c, app),
                    Err(error) => {
                        ui.set_two_step_ready(false);
                        ui.set_two_step_summary("Unavailable".into());
                        ui.set_message(plain(&error).into());
                        ui.set_failed(true);
                    }
                }
            });
        }
        Done::TwoStepStarted { epoch, req, result } => {
            crate::update(|c, app| {
                if epoch != c.epoch || req != TWOSTEP_ID.load(Ordering::SeqCst) {
                    return;
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                if ui.get_panel() != AccountPanel::TwoStep {
                    return;
                }
                match result {
                    Ok(setup) => {
                        ui.set_two_step_stage(2);
                        ui.set_two_step_secret(setup.secret_base32.into());
                        ui.set_two_step_uri(setup.otpauth_uri.into());
                        ui.set_two_step_password("".into());
                        ui.set_two_step_code("".into());
                        ui.set_message("".into());
                        ui.set_failed(false);
                    }
                    Err(DriveError::Unauthorized { .. }) => {
                        ui.set_message(
                            "The current password is not right, or your session expired.".into(),
                        );
                        ui.set_failed(true);
                    }
                    Err(error) => {
                        ui.set_message(plain(&error).into());
                        ui.set_failed(true);
                    }
                }
            });
        }
        Done::TwoStepConfirmed { epoch, req, result } => {
            crate::update(|c, app| {
                if epoch != c.epoch || req != TWOSTEP_ID.load(Ordering::SeqCst) {
                    return;
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                if ui.get_panel() != AccountPanel::TwoStep {
                    return;
                }
                match result {
                    Ok(codes) => {
                        let count = codes.len();
                        let rows: Vec<SharedString> =
                            codes.into_iter().map(Into::into).collect();
                        ui.set_backup_codes(ModelRc::new(VecModel::from(rows)));
                        ui.set_two_step_stage(3);
                        ui.set_two_step_enabled(true);
                        ui.set_two_step_ready(true);
                        ui.set_two_step_summary(
                            format!("On - {count} backup codes remaining").into(),
                        );
                        ui.set_two_step_code("".into());
                        ui.set_message("".into());
                        ui.set_failed(false);
                    }
                    Err(DriveError::Unauthorized { .. }) => {
                        ui.set_message(
                            "That code is not right, or the setup expired. Try again or start again."
                                .into(),
                        );
                        ui.set_failed(true);
                    }
                    Err(error) => {
                        ui.set_message(plain(&error).into());
                        ui.set_failed(true);
                    }
                }
            });
        }
        Done::TwoStepDisabled { epoch, req, result } => {
            crate::update(|c, app| {
                if epoch != c.epoch || req != TWOSTEP_ID.load(Ordering::SeqCst) {
                    return;
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                if ui.get_panel() != AccountPanel::TwoStep {
                    return;
                }
                match result {
                    Ok(()) => {
                        ui.set_two_step_stage(0);
                        ui.set_two_step_enabled(false);
                        ui.set_two_step_ready(true);
                        ui.set_two_step_summary("Off".into());
                        ui.set_two_step_password("".into());
                        ui.set_two_step_code("".into());
                        ui.set_backup_codes(ModelRc::default());
                        ui.set_message("Two-step sign-in turned off.".into());
                        ui.set_failed(false);
                    }
                    Err(DriveError::Unauthorized { .. }) => {
                        ui.set_message("The password or code is not right. Try again.".into());
                        ui.set_failed(true);
                    }
                    Err(error) => {
                        ui.set_message(plain(&error).into());
                        ui.set_failed(true);
                    }
                }
            });
        }
        Done::Crashed => {
            crate::update(|c, app| {
                if SIGN_IN_BUSY.swap(false, Ordering::SeqCst) {
                    c.state.busy = c.state.busy.saturating_sub(1);
                }
                let ui = app.global::<AccountUI>();
                ui.set_busy(false);
                ui.set_code_busy(false);
                if ui.get_panel() == AccountPanel::Code {
                    ui.set_code_message("Something went wrong. Please try again.".into());
                } else if ui.get_panel() != AccountPanel::None {
                    ui.set_message("Something went wrong. Please try again.".into());
                    ui.set_failed(true);
                }
            });
        }
    }
}

fn submit_code(app: &App, code: String) {
    let ui = app.global::<AccountUI>();
    if ui.get_code_busy() {
        return;
    }
    let code = code.trim().to_string();
    if code.is_empty() {
        ui.set_code_message("Enter an authenticator or backup code.".into());
        return;
    }
    let pending = PENDING.lock().ok().and_then(|slot| slot.as_ref().cloned());
    let Some(pending) = pending else {
        ui.set_code_message("The sign-in expired. Cancel and sign in again.".into());
        return;
    };
    ui.set_code_busy(true);
    ui.set_code_message("".into());
    send(Job::CompleteSignIn {
        epoch: pending.epoch,
        server: pending.server,
        email: pending.email,
        password: pending.password,
        challenge_token: pending.challenge_token,
        code,
    });
}

fn open_versions(c: &mut Controller, app: &App, node_id: String) {
    clear_selection(c);
    let ui = app.global::<AccountUI>();
    let node = c.state.nodes.iter().find(|node| node.node_id == node_id).cloned();
    let Some(node) = node else {
        ui.set_panel(AccountPanel::Versions);
        ui.set_versions_title("Version history".into());
        ui.set_versions(ModelRc::default());
        ui.set_message("That file is no longer there. Refresh and try again.".into());
        ui.set_failed(true);
        ui.set_busy(false);
        return;
    };
    ui.set_panel(AccountPanel::Versions);
    ui.set_versions_title(node.name.into());
    ui.set_versions(ModelRc::default());
    ui.set_message("Loading versions…".into());
    ui.set_failed(false);
    ui.set_busy(true);
    request_versions(c.epoch, node_id, String::new());
}

fn request_versions(epoch: u64, node_id: String, notice: String) {
    let req = VERSIONS_ID.fetch_add(1, Ordering::SeqCst) + 1;
    send(Job::ListVersions { epoch, req, node_id, notice });
}

fn restore_version(c: &mut Controller, app: &App, node_id: String, version: String) {
    let ui = app.global::<AccountUI>();
    if ui.get_busy() {
        return;
    }
    let Ok(version) = version.trim().parse::<u64>() else {
        ui.set_message("That version number was not valid. Refresh and try again.".into());
        ui.set_failed(true);
        return;
    };
    ui.set_busy(true);
    ui.set_message(format!("Restoring version {version}…").into());
    ui.set_failed(false);
    send(Job::RestoreVersion { epoch: c.epoch, node_id, version });
}

fn open_devices(c: &mut Controller, app: &App) {
    clear_selection(c);
    let ui = app.global::<AccountUI>();
    ui.set_panel(AccountPanel::Devices);
    ui.set_devices(ModelRc::default());
    ui.set_confirm_device_id("".into());
    ui.set_confirm_device_title("".into());
    ui.set_message("Loading devices…".into());
    ui.set_failed(false);
    ui.set_busy(true);
    request_devices(c.epoch, String::new());
}

fn request_devices(epoch: u64, notice: String) {
    let req = DEVICES_ID.fetch_add(1, Ordering::SeqCst) + 1;
    send(Job::ListDevices { epoch, req, notice });
}

fn sign_out_device(c: &mut Controller, app: &App, device_id: String) {
    let ui = app.global::<AccountUI>();
    if ui.get_busy() {
        return;
    }
    let title = ui.get_confirm_device_title().to_string();
    ui.set_confirm_device_id("".into());
    ui.set_confirm_device_title("".into());
    ui.set_busy(true);
    ui.set_message(if title.is_empty() {
        "Signing out the device…".into()
    } else {
        format!("Signing out {title}…").into()
    });
    ui.set_failed(false);
    send(Job::SignOutDevice { epoch: c.epoch, device_id, title });
}

fn open_change_password(c: &mut Controller, app: &App) {
    clear_selection(c);
    let ui = app.global::<AccountUI>();
    ui.set_panel(AccountPanel::Password);
    ui.set_current_password("".into());
    ui.set_new_password("".into());
    ui.set_confirm_password("".into());
    ui.set_message("".into());
    ui.set_failed(false);
    ui.set_busy(false);
}

fn change_password_now(c: &mut Controller, app: &App) {
    let ui = app.global::<AccountUI>();
    if ui.get_busy() {
        return;
    }
    let current = ui.get_current_password().to_string();
    let new = ui.get_new_password().to_string();
    let confirm = ui.get_confirm_password().to_string();
    if let Err(message) = validate_password_change(&current, &new, &confirm) {
        ui.set_message(message.into());
        ui.set_failed(true);
        return;
    }
    let email = app.get_email().trim().to_string();
    ui.set_busy(true);
    ui.set_message("Changing your password…".into());
    ui.set_failed(false);
    send(Job::ChangePassword { epoch: c.epoch, email, current, new });
}

fn validate_password_change(
    current: &str,
    new: &str,
    confirm: &str,
) -> Result<(), &'static str> {
    if current.is_empty() {
        return Err("Enter your current password.");
    }
    if new.len() < 8 {
        return Err("Use at least 8 characters for the new password.");
    }
    if new != confirm {
        return Err("The two new passwords are not the same.");
    }
    if new == current {
        return Err("Choose a new password that is different from the current one.");
    }
    Ok(())
}

fn open_move(c: &mut Controller, app: &App, node_id: String) {
    clear_selection(c);
    let ui = app.global::<AccountUI>();
    let node = c.state.nodes.iter().find(|node| node.node_id == node_id).cloned();
    let Some(node) = node else {
        c.state.status = "That item is no longer there. Refresh and try again.".into();
        return;
    };
    let from = node.parent_id.clone().unwrap_or_default();
    let folders = move_folders(&c.state.nodes, &node);
    ui.set_panel(AccountPanel::Move);
    ui.set_move_node_id(node.node_id.into());
    ui.set_move_title(node.name.into());
    ui.set_move_from(from.clone().into());
    ui.set_move_destination(from.into());
    ui.set_folders(ModelRc::new(VecModel::from(folders)));
    ui.set_message("".into());
    ui.set_failed(false);
    ui.set_busy(false);
}

fn confirm_move(c: &mut Controller, app: &App, node_id: String, parent_id: String) {
    let ui = app.global::<AccountUI>();
    if ui.get_busy() {
        return;
    }
    if parent_id.as_str() == ui.get_move_from().as_str() {
        ui.set_message("It is already in that folder.".into());
        ui.set_failed(true);
        return;
    }
    let parent = if parent_id.is_empty() { None } else { Some(parent_id) };
    ui.set_busy(true);
    ui.set_message("Moving…".into());
    ui.set_failed(false);
    send(Job::Move { epoch: c.epoch, node_id, parent_id: parent });
}

fn open_two_step(c: &mut Controller, app: &App) {
    clear_selection(c);
    let ui = app.global::<AccountUI>();
    ui.set_panel(AccountPanel::TwoStep);
    ui.set_two_step_enabled(false);
    ui.set_two_step_ready(false);
    ui.set_two_step_stage(0);
    ui.set_two_step_summary("Checking…".into());
    ui.set_two_step_secret("".into());
    ui.set_two_step_uri("".into());
    ui.set_two_step_password("".into());
    ui.set_two_step_code("".into());
    ui.set_backup_codes(ModelRc::default());
    ui.set_message("Loading…".into());
    ui.set_failed(false);
    ui.set_busy(true);
    request_two_step_status(c.epoch);
}

fn request_two_step_status(epoch: u64) {
    let req = TWOSTEP_ID.fetch_add(1, Ordering::SeqCst) + 1;
    send(Job::TwoStepStatus { epoch, req });
}

fn two_step_begin(c: &mut Controller, app: &App) {
    let ui = app.global::<AccountUI>();
    if ui.get_busy() {
        return;
    }
    let password = ui.get_two_step_password().to_string();
    if password.is_empty() {
        ui.set_message("Enter your current password.".into());
        ui.set_failed(true);
        return;
    }
    let email = app.get_email().trim().to_string();
    let req = TWOSTEP_ID.fetch_add(1, Ordering::SeqCst) + 1;
    ui.set_busy(true);
    ui.set_message("Starting setup…".into());
    ui.set_failed(false);
    send(Job::TwoStepStart { epoch: c.epoch, req, email, password });
}

fn two_step_setup_confirm(c: &mut Controller, app: &App) {
    let ui = app.global::<AccountUI>();
    if ui.get_busy() {
        return;
    }
    let code = ui.get_two_step_code().trim().to_string();
    if code.is_empty() {
        ui.set_message("Enter the code from your authenticator app.".into());
        ui.set_failed(true);
        return;
    }
    let req = TWOSTEP_ID.fetch_add(1, Ordering::SeqCst) + 1;
    ui.set_busy(true);
    ui.set_message("Checking the code…".into());
    ui.set_failed(false);
    send(Job::TwoStepConfirm { epoch: c.epoch, req, code });
}

fn two_step_disable(c: &mut Controller, app: &App) {
    let ui = app.global::<AccountUI>();
    if ui.get_busy() {
        return;
    }
    let password = ui.get_two_step_password().to_string();
    let code = ui.get_two_step_code().trim().to_string();
    if password.is_empty() {
        ui.set_message("Enter your current password.".into());
        ui.set_failed(true);
        return;
    }
    if code.is_empty() {
        ui.set_message("Enter an authenticator or backup code.".into());
        ui.set_failed(true);
        return;
    }
    let email = app.get_email().trim().to_string();
    let req = TWOSTEP_ID.fetch_add(1, Ordering::SeqCst) + 1;
    ui.set_busy(true);
    ui.set_message("Turning off two-step sign-in…".into());
    ui.set_failed(false);
    send(Job::TwoStepDisable { epoch: c.epoch, req, email, password, code });
}

fn two_step_saved(_c: &mut Controller, app: &App) {
    let ui = app.global::<AccountUI>();
    if ui.get_busy() {
        return;
    }
    ui.set_backup_codes(ModelRc::default());
    ui.set_two_step_secret("".into());
    ui.set_two_step_uri("".into());
    ui.set_two_step_stage(0);
    ui.set_message("".into());
    ui.set_failed(false);
}

fn two_step_share_setup(_c: &mut Controller, app: &App) {
    let ui = app.global::<AccountUI>();
    let text = format!("{}\n{}", ui.get_two_step_secret(), ui.get_two_step_uri());
    if let Err(error) = platform::share_text(&text) {
        ui.set_message(error.into());
        ui.set_failed(true);
    }
}

fn two_step_share_codes(_c: &mut Controller, app: &App) {
    let ui = app.global::<AccountUI>();
    let model = ui.get_backup_codes();
    let codes: Vec<String> = slint::Model::iter(&model)
        .map(|code| code.to_string())
        .collect();
    if let Err(error) = platform::share_text(&codes.join("\n")) {
        ui.set_message(error.into());
        ui.set_failed(true);
    }
}

fn sign_out_expired(c: &mut Controller, app: &App) {
    reset_ui(app);
    c.sign_out("Please sign in again.");
}

fn expired(error: &DriveError) -> bool {
    matches!(error, DriveError::Unauthorized { .. })
}

fn clear_selection(c: &mut Controller) {
    c.state.selected = None;
    *c.selected.lock().unwrap() = None;
}

fn move_folders(nodes: &[NodeSummary], moving: &NodeSummary) -> Vec<AccountFolder> {
    let mut excluded = HashSet::new();
    excluded.insert(moving.node_id.clone());
    if moving.is_dir {
        let mut frontier = vec![moving.node_id.clone()];
        while let Some(parent) = frontier.pop() {
            for child in nodes.iter().filter(|node| {
                node.is_dir && node.parent_id.as_deref() == Some(parent.as_str())
            }) {
                if excluded.insert(child.node_id.clone()) {
                    frontier.push(child.node_id.clone());
                }
            }
        }
    }
    let mut folders = vec![AccountFolder {
        folder_id: String::new().into(),
        title: "Drive".into(),
        depth: 0.0,
    }];
    add_folders(None, 1.0, nodes, &excluded, &mut folders);
    folders
}

fn add_folders(
    parent: Option<&str>,
    depth: f32,
    nodes: &[NodeSummary],
    excluded: &HashSet<String>,
    out: &mut Vec<AccountFolder>,
) {
    let mut children: Vec<&NodeSummary> = nodes
        .iter()
        .filter(|node| {
            node.is_dir
                && !excluded.contains(&node.node_id)
                && node.parent_id.as_deref() == parent
        })
        .collect();
    children.sort_by_cached_key(|node| node.name.to_lowercase());
    for child in children {
        out.push(AccountFolder {
            folder_id: child.node_id.clone().into(),
            title: child.name.clone().into(),
            depth,
        });
        add_folders(Some(child.node_id.as_str()), depth + 1.0, nodes, excluded, out);
    }
}

fn version_rows(versions: &[FileVersion], node_id: &str) -> Vec<AccountVersion> {
    let now = now_secs();
    versions
        .iter()
        .map(|version| AccountVersion {
            node_id: node_id.to_string().into(),
            version: version.version.to_string().into(),
            title: format!("Version {}", version.version).into(),
            detail: format!(
                "{} · {} · replaced {}",
                version.name,
                size_text(version.size_bytes),
                relative_time(now, version.replaced_at)
            )
            .into(),
        })
        .collect()
}

fn device_rows(devices: &[DeviceSummary]) -> Vec<AccountDevice> {
    let now = now_secs();
    devices
        .iter()
        .map(|device| {
            let name = device
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty());
            let title = match name {
                Some(name) => name.to_string(),
                None if device.is_current => "This device".to_string(),
                None => "Unnamed device".to_string(),
            };
            let mut detail = String::new();
            if let Some(platform) = device
                .platform
                .as_deref()
                .map(str::trim)
                .filter(|platform| !platform.is_empty())
            {
                detail.push_str(platform);
                detail.push_str(" · ");
            }
            detail.push_str(&format!("signed in {}", relative_time(now, device.created_at)));
            if let Some(last_used) = device.last_used_at {
                detail.push_str(&format!(" · last used {}", relative_time(now, last_used)));
            }
            AccountDevice {
                device_id: device.device_id.clone().into(),
                title: title.into(),
                detail: detail.into(),
                is_current: device.is_current,
            }
        })
        .collect()
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
        .unwrap_or(0)
}

fn relative_time(now: i64, at: i64) -> String {
    let seconds = now.saturating_sub(at);
    if seconds < 60 {
        return "just now".into();
    }
    let (count, unit) = if seconds < 3600 {
        (seconds / 60, "minute")
    } else if seconds < 86_400 {
        (seconds / 3600, "hour")
    } else if seconds < 30 * 86_400 {
        (seconds / 86_400, "day")
    } else if seconds < 365 * 86_400 {
        (seconds / (30 * 86_400), "month")
    } else {
        (seconds / (365 * 86_400), "year")
    };
    let unit = if count == 1 { unit.to_string() } else { format!("{unit}s") };
    format!("{count} {unit} ago")
}

fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, parent: Option<&str>, name: &str, is_dir: bool) -> NodeSummary {
        NodeSummary {
            node_id: id.into(),
            parent_id: parent.map(Into::into),
            is_dir,
            name: name.into(),
            path: String::new(),
            size_bytes: 1,
            mime_type: String::new(),
            version: 1,
            updated_at: 0,
        }
    }

    #[test]
    fn move_folders_exclude_the_moved_folder_and_its_contents() {
        let nodes = vec![
            node("beta", None, "Beta", true),
            node("alpha", None, "alpha", true),
            node("child", Some("alpha"), "Child", true),
            node("grand", Some("child"), "Grand", true),
            node("file", Some("alpha"), "report.pdf", false),
        ];
        let moving = nodes[1].clone();
        let rows = move_folders(&nodes, &moving);
        let titles: Vec<String> = rows.iter().map(|row| row.title.to_string()).collect();
        assert_eq!(titles, ["Drive", "Beta"]);
        assert_eq!(rows[0].depth, 0.0);
        assert_eq!(rows[1].depth, 1.0);
    }

    #[test]
    fn move_folders_keep_other_folders_and_nesting_in_order() {
        let nodes = vec![
            node("beta", None, "Beta", true),
            node("alpha", None, "alpha", true),
            node("child", Some("alpha"), "Child", true),
            node("grand", Some("child"), "Grand", true),
            node("file", Some("alpha"), "report.pdf", false),
        ];
        let moving = nodes[4].clone();
        let rows = move_folders(&nodes, &moving);
        let listed: Vec<(String, f32)> = rows
            .iter()
            .map(|row| (row.title.to_string(), row.depth))
            .collect();
        assert_eq!(
            listed,
            [
                ("Drive".to_string(), 0.0),
                ("alpha".to_string(), 1.0),
                ("Child".to_string(), 2.0),
                ("Grand".to_string(), 3.0),
                ("Beta".to_string(), 1.0),
            ]
        );
    }

    #[test]
    fn password_change_checks_every_field() {
        assert_eq!(
            validate_password_change("", "newpassword", "newpassword"),
            Err("Enter your current password.")
        );
        assert_eq!(
            validate_password_change("oldpassword", "short", "short"),
            Err("Use at least 8 characters for the new password.")
        );
        assert_eq!(
            validate_password_change("oldpassword", "newpassword", "different"),
            Err("The two new passwords are not the same.")
        );
        assert_eq!(
            validate_password_change("oldpassword", "oldpassword", "oldpassword"),
            Err("Choose a new password that is different from the current one.")
        );
        assert_eq!(
            validate_password_change("oldpassword", "newpassword", "newpassword"),
            Ok(())
        );
    }

    #[test]
    fn times_are_shown_in_plain_words() {
        assert_eq!(relative_time(100, 90), "just now");
        assert_eq!(relative_time(100, 40), "1 minute ago");
        assert_eq!(relative_time(8000, 800), "2 hours ago");
        assert_eq!(relative_time(4 * 86_400, 0), "4 days ago");
        assert_eq!(size_text(12), "12 bytes");
        assert_eq!(size_text(1536), "1.5 KB");
    }

    #[test]
    fn a_wrong_code_says_to_try_again() {
        let message = code_error(&DriveError::Unauthorized {
            message: "unauthorized".into(),
        });
        assert!(message.contains("code is not right"));
        assert_eq!(
            code_error(&DriveError::Network { message: "offline".into() }),
            plain(&DriveError::Network { message: "offline".into() })
        );
    }
}
