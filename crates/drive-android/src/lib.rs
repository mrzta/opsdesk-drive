#![allow(dead_code)]

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use drive_ffi::{
    account::{create_recovery_key, recover_account},
    register_account, sign_in_account, AuthSessionInfo, DriveClient, NodeSummary, TrashItem,
};
use serde::{Deserialize, Serialize};
use slint::{ModelRc, StandardListViewItem, VecModel};

slint::include_modules!();

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredSession {
    server: String,
    token: String,
    kek: String,
    #[serde(default)]
    android_encrypted: bool,
}

static PICKED_FILE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn picked_slot() -> &'static Mutex<Option<String>> {
    PICKED_FILE.get_or_init(|| Mutex::new(None))
}

#[cfg(target_os = "android")]
fn jni_string_call(method: &str, plain: &str) -> Result<String, String> {
    use jni::objects::{JObject, JString, JValue};

    let context = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) }
        .map_err(|e| format!("JavaVM: {e}"))?;
    let mut env = vm.attach_current_thread().map_err(|e| format!("JNI attach: {e}"))?;
    let class_name = "com/opsdesk/drive/OpsDeskDriveBridge";
    let class = env.find_class(class_name).map_err(|e| format!("JNI class: {e}"))?;
    let signature = "(Ljava/lang/String;)Ljava/lang/String;";
    let method_id = env
        .get_static_method_id(&class, method, signature)
        .map_err(|e| format!("JNI method {method}: {e}"))?;
    let input = env.new_string(plain).map_err(|e| format!("JNI string: {e}"))?;
    let result = env
        .call_static_method(&class, method_id, &[JValue::Object(&JObject::from(input))])
        .map_err(|e| format!("JNI call {method}: {e}"))?;
    let obj = result.l().map_err(|e| format!("JNI object: {e}"))?;
    let output = JString::from(obj);
    let value = env.get_string(&output).map_err(|e| format!("JNI output: {e}"))?;
    Ok(value.into())
}

#[cfg(not(target_os = "android"))]
fn jni_string_call(_method: &str, _plain: &str) -> Result<String, String> {
    Err("Keystore bridge is only available on Android".to_string())
}

fn session_path() -> PathBuf {
    if let Ok(dir) = std::env::var("OPS_DESK_DRIVE_HOME") {
        return PathBuf::from(dir).join("session.json");
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir())
        .join(".opsdesk-drive")
        .join("session.json")
}

fn android_session_path() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        if let Ok(dir) = std::env::var("TMPDIR") {
            return PathBuf::from(dir).join("session.json");
        }
    }
    session_path()
}

fn load_session() -> Option<StoredSession> {
    let path = if cfg!(target_os = "android") { android_session_path() } else { session_path() };
    let raw = fs::read_to_string(path).ok()?;
    let mut session: StoredSession = serde_json::from_str(&raw).ok()?;
    if cfg!(target_os = "android") && session.android_encrypted {
        session.token = jni_string_call("decryptSecret", &session.token).ok()?;
        session.kek = jni_string_call("decryptSecret", &session.kek).ok()?;
    }
    Some(session)
}

fn save_session(session: &StoredSession) -> Result<(), String> {
    let path = if cfg!(target_os = "android") { android_session_path() } else { session_path() };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut persisted = session.clone();
    if cfg!(target_os = "android") {
        persisted.token = jni_string_call("encryptSecret", &session.token)?;
        persisted.kek = jni_string_call("encryptSecret", &session.kek)?;
        persisted.android_encrypted = true;
    }
    fs::write(path, serde_json::to_string(&persisted).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}

fn clear_session() {
    let path = if cfg!(target_os = "android") { android_session_path() } else { session_path() };
    let _ = fs::remove_file(path);
}

fn cache_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    if let Ok(dir) = std::env::var("TMPDIR") {
        return PathBuf::from(dir);
    }
    std::env::temp_dir()
}

