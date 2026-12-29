//! Whether this is the Microsoft Store version. Windows gives that one private copies of the
//! registry and of AppData, starts it as its manifest says, and updates it through the Store.

use std::path::PathBuf;

use windows::{
    core::{w, PWSTR},
    Win32::{
        Foundation::ERROR_SUCCESS,
        Storage::Packaging::Appx::GetCurrentPackageFamilyName,
        System::Recovery::{
            RegisterApplicationRestart, RESTART_NO_CRASH, RESTART_NO_HANG, RESTART_NO_REBOOT,
        },
    },
};

/// The package this program runs in, or `None` if the installer from GitHub put it here.
pub fn family_name() -> Option<String> {
    // Longer than any family name, which has at most 64 characters.
    let mut buffer = [0u16; 128];
    let mut length = buffer.len() as u32;
    let result =
        unsafe { GetCurrentPackageFamilyName(&mut length, Some(PWSTR(buffer.as_mut_ptr()))) };
    // The length includes the final null.
    (result == ERROR_SUCCESS)
        .then(|| String::from_utf16_lossy(&buffer[..(length as usize).saturating_sub(1)]))
}

pub fn is_packaged() -> bool {
    family_name().is_some()
}

/// A folder of the package that other programs, such as File Explorer, see at the same path.
pub fn shared_dir() -> Option<PathBuf> {
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    Some(local.join("Packages").join(family_name()?).join("LocalState"))
}

/// The Store closes this program to update it. Ask Windows to start it again afterwards, since files
/// that are only online cannot be opened without it.
pub fn restart_after_update() {
    if is_packaged() {
        let flags = RESTART_NO_CRASH | RESTART_NO_HANG | RESTART_NO_REBOOT;
        if let Err(err) = unsafe { RegisterApplicationRestart(w!("run"), flags) } {
            super::account::log(&format!("will not start again after an update: {err}"));
        }
    }
}
