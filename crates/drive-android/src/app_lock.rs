//! Optional Android app lock backed by a user-authenticated Keystore key.

use slint::ComponentHandle;
use std::{
    cell::RefCell,
    fs,
    io::Write,
    path::{Path, PathBuf},
    rc::Rc,
};

use drive_ffi::DriveClient;
use serde::{Deserialize, Serialize};

use crate::{
    session::{clear_session, load_session, save_session, StoredSession},
    App,
};

const TIMEOUTS: [u64; 5] = [0, 60, 300, 900, 1800];
const PICKER_GRACE_SECS: u64 = 120;

#[derive(Serialize, Deserialize)]
struct LockFile {
    sealed: String,
    timeout_secs: u64,
}

struct Lifecycle {
    foreground: bool,
    left: Option<(u64, bool)>,
}

impl Lifecycle {
    fn leave(&mut self, now: u64, picking: bool) {
        self.foreground = false;
        self.left.get_or_insert((now, picking));
    }

    fn expired(&mut self, now: u64, timeout_secs: u64) -> bool {
        self.left.take().is_some_and(|(at, picking)| {
            let secs = if picking { timeout_secs.max(PICKER_GRACE_SECS) } else { timeout_secs };
            now.saturating_sub(at) >= secs * 1000
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Prompt {
    Unlock,
    Enable,
    Disable,
}

struct Context {
    app: slint::Weak<App>,
    file: PathBuf,
    lifecycle: RefCell<Lifecycle>,
    prompt: RefCell<Option<Prompt>>,
    now: RefCell<u64>,
}

thread_local! {
    static CONTEXT: RefCell<Option<Rc<Context>>> = const { RefCell::new(None) };
}

fn context() -> Option<Rc<Context>> {
    CONTEXT.with(|c| c.borrow().clone())
}

pub(crate) fn install(app: &App) {
    let Ok(dir) = java("dir", "") else { return };
    if dir.is_empty() {
        return;
    }
    let context = Rc::new(Context {
        app: app.as_weak(),
        file: PathBuf::from(dir).join("lock.json"),
        lifecycle: RefCell::new(Lifecycle { foreground: true, left: None }),
        prompt: RefCell::new(None),
        now: RefCell::new(0),
    });
    CONTEXT.with(|c| *c.borrow_mut() = Some(context.clone()));

    let ui = app.global::<crate::AppLock>();
    ui.set_available(java("available", "").is_ok_and(|v| v == "yes"));
    ui.on_unlock(|| start(Prompt::Unlock));
    ui.on_enable(|| start(Prompt::Enable));
    ui.on_disable(|| start(Prompt::Disable));
    ui.on_sign_out(|| {
        forget();
        crate::update(|controller, _| controller.sign_out(""));
    });
    ui.on_timeout_changed(change_timeout);

    if context.file.exists() {
        clear_session();
        ui.set_enabled(true);
        let index = read(&context.file)
            .and_then(|f| TIMEOUTS.iter().position(|t| *t == f.timeout_secs));
        ui.set_timeout_index(index.unwrap_or(0) as i32);
        lock(&context);
    }
}

pub(crate) fn forget() {
    let Some(context) = context() else { return };
    let _ = fs::remove_file(&context.file);
    let _ = java("forget", "");
    if let Some(app) = context.app.upgrade() {
        let ui = app.global::<crate::AppLock>();
        ui.set_enabled(false);
        ui.set_locked(false);
        ui.set_settings_open(false);
        ui.set_message("".into());
    }
}

fn lock(context: &Context) {
    let Some(app) = context.app.upgrade() else { return };
    crate::update(|controller, app| {
        controller.state.sign_out("");
        controller.drive = None;
        controller.epoch += 1;
        crate::sharing::sign_out(app);
        app.set_password("".into());
        app.set_confirm("".into());
        app.set_given_key("".into());
    });
    let ui = app.global::<crate::AppLock>();
    ui.set_settings_open(false);
    ui.set_message("".into());
    ui.set_locked(true);
    start(Prompt::Unlock);
}

fn start(prompt: Prompt) {
    let Some(context) = context() else { return };
    let Some(app) = context.app.upgrade() else { return };
    if context.prompt.borrow().is_some() {
        return;
    }
    *context.prompt.borrow_mut() = Some(prompt);
    let ui = app.global::<crate::AppLock>();
    ui.set_message("".into());

    let file = context.file.clone();
    std::thread::spawn(move || {
        let request = match prompt {
            Prompt::Enable => match load_session()
                .and_then(|session| serde_json::to_string(&session).ok())
            {
                Some(json) => java("seal", &json),
                None => Err("The saved session could not be read. Sign out and sign in again.".into()),
            },
            Prompt::Unlock | Prompt::Disable => read(&file)
                .map(|file| java("open", &file.sealed))
                .unwrap_or_else(|| Err("The saved session cannot be read. Sign out and sign in again.".into())),
        };
        match request {
            Ok(_) => {}
            Err(error) => post(move |context| finish(context, String::new(), error)),
        }
    });
}

fn finish(context: &Context, data: String, error: String) {
    let Some(prompt) = context.prompt.borrow_mut().take() else { return };
    let Some(app) = context.app.upgrade() else { return };
    let ui = app.global::<crate::AppLock>();
    let result = if error.is_empty() { apply(context, &app, prompt, data) } else { Err(error) };
    match result {
        Ok(()) => context.lifecycle.borrow_mut().left = None,
        Err(error) => {
            ui.set_message(error.into());
            check_expired(context, *context.now.borrow());
        }
    }
}

fn apply(context: &Context, app: &App, prompt: Prompt, data: String) -> Result<(), String> {
    let ui = app.global::<crate::AppLock>();
    match prompt {
        Prompt::Enable => {
            let timeout_secs = TIMEOUTS.get(ui.get_timeout_index() as usize).copied().unwrap_or(0);
            write(&context.file, &LockFile { sealed: data, timeout_secs })?;
            clear_session();
            ui.set_enabled(true);
        }
        Prompt::Disable => {
            let session: StoredSession = serde_json::from_str(&data)
                .map_err(|error| format!("Could not read the saved session: {error}"))?;
            save_session(&session)?;
            forget();
        }
        Prompt::Unlock => {
            let session: StoredSession = serde_json::from_str(&data)
                .map_err(|error| format!("Could not read the saved session: {error}"))?;
            let drive = DriveClient::from_session(session.server, session.token, session.kek)
                .map_err(|error| format!("Could not start the saved session: {error}"))?;
            crate::update(|controller, _| {
                controller.state.signed_in = true;
                controller.drive = Some(drive.clone());
                controller.list();
            });
            ui.set_locked(false);
        }
    }
    Ok(())
}

fn change_timeout() {
    let Some(context) = context() else { return };
    let Some(app) = context.app.upgrade() else { return };
    let ui = app.global::<crate::AppLock>();
    let Some(mut file) = read(&context.file) else { return };
    let Some(secs) = TIMEOUTS.get(ui.get_timeout_index() as usize) else { return };
    file.timeout_secs = *secs;
    if let Err(error) = write(&context.file, &file) {
        ui.set_message(format!("Could not save: {error}").into());
    }
}

fn visibility(context: &Context, visible: bool, picking: bool, now: u64) {
    *context.now.borrow_mut() = now;
    if !visible {
        context.lifecycle.borrow_mut().leave(now, picking);
        return;
    }
    context.lifecycle.borrow_mut().foreground = true;
    if context.prompt.borrow().is_none() {
        check_expired(context, now);
    }
}

fn check_expired(context: &Context, now: u64) {
    let Some(app) = context.app.upgrade() else { return };
    let ui = app.global::<crate::AppLock>();
    let timeout = read(&context.file).map_or(0, |file| file.timeout_secs);
    if context.lifecycle.borrow_mut().expired(now, timeout)
        && ui.get_enabled()
        && !ui.get_locked()
    {
        lock(context);
    }
}

fn read(path: &Path) -> Option<LockFile> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write(path: &Path, file: &LockFile) -> Result<(), String> {
    let json = serde_json::to_vec(file).map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let temp = path.with_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(&temp).and_then(|mut out| out.write_all(&json).and_then(|_| out.sync_all()))
        .map_err(|error| format!("Could not save the lock: {error}"))?;
    fs::rename(&temp, path).map_err(|error| format!("Could not save the lock: {error}"))
}

fn post(action: impl FnOnce(&Context) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(context) = context() {
            action(&context);
        }
    });
}

#[cfg(target_os = "android")]
fn java(op: &str, arg: &str) -> Result<String, String> {
    use jni::{
        jni_sig, jni_str,
        objects::{JClass, JObject, JString, JValue},
        JavaVM,
    };
    let android = ndk_context::android_context();
    let vm = unsafe { JavaVM::from_raw(android.vm().cast()) };
    vm.attach_current_thread(|env| -> jni::errors::Result<String> {
        let app = unsafe { JObject::from_raw(env, android.context().cast()) };
        let loader = env.call_method(
            &app,
            jni_str!("getClassLoader"),
            jni_sig!("()Ljava/lang/ClassLoader;"),
            &[],
        )?.l()?;
        let name = env.new_string("com.opsdesk.drive.AppLock")?;
        let class = env.call_method(
            &loader,
            jni_str!("loadClass"),
            jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
            &[JValue::Object(&name)],
        )?.l()?;
        let class = env.cast_local::<JClass>(class)?;
        let op = env.new_string(op)?;
        let arg = env.new_string(arg)?;
        let result = env.call_static_method(
            &class,
            jni_str!("call"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
            &[JValue::Object(&op), JValue::Object(&arg)],
        )?.l()?;
        env.cast_local::<JString>(result)?.try_to_string(env)
    })
    .map_err(|error| format!("App lock: {error}"))
}

#[cfg(not(target_os = "android"))]
fn java(_op: &str, _arg: &str) -> Result<String, String> {
    Err("App lock is only available on Android".into())
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_opsdesk_drive_AppLock_nativeResult<'local>(
    mut env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    data: jni::objects::JString<'local>,
    error: jni::objects::JString<'local>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let data = data.try_to_string(env)?;
        let error = error.try_to_string(env)?;
        post(move |context| finish(context, data, error));
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>();
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_opsdesk_drive_AppLock_nativeVisibility<'local>(
    _env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    visible: jni::sys::jboolean,
    picking: jni::sys::jboolean,
    now: jni::sys::jlong,
) {
    post(move |context| visibility(context, visible, picking, now.max(0) as u64));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn away(timeout_secs: u64, away_ms: u64, picking: bool) -> bool {
        let mut lifecycle = Lifecycle { foreground: true, left: None };
        lifecycle.leave(1_000, picking);
        lifecycle.expired(1_000 + away_ms, timeout_secs)
    }

    #[test]
    fn locks_only_after_the_chosen_time() {
        assert!(away(0, 0, false));
        assert!(!away(60, 59_999, false));
        assert!(away(60, 60_000, false));
    }

    #[test]
    fn picker_has_grace_but_no_exemption() {
        assert!(!away(0, 30_000, true));
        assert!(!away(0, 0, true));
        assert!(away(0, PICKER_GRACE_SECS * 1000, true));
    }

    #[test]
    fn lock_file_is_replaced_whole() {
        let path = std::env::temp_dir().join(format!("opsdesk-lock-{}.json", uuid::Uuid::new_v4()));
        write(&path, &LockFile { sealed: "first".into(), timeout_secs: 0 }).unwrap();
        write(&path, &LockFile { sealed: "second".into(), timeout_secs: 60 }).unwrap();
        let file = read(&path).unwrap();
        assert_eq!((file.sealed.as_str(), file.timeout_secs), ("second", 60));
        assert!(!path.with_extension("tmp").exists());
        fs::remove_file(path).unwrap();
    }
}