#[cfg(target_os = "android")]
fn call_android_void(method: &str, value: &str) -> Result<(), String> {
    use jni::objects::{JObject, JString, JValue};
    let context = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) }.map_err(|e| e.to_string())?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let class = env.find_class("com/opsdesk/drive/OpsDeskDriveBridge").map_err(|e| e.to_string())?;
    let method_id = env
        .get_static_method_id(&class, method, "(Ljava/lang/String;)V")
        .map_err(|e| e.to_string())?;
    let input: JString = env.new_string(value).map_err(|e| e.to_string())?;
    env.call_static_method(&class, method_id, &[JValue::Object(&JObject::from(input))])
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(not(target_os = "android"))]
fn call_android_void(_method: &str, _value: &str) -> Result<(), String> {
    Ok(())
}

pub fn run() {
    let app = App::new().expect("create Slint UI");
    let nodes: Arc<Mutex<Vec<NodeSummary>>> = Arc::new(Mutex::new(Vec::new()));
    let trash: Arc<Mutex<Vec<TrashItem>>> = Arc::new(Mutex::new(Vec::new()));
    let selected: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));
    let client: Arc<Mutex<Option<Arc<DriveClient>>>> = Arc::new(Mutex::new(None));
    let parent: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    if let Some(saved) = load_session()
        && let Ok(drive) = DriveClient::from_session(saved.server.clone(), saved.token, saved.kek)
    {
        *client.lock().unwrap() = Some(drive);
        app.set_signed_in(true);
    }

    let weak = app.as_weak();
    let client_cb = client.clone();
    let nodes_cb = nodes.clone();
    let parent_cb = parent.clone();
    app.on_sign_in(move || {
        let app = weak.unwrap();
        let server = app.get_server().to_string();
        let email = app.get_email().to_string();
        let password = app.get_password().to_string();
        app.set_status("Signing in...".into());
        let weak = app.as_weak();
        let client_cb = client_cb.clone();
        let nodes_cb = nodes_cb.clone();
        let parent_cb = parent_cb.clone();
        std::thread::spawn(move || {
            let result = sign_in_account(server.clone(), email.clone(), password.clone());
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(auth) => finish_auth(&app, &client_cb, &nodes_cb, &parent_cb, server, auth),
                Err(e) => app.set_status(format!("Sign in failed: {e}").into()),
            });
        });
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let nodes_cb = nodes.clone();
    let parent_cb = parent.clone();
    app.on_register(move || {
        let app = weak.unwrap();
        let server = app.get_server().to_string();
        let email = app.get_email().to_string();
        let password = app.get_password().to_string();
        app.set_status("Creating account...".into());
        let weak = app.as_weak();
        let client_cb = client_cb.clone();
        let nodes_cb = nodes_cb.clone();
        let parent_cb = parent_cb.clone();
        std::thread::spawn(move || {
            let result = register_account(server.clone(), email.clone(), password.clone());
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(auth) => {
                    let key_token = auth.session_token.clone();
                    finish_auth(&app, &client_cb, &nodes_cb, &parent_cb, server.clone(), auth);
                    let weak_key = app.as_weak();
                    let key_server = server;
                    let key_email = email;
                    let key_password = password;
                    std::thread::spawn(move || {
                        let result = create_recovery_key(
                            key_server,
                            key_token,
                            key_email,
                            key_password,
                        );
                        let _ = weak_key.upgrade_in_event_loop(move |app| match result {
                            Ok(key) => {
                                app.set_recovery_key(key.into());
                                app.set_status("Account created; recovery key shown once".into());
                            }
                            Err(e) => app.set_status(format!("Account created; recovery key unavailable: {e}").into()),
                        });
                    });
                }
                Err(e) => app.set_status(format!("Registration failed: {e}").into()),
            });
        });
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let nodes_cb = nodes.clone();
    let parent_cb = parent.clone();
    app.on_create_folder(move || {
        let app = weak.unwrap();
        let name = app.get_folder_name();
        let parent = parent_cb.lock().unwrap().clone();
        let Some(drive) = client_cb.lock().unwrap().clone() else { return; };
        app.set_status("Creating folder...".into());
        let weak = app.as_weak();
        let client_cb_thread = client_cb.clone();
        let nodes_cb_thread = nodes_cb.clone();
        let parent_cb_thread = parent_cb.clone();
        std::thread::spawn(move || {
            let result = drive.create_folder(name.to_string(), parent);
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(_) => {
                    app.set_folder_name("".into());
                    app.set_status("Folder created".into());
                    refresh_ui(&app, &client_cb_thread, &nodes_cb_thread, &parent_cb_thread);
                }
                Err(e) => app.set_status(format!("Could not create folder: {e}").into()),
            });
        });
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let nodes_cb = nodes.clone();
    let parent_cb = parent.clone();
    let selected_cb = selected.clone();
    app.on_rename_selected(move || {
        let app = weak.unwrap();
        let name = app.get_rename_name();
        let selected = selected_cb.lock().unwrap().clone();
        let Some(index) = selected else { app.set_status("Select an item first".into()); return; };
        let Some(drive) = client_cb.lock().unwrap().clone() else { return; };
        let Some(node) = nodes_cb.lock().unwrap().get(index).cloned() else { return; };
        app.set_status("Renaming...".into());
        let weak = app.as_weak();
        let client_cb_thread = client_cb.clone();
        let nodes_cb_thread = nodes_cb.clone();
        let parent_cb_thread = parent_cb.clone();
        std::thread::spawn(move || {
            let result = drive.rename_node(node.node_id, name.to_string(), node.parent_id);
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(_) => {
                    app.set_rename_name("".into());
                    app.set_status("Renamed".into());
                    refresh_ui(&app, &client_cb_thread, &nodes_cb_thread, &parent_cb_thread);
                }
                Err(e) => app.set_status(format!("Could not rename: {e}").into()),
            });
        });
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let nodes_cb = nodes.clone();
    let selected_cb = selected.clone();
    let parent_cb = parent.clone();
    app.on_trash_selected(move || {
        let app = weak.unwrap();
        let selected = selected_cb.lock().unwrap().clone();
        let Some(index) = selected else { app.set_status("Select an item first".into()); return; };
        let Some(drive) = client_cb.lock().unwrap().clone() else { return; };
        let Some(node) = nodes_cb.lock().unwrap().get(index).cloned() else { return; };
        app.set_status("Moving to Trash...".into());
        let weak = app.as_weak();
        let nodes_cb_thread = nodes_cb.clone();
        let parent_cb = parent_cb.clone();
        let client_cb_thread = client_cb.clone();
        std::thread::spawn(move || {
            let result = drive.delete_node(node.node_id);
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(_) => {
                    app.set_status("Moved to Trash".into());
                    refresh_ui(&app, &client_cb_thread, &nodes_cb_thread, &parent_cb);
                }
                Err(e) => app.set_status(format!("Could not trash item: {e}").into()),
            });
        });
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let trash_cb = trash.clone();
    app.on_show_trash(move || {
        let app = weak.unwrap();
        app.set_trash_screen(true);
        app.set_status("Loading Trash...".into());
        let Some(drive) = client_cb.lock().unwrap().clone() else { return; };
        let weak = app.as_weak();
        let trash_cb_thread = trash_cb.clone();
        std::thread::spawn(move || {
            let result = drive.list_trash();
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(items) => {
                    let values: Vec<StandardListViewItem> = items.iter().map(|item| {
                        StandardListViewItem::from(slint::format!("{}  {}", item.name, item.path))
                    }).collect();
                    app.set_trash_nodes(ModelRc::new(VecModel::from(values)));
                    *trash_cb_thread.lock().unwrap() = items;
                    app.set_status("".into());
                }
                Err(e) => app.set_status(format!("Could not list Trash: {e}").into()),
            });
        });
    });

    let weak = app.as_weak();
    app.on_show_drive(move || weak.unwrap().set_trash_screen(false));

    let weak = app.as_weak();
    app.on_trash_item_selected(move |index| {
        weak.unwrap().set_trash_selected_index(index);
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let trash_cb = trash.clone();
    app.on_restore_trash(move || {
        let app = weak.unwrap();
        let index = app.get_trash_selected_index() as usize;
        let Some(drive) = client_cb.lock().unwrap().clone() else { return; };
        let Some(item) = trash_cb.lock().unwrap().get(index).cloned() else { app.set_status("Select an item first".into()); return; };
        let weak = app.as_weak();
        std::thread::spawn(move || {
            let result = drive.restore_from_trash(item.node_id, true);
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(_) => app.set_status("Restored".into()),
                Err(e) => app.set_status(format!("Could not restore: {e}").into()),
            });
        });
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let trash_cb = trash.clone();
    app.on_delete_trash(move || {
        let app = weak.unwrap();
        let index = app.get_trash_selected_index() as usize;
        let Some(drive) = client_cb.lock().unwrap().clone() else { return; };
        let Some(item) = trash_cb.lock().unwrap().get(index).cloned() else { app.set_status("Select an item first".into()); return; };
        let weak = app.as_weak();
        std::thread::spawn(move || {
            let result = drive.delete_forever(item.node_id);
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(_) => app.set_status("Permanently deleted".into()),
                Err(e) => app.set_status(format!("Could not delete permanently: {e}").into()),
            });
        });
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let nodes_cb = nodes.clone();
    let selected_cb = selected.clone();
    app.on_share_selected(move || {
        let app = weak.unwrap();
        let Some(index) = selected_cb.lock().unwrap().clone() else { app.set_status("Select a file first".into()); return; };
        let Some(drive) = client_cb.lock().unwrap().clone() else { return; };
        let Some(node) = nodes_cb.lock().unwrap().get(index).cloned() else { return; };
        let weak = app.as_weak();
        std::thread::spawn(move || {
            let result = drive.share_file(node.node_id, None);
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(share) => {
                    let _ = call_android_void("shareText", &share.url);
                    app.set_status("Share link ready".into());
                }
                Err(e) => app.set_status(format!("Could not share: {e}").into()),
            });
        });
    });

    let weak = app.as_weak();
    app.on_forgot_password(move || {
        let app = weak.unwrap();
        app.set_status("Enter recovery email, recovery key and new password".into());
    });

    let weak = app.as_weak();
    app.on_recover_password(move || {
        let app = weak.unwrap();
        let server = app.get_server();
        let email = app.get_recovery_email();
        let key = app.get_recovery_key();
        let password = app.get_new_password();
        app.set_status("Resetting password...".into());
        let weak = app.as_weak();
        std::thread::spawn(move || {
            let result = recover_account(server.to_string(), email.to_string(), key.to_string(), password.to_string());
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(_) => app.set_status("Password reset; sign in with the new password".into()),
                Err(e) => app.set_status(format!("Recovery failed: {e}").into()),
            });
        });
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    app.on_sign_out(move || {
        clear_session();
        *client_cb.lock().unwrap() = None;
        let app = weak.unwrap();
        app.set_signed_in(false);
        app.set_password("".into());
        app.set_status("Signed out".into());
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let nodes_cb = nodes.clone();
    let parent_cb = parent.clone();
    app.on_refresh(move || {
        let weak = weak.clone();
        let client_cb = client_cb.clone();
        let nodes_cb = nodes_cb.clone();
        let parent_cb = parent_cb.clone();
        std::thread::spawn(move || refresh_thread(weak, client_cb, nodes_cb, parent_cb));
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let nodes_cb = nodes.clone();
    let parent_cb = parent.clone();
    let selected_cb = selected.clone();
    app.on_open_folder(move |index| {
        let app = weak.unwrap();
        let index = index as usize;
        *selected_cb.lock().unwrap() = Some(index);
        let node = nodes_cb.lock().unwrap().get(index).cloned();
        if let Some(node) = &node
            && node.is_dir
        {
            *parent_cb.lock().unwrap() = Some(node.node_id.clone());
            app.set_path_label(node.name.clone().into());
            refresh_ui(&app, &client_cb, &nodes_cb, &parent_cb);
        } else if let Some(node) = node {
            let app_weak = app.as_weak();
            let client = client_cb.clone();
            std::thread::spawn(move || open_or_download_thread(app_weak, client, node));
        }
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let nodes_cb = nodes.clone();
    let parent_cb = parent.clone();
    app.on_go_up(move || {
        let app = weak.unwrap();
        *parent_cb.lock().unwrap() = None;
        app.set_path_label("Drive".into());
        refresh_ui(&app, &client_cb, &nodes_cb, &parent_cb);
    });

    let weak = app.as_weak();
    let client_cb = client.clone();
    let nodes_cb = nodes.clone();
    let parent_cb = parent.clone();
    app.on_upload(move || {
        let app = weak.unwrap();
        #[cfg(target_os = "android")]
        let _ = call_android_void("pickFile", "");
        #[cfg(not(target_os = "android"))]
        if let Some(path) = rfd::FileDialog::new().pick_file()
            && let Some(drive) = client_cb.lock().unwrap().clone()
        {
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            let parent = parent_cb.lock().unwrap().clone();
            let weak = app.as_weak();
            let client_cb_thread = client_cb.clone();
            let nodes_cb_thread = nodes_cb.clone();
            let parent_cb_thread = parent_cb.clone();
            std::thread::spawn(move || upload_thread(
                weak,
                drive,
                path.to_string_lossy().to_string(),
                name,
                parent,
                client_cb_thread,
                nodes_cb_thread,
                parent_cb_thread,
            ));
        }
        #[cfg(target_os = "android")]
        app.set_status("Choose a file to upload".into());
    });

    #[cfg(target_os = "android")]
    {
        let weak = app.as_weak();
        let client_cb = client.clone();
        let nodes_cb = nodes.clone();
        let parent_cb = parent.clone();
        let picker_timer = slint::Timer::default();
        picker_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), move || {
            let app = weak.unwrap();
            if let Some(path) = picked_slot().lock().unwrap().take()
                && let Some(drive) = client_cb.lock().unwrap().clone()
            {
                let name = PathBuf::from(&path).file_name().unwrap_or_default().to_string_lossy().to_string();
                let parent = parent_cb.lock().unwrap().clone();
                let weak = app.as_weak();
                let client_cb_thread = client_cb.clone();
                let nodes_cb_thread = nodes_cb.clone();
                let parent_cb_thread = parent_cb.clone();
                std::thread::spawn(move || upload_thread(
                    weak,
                    drive,
                    path,
                    name,
                    parent,
                    client_cb_thread,
                    nodes_cb_thread,
                    parent_cb_thread,
                ));
            }
        });
    }

    if app.get_signed_in() {
        refresh_ui(&app, &client, &nodes, &parent);
    }
    app.run().expect("run Slint");
}

fn finish_auth(
    app: &App,
    client: &Arc<Mutex<Option<Arc<DriveClient>>>>,
    nodes: &Arc<Mutex<Vec<NodeSummary>>>,
    parent: &Arc<Mutex<Option<String>>>,
    server: String,
    auth: AuthSessionInfo,
) {
    match DriveClient::from_session(server.clone(), auth.session_token.clone(), auth.kek_b64.clone()) {
        Ok(drive) => {
            let stored = StoredSession { server, token: auth.session_token, kek: auth.kek_b64, android_encrypted: false };
            if let Err(e) = save_session(&stored) {
                app.set_status(format!("Could not save session: {e}").into());
                return;
            }
            *client.lock().unwrap() = Some(drive);
            app.set_signed_in(true);
            app.set_password("".into());
            app.set_status("Signed in".into());
            refresh_ui(app, client, nodes, parent);
        }
        Err(e) => app.set_status(format!("Could not start session: {e}").into()),
    }
}

fn refresh_thread(
    weak: slint::Weak<App>,
    client: Arc<Mutex<Option<Arc<DriveClient>>>>,
    nodes: Arc<Mutex<Vec<NodeSummary>>>,
    parent: Arc<Mutex<Option<String>>>,
) {
    let result = client.lock().unwrap().clone().and_then(|drive| {
        let current = parent.lock().unwrap().clone();
        match drive.list_nodes() {
            Ok(all) => Some((all, current)),
            Err(e) => {
                let _ = weak.upgrade_in_event_loop(move |app| {
                    app.set_status(format!("Could not list files: {e}").into());
                });
                None
            }
        }
    });
    if let Some((all, current)) = result {
        let visible: Vec<NodeSummary> = all.into_iter().filter(|n| n.parent_id == current).collect();
        let items: Vec<StandardListViewItem> = visible.iter().map(|n| {
            let label = if n.is_dir { format!("{} /", n.name) } else { format!("{}  ({} bytes)", n.name, n.size_bytes) };
            StandardListViewItem::from(slint::SharedString::from(label))
        }).collect();
        let weak_nodes = nodes.clone();
        let _ = weak.upgrade_in_event_loop(move |app| {
            app.set_nodes(ModelRc::new(VecModel::from(items)));
            *weak_nodes.lock().unwrap() = visible;
            app.set_status("".into());
        });
    }
}

fn refresh_ui(
    app: &App,
    client: &Arc<Mutex<Option<Arc<DriveClient>>>>,
    nodes: &Arc<Mutex<Vec<NodeSummary>>>,
    parent: &Arc<Mutex<Option<String>>>,
) {
    let weak = app.as_weak();
    let (client, nodes, parent) = (client.clone(), nodes.clone(), parent.clone());
    std::thread::spawn(move || refresh_thread(weak, client, nodes, parent));
}

fn open_or_download_thread(
    weak: slint::Weak<App>,
    client: Arc<Mutex<Option<Arc<DriveClient>>>>,
    node: NodeSummary,
) {
    let label = format!("Downloading {}", node.name);
    let _ = weak.upgrade_in_event_loop(move |app| {
        app.set_transfer_active(true);
        app.set_transfer_progress(0.05);
        app.set_transfer_label(label.into());
    });
    let result = client.lock().unwrap().clone().map(|drive| {
        let dest = cache_dir().join(safe_name(&node.name));
        drive.download_file(node.node_id.clone(), dest.to_string_lossy().to_string()).map(|_| dest)
    });
    let _ = weak.upgrade_in_event_loop(move |app| match result {
        Some(Ok(dest)) => {
            app.set_transfer_progress(1.0);
            app.set_transfer_active(false);
            app.set_status(format!("Opened {}", node.name).into());
            let _ = call_android_void("openFile", &dest.to_string_lossy());
        }
        Some(Err(e)) => {
            app.set_transfer_active(false);
            app.set_status(format!("Could not open file: {e}").into());
        }
        None => {
            app.set_transfer_active(false);
            app.set_status("Not signed in".into());
        }
    });
}

fn safe_name(name: &str) -> String {
    name.chars().map(|c| if c.is_control() || c == '/' || c == '\\' { '_' } else { c }).collect()
}

fn upload_thread(
    weak: slint::Weak<App>,
    drive: Arc<DriveClient>,
    path: String,
    name: String,
    parent: Option<String>,
    client: Arc<Mutex<Option<Arc<DriveClient>>>>,
    nodes: Arc<Mutex<Vec<NodeSummary>>>,
    parent_state: Arc<Mutex<Option<String>>>,
) {
    let _ = weak.upgrade_in_event_loop({
        let name = name.clone();
        move |app| {
            app.set_transfer_active(true);
            app.set_transfer_progress(0.05);
            app.set_transfer_label(format!("Uploading {name}").into());
        }
    });
    let result = drive.upload_file(path, name, "".into(), parent, false);
    let _ = weak.upgrade_in_event_loop(move |app| match result {
        Ok(_) => {
            app.set_transfer_progress(1.0);
            app.set_transfer_active(false);
            app.set_status("Upload complete".into());
            refresh_ui(&app, &client, &nodes, &parent_state);
        }
        Err(e) => {
            app.set_transfer_active(false);
            app.set_status(format!("Upload failed: {e}").into());
        }
    });
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_com_opsdesk_drive_OpsDeskDriveBridge_nativeFilePicked(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    path: jni::objects::JString<'_>,
) {
    let mut env = _env;
    if let Ok(value) = env.get_string(&path) {
        let path: String = value.into();
        *picked_slot().lock().unwrap() = Some(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_name_removes_path_separators() {
        assert_eq!(safe_name("../report.pdf"), ".._report.pdf");
    }

    #[test]
    fn stored_session_round_trips() {
        let session = StoredSession {
            server: "https://drive.example".into(),
            token: "token".into(),
            kek: "kek".into(),
            android_encrypted: false,
        };
        let encoded = serde_json::to_string(&session).unwrap();
        let decoded: StoredSession = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.server, session.server);
        assert_eq!(decoded.token, session.token);
    }
}
