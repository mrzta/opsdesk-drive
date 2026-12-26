//! The Java bridge. Every bridge method takes and returns a string, so there is one call path.
//! For the actions, an empty answer means success.

use std::path::Path;

/// Files chosen on the desktop since the last call.
#[cfg(not(target_os = "android"))]
static PICKED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Files chosen since the last call. An empty path is a file that could not be read.
#[cfg(not(target_os = "android"))]
pub fn take_picked() -> Vec<String> {
    PICKED.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default()
}

/// Files chosen since the last call. An empty path is a file that could not be read.
#[cfg(target_os = "android")]
pub fn take_picked() -> Vec<String> {
    match call("takePicked", "") {
        Ok(paths) if !paths.is_empty() => {
            paths.split('\n').map(|path| path.trim_start_matches('?').to_string()).collect()
        }
        _ => Vec::new(),
    }
}

#[cfg(target_os = "android")]
pub(crate) fn call(method: &str, value: &str) -> Result<String, String> {
    use jni::{
        jni_sig, jni_str,
        objects::{JClass, JObject, JString, JValue},
        strings::JNIString,
    };

    let context = ndk_context::android_context();
    // SAFETY: android-activity initialises ndk_context with this process's VM and a live Context.
    let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) };
    vm.attach_current_thread(|env| -> jni::errors::Result<String> {
        let outcome = (|| {
            // SAFETY: as above; dropping a JObject does not delete the reference.
            let app = unsafe { JObject::from_raw(env, context.context().cast()) };
            // FindClass on a thread started by Rust cannot see the app's classes.
            let loader = env
                .call_method(
                    &app,
                    jni_str!("getClassLoader"),
                    jni_sig!("()Ljava/lang/ClassLoader;"),
                    &[],
                )?
                .l()?;
            let name = env.new_string("com.opsdesk.drive.OpsDeskDriveBridge")?;
            let class = env
                .call_method(
                    &loader,
                    jni_str!("loadClass"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
                    &[JValue::Object(&name)],
                )?
                .l()?;
            let class = env.cast_local::<JClass>(class)?;
            let input = env.new_string(value)?;
            let output = env
                .call_static_method(
                    &class,
                    &JNIString::from(method),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                    &[JValue::Object(&input)],
                )?
                .l()?;
            env.cast_local::<JString>(output)?.try_to_string(env)
        })();
        if outcome.is_err() {
            // A pending Java exception would crash the next call.
            let _ = env.exception_clear();
        }
        outcome
    })
    .map_err(|e| format!("{method}: {e}"))
}

#[cfg(not(target_os = "android"))]
pub(crate) fn call(method: &str, _value: &str) -> Result<String, String> {
    Err(format!("{method} is only available on Android"))
}

pub fn encrypt_secret(plain: &str) -> Result<String, String> {
    call("encryptSecret", plain)
}

pub fn decrypt_secret(sealed: &str) -> Result<String, String> {
    call("decryptSecret", sealed)
}

#[cfg(target_os = "android")]
pub fn clear_android_cache() {
    let _ = call("clearSession", "");
}

fn action(method: &str, value: &str, failed: &str) -> Result<(), String> {
    match call(method, value) {
        Ok(answer) if answer.is_empty() => Ok(()),
        _ => Err(failed.into()),
    }
}

/// Ask for a file to upload. The answer arrives through [`take_picked`].
#[cfg(target_os = "android")]
pub fn pick_file() -> Result<(), String> {
    action("pickFile", "", "Couldn't open the file picker.")
}

/// Ask for a file to upload. The answer arrives through [`take_picked`].
#[cfg(not(target_os = "android"))]
pub fn pick_file() -> Result<(), String> {
    // The dialog blocks, so it gets its own thread.
    std::thread::spawn(|| {
        if let Some(path) = rfd::FileDialog::new().pick_file()
            && let Ok(mut picked) = PICKED.lock()
        {
            picked.push(path.to_string_lossy().into_owned());
        }
    });
    Ok(())
}

/// Show a downloaded file, returning what to tell the user.
pub fn open_file(path: &Path) -> Result<String, String> {
    if cfg!(target_os = "android") {
        action("openFile", &path.to_string_lossy(), "No app here can open this file.")?;
        return Ok(String::new());
    }
    Ok(format!("Downloaded to {}", path.display()))
}

pub fn share_link(url: &str) -> Result<String, String> {
    if cfg!(target_os = "android") {
        return share_text(url);
    }
    Ok(format!("Share link: {url}"))
}

pub fn share_text(text: &str) -> Result<String, String> {
    action("shareText", text, "Couldn't open the share menu.").map(|()| String::new())
}

pub fn transfer_notice(text: &str) -> Result<String, String> {
    action("transferNotice", text, "Couldn't update the transfer notification.")
        .map(|()| String::new())
}
