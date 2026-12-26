//! Opt-in backup of new photos and videos into the "Camera" folder.
//!
//! Java finds media and schedules work. Rust receives one private copy at a time, encrypts it
//! through drive-ffi, and remembers only media keys and content hashes.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use drive_ffi::{DriveClient, DriveError, NodeSummary};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

use crate::{platform, session, App, PhotoBackup};

const FOLDER: &str = "Camera";
const FOLDER_CHECK: Duration = Duration::from_secs(60);

const OK: i32 = 0;
const ALREADY_DONE: i32 = 1;
const FILE_FAILED: i32 = 2;
const NO_NETWORK: i32 = 3;
const SIGNED_OUT: i32 = 4;

static WANT_ON: AtomicBool = AtomicBool::new(false);
static WANT_MOBILE: AtomicBool = AtomicBool::new(false);
static APPLY: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize)]
struct Config {
    server: String,
    token: String,
    kek: String,
    wifi_only: bool,
    since: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Records {
    #[serde(default)]
    folder_id: Option<String>,
    #[serde(default)]
    done: BTreeMap<String, String>,
}

impl Records {
    fn load(dir: &Path) -> Self {
        fs::read(dir.join("records.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    fn save(&self, dir: &Path) -> Result<(), String> {
        write_json(&dir.join("records.json"), self)
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let raw = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    fs::write(&tmp, raw).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub(crate) fn attach(app: &App) {
    let ui = app.global::<PhotoBackup>();
    ui.set_available(cfg!(target_os = "android"));
    if !cfg!(target_os = "android") {
        return;
    }

    let weak = app.as_weak();
    ui.on_changed(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<PhotoBackup>();
        WANT_ON.store(ui.get_enabled(), Ordering::SeqCst);
        WANT_MOBILE.store(ui.get_mobile_data(), Ordering::SeqCst);
        let weak = app.as_weak();
        std::thread::spawn(move || apply_wanted(weak));
    });

    let weak = app.as_weak();
    std::thread::spawn(move || {
        let Some(dir) = (0..20).find_map(|_| {
            match data_dir() {
                Ok(dir) => Some(dir),
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(250));
                    None
                }
            }
        }) else {
            return;
        };
        if let Some(config) = read_config(&dir) {
            WANT_ON.store(true, Ordering::SeqCst);
            WANT_MOBILE.store(!config.wifi_only, Ordering::SeqCst);
            let _ = weak.upgrade_in_event_loop(move |app| {
                let ui = app.global::<PhotoBackup>();
                ui.set_enabled(true);
                ui.set_mobile_data(!config.wifi_only);
            });
            apply_wanted(weak.clone());
        }
        loop {
            let status = fs::read_to_string(dir.join("status.txt")).unwrap_or_default();
            let shown = weak.upgrade_in_event_loop(move |app| {
                let ui = app.global::<PhotoBackup>();
                if ui.get_enabled() {
                    ui.set_status(status.into());
                }
            });
            if shown.is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    });
}

pub(crate) fn signed_out(app: &App) {
    WANT_ON.store(false, Ordering::SeqCst);
    let ui = app.global::<PhotoBackup>();
    ui.set_enabled(false);
    ui.set_status("".into());
    if cfg!(target_os = "android") {
        let weak = app.as_weak();
        std::thread::spawn(move || apply_wanted(weak));
    }
}

fn apply_wanted(weak: slint::Weak<App>) {
    let _guard = APPLY.lock().unwrap_or_else(|e| e.into_inner());
    let on = WANT_ON.load(Ordering::SeqCst);
    let result = if on {
        turn_on(!WANT_MOBILE.load(Ordering::SeqCst))
    } else {
        turn_off()
    };
    if let Err(e) = result {
        let _ = weak.upgrade_in_event_loop(move |app| {
            let ui = app.global::<PhotoBackup>();
            ui.set_enabled(!on);
            ui.set_status(format!("Could not change photo backup: {e}").into());
        });
    }
}

fn java(command: &str) -> Result<String, String> {
    platform::call("photoBackup", command)
}

fn data_dir() -> Result<PathBuf, String> {
    match java("dir")? {
        dir if dir.is_empty() => Err("the app is still starting".to_string()),
        dir => Ok(PathBuf::from(dir)),
    }
}

fn read_config(dir: &Path) -> Option<Config> {
    serde_json::from_slice(&fs::read(dir.join("config.json")).ok()?).ok()
}

fn turn_on(wifi_only: bool) -> Result<(), String> {
    let dir = data_dir()?;
    let session = session::load_session().ok_or("sign in first")?;
    let since = match read_config(&dir) {
        Some(old) => old.since,
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs(),
    };
    let config = Config {
        server: session.server,
        token: platform::call("encryptSecret", &session.token)?,
        kek: platform::call("encryptSecret", &session.kek)?,
        wifi_only,
        since,
    };
    write_json(&dir.join("config.json"), &config)?;
    java("permission")?;
    java("schedule")?;
    Ok(())
}

fn turn_off() -> Result<(), String> {
    let dir = data_dir()?;
    match fs::remove_file(dir.join("config.json")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    let _ = fs::remove_file(dir.join("status.txt"));
    java("cancel")?;
    Ok(())
}

#[derive(Deserialize)]
struct Request {
    dir: PathBuf,
    key: String,
    upload: Option<Upload>,
}

#[derive(Deserialize)]
struct Upload {
    server: String,
    token: String,
    kek: String,
    path: String,
    name: String,
    mime: String,
}

struct Connection {
    token: String,
    drive: Arc<DriveClient>,
    folder: Option<(String, Instant)>,
}

static CONNECTION: Mutex<Option<Connection>> = Mutex::new(None);

fn handle(request: &str) -> i32 {
    let Ok(request) = serde_json::from_str::<Request>(request) else {
        return FILE_FAILED;
    };
    let mut records = Records::load(&request.dir);
    if records.done.contains_key(&request.key) {
        return ALREADY_DONE;
    }
    let Some(upload) = request.upload else {
        return OK;
    };
    let hash = match send(&upload, &mut records) {
        Ok(hash) => hash,
        Err(error) if already_stored(&error) => String::new(),
        Err(error) => {
            let _ = fs::write(request.dir.join("error.txt"), error.to_string());
            return failure_code(&error);
        }
    };
    records.done.insert(request.key, hash);
    match records.save(&request.dir) {
        Ok(()) => OK,
        Err(_) => FILE_FAILED,
    }
}

fn send(upload: &Upload, records: &mut Records) -> Result<String, DriveError> {
    let mut guard = CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().map(|c| c.token != upload.token).unwrap_or(true) {
        *guard = Some(Connection {
            token: upload.token.clone(),
            drive: DriveClient::from_session(
                upload.server.clone(),
                upload.token.clone(),
                upload.kek.clone(),
            )?,
            folder: None,
        });
    }
    let connection = guard.as_mut().ok_or_else(|| DriveError::Io {
        message: "no connection".to_string(),
    })?;
    let folder = match &connection.folder {
        Some((id, checked)) if checked.elapsed() < FOLDER_CHECK => id.clone(),
        _ => {
            let nodes = connection.drive.list_nodes()?;
            let id = match find_folder(&nodes, records.folder_id.as_deref()) {
                Some(id) => id,
                None => connection.drive.create_folder(FOLDER.to_string(), None)?,
            };
            connection.folder = Some((id.clone(), Instant::now()));
            id
        }
    };
    records.folder_id = Some(folder.clone());
    let result = connection.drive.upload_file(
        upload.path.clone(),
        upload.name.clone(),
        upload.mime.clone(),
        Some(folder),
        true,
    )?;
    Ok(result.blake3_hash)
}

fn find_folder(nodes: &[NodeSummary], remembered: Option<&str>) -> Option<String> {
    let folders = || nodes.iter().filter(|node| node.is_dir);
    folders()
        .find(|node| Some(node.node_id.as_str()) == remembered)
        .or_else(|| folders().find(|node| node.parent_id.is_none() && node.name == FOLDER))
        .map(|node| node.node_id.clone())
}

fn already_stored(error: &DriveError) -> bool {
    match error {
        DriveError::InvalidArgument { message } => {
            message.starts_with("identical content is already stored as")
        }
        DriveError::Server {
            status: 409,
            message,
        } => message.contains("version conflict"),
        _ => false,
    }
}

fn failure_code(error: &DriveError) -> i32 {
    match error {
        DriveError::Network { .. } => NO_NETWORK,
        DriveError::Unauthorized { .. } => SIGNED_OUT,
        _ => FILE_FAILED,
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_opsdesk_drive_PhotoBackupJob_nativeRun<'local>(
    mut env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    request: jni::objects::JString<'local>,
) -> jni::sys::jint {
    env.with_env(|env| -> jni::errors::Result<jni::sys::jint> {
        let request = request.try_to_string(env)?;
        Ok(std::panic::catch_unwind(|| handle(&request)).unwrap_or(FILE_FAILED))
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("photo-backup-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn folder(id: &str, parent: Option<&str>, name: &str) -> NodeSummary {
        NodeSummary {
            node_id: id.into(),
            parent_id: parent.map(Into::into),
            is_dir: true,
            name: name.into(),
            path: String::new(),
            size_bytes: 0,
            mime_type: String::new(),
            version: 1,
            updated_at: 0,
        }
    }

    #[test]
    fn recorded_item_is_not_uploaded_again() {
        let dir = temp_dir();
        let ask = serde_json::json!({ "dir": dir, "key": "7:100:5" }).to_string();
        assert_eq!(handle(&ask), OK);

        let mut records = Records::default();
        records.done.insert("7:100:5".into(), "hash".into());
        records.save(&dir).unwrap();
        assert_eq!(handle(&ask), ALREADY_DONE);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_existing_content_refusals_count_as_stored() {
        let conflict = |message: &str| DriveError::Server {
            status: 409,
            message: message.into(),
        };
        assert!(already_stored(&conflict("version conflict")));
        assert!(!already_stored(&conflict("upload incomplete")));
        assert!(already_stored(&DriveError::InvalidArgument {
            message: "identical content is already stored as 'a.jpg'".into(),
        }));
    }

    #[test]
    fn folder_prefers_remembered_then_camera_at_top() {
        let nodes = [
            folder("nested", Some("x"), FOLDER),
            folder("top", None, FOLDER),
            folder("renamed", None, "Holiday"),
        ];
        assert_eq!(find_folder(&nodes, Some("renamed")).unwrap(), "renamed");
        assert_eq!(find_folder(&nodes, Some("trashed")).unwrap(), "top");
        assert_eq!(find_folder(&nodes[..1], None), None);
    }
}
