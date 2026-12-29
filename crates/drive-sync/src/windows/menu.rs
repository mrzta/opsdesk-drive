//! File Explorer's right-click menu entries for items in our folder, and the short-lived
//! commands behind them. Windows itself offers "Always keep on this device" and "Free up space"
//! for our placeholders, which `folder.rs` carries out.

use std::{fs, path::Path, process::Command, thread, time::Duration};

use anyhow::{anyhow, ensure, Context, Result};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{GlobalFree, HANDLE, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
                SetClipboardData,
            },
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ},
        },
        UI::{
            Shell::{
                Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIIF_INFO, NIIF_WARNING, NIM_ADD,
                NIM_DELETE, NOTIFYICONDATAW,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DestroyIcon, DestroyWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
            },
        },
    },
};

use super::{
    account::{folder_for, log, Account},
    folder::{relative_to, synced_state},
    icon, wide,
};
use crate::{
    engine::Tag,
    vault::{Existence, Vault},
};

/// Under `*`, so it is offered for files and never for folders.
const COPY_KEY: &str = r"Software\Classes\*\shell\OpsDeskDrive.CopyShareLink";
/// Files and folders both inherit from `AllFilesystemObjects`.
const OPEN_KEY: &str = r"Software\Classes\AllFilesystemObjects\shell\OpsDeskDrive.OpenInApp";
/// Under `*`, because folders have no versions to show.
const VERSIONS_KEY: &str = r"Software\Classes\*\shell\OpsDeskDrive.VersionHistory";
const ALL_KEYS: [&str; 3] = [COPY_KEY, OPEN_KEY, VERSIONS_KEY];
const CF_UNICODETEXT: u32 = 13;
/// How long the notification stays before this process ends.
const SHOWN: Duration = Duration::from_secs(8);

/// Offer the menu entries, for this Windows user, on items under `root` only.
pub fn register(root: &Path) -> Result<()> {
    // The Store version's manifest adds them, through `drive-menu`.
    if super::package::is_packaged() {
        return Ok(());
    }
    let program = std::env::current_exe()?.display().to_string();
    let applies = applies_to(root);
    let icon = format!("\"{program}\",0");
    add_verb(
        COPY_KEY,
        "Copy share link",
        &icon,
        &applies,
        &command(&program, "copy-share-link"),
    )?;
    add_verb(
        OPEN_KEY,
        "Open in OpsDesk Drive",
        &icon,
        &applies,
        &command(&program, "open-in-app"),
    )?;
    add_verb(
        VERSIONS_KEY,
        "Version history",
        &icon,
        &applies,
        &command(&program, "version-history"),
    )
}

fn command(program: &str, verb: &str) -> String {
    format!("\"{program}\" {verb} \"%1\"")
}

fn add_verb(key: &str, label: &str, icon: &str, applies: &str, command: &str) -> Result<()> {
    set(key, Some("MUIVerb"), label)?;
    set(key, Some("Icon"), icon)?;
    set(key, Some("AppliesTo"), applies)?;
    // Each selected item would start its own copy, and only the last result would survive.
    set(key, Some("MultiSelectModel"), "Single")?;
    set(&format!(r"{key}\command"), None, command)
}

pub fn unregister() {
    for key in ALL_KEYS {
        let key = wide(key);
        // Fails only if there is nothing to remove, or nothing that could be done about it.
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())) };
    }
}

/// A shell query matching paths under `root`. The final backslash keeps out neighbours such as
/// "OpsDesk Drive - host".
fn applies_to(root: &Path) -> String {
    let root = root.display().to_string();
    format!("System.ItemPathDisplay:~<\"{}\\\"", root.trim_end_matches('\\'))
}

fn set(key: &str, name: Option<&str>, value: &str) -> Result<()> {
    let key = wide(key);
    let name = name.map(wide);
    let name = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
    let value = wide(value);
    let bytes = (value.len() * 2) as u32;
    let data = Some(value.as_ptr().cast());
    unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), name, REG_SZ.0, data, bytes)
            .ok()?;
    }
    Ok(())
}

/// The `copy-share-link` command. It has no window, so the outcome is shown as a notification.
pub fn copy_share_link(path: &Path) -> Result<()> {
    // Not the sync program's window class, which `stop` looks for.
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("OpsDesk Drive share link"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }?;
    let result = share(path).and_then(|link| copy(window, &link));
    match &result {
        Ok(()) => {
            crate::event_log::global().log_share_created();
            crate::event_log::global().flush(Duration::from_millis(500));
            notify(
                window,
                "Share link copied",
                "Anyone with the link can open this version of the file.",
                false,
            );
        }
        Err(err) => {
            crate::event_log::global().log_error_or_offline(
                crate::event_log::SyncAction::Share,
                crate::event_log::OfflineOperation::HttpRequest,
                err,
            );
            crate::event_log::global().flush(Duration::from_millis(500));
            notify(window, "No share link was copied", &format!("{err:#}"), true);
        }
    }
    let _ = unsafe { DestroyWindow(window) };
    result
}

/// The `open-in-app` command: show the file or folder at its place in OpsDesk Drive's window.
pub fn open_in_app(path: &Path) -> Result<()> {
    with_menu_window("Could not open OpsDesk Drive", || {
        let tag = item_tag(path)?;
        launch_app(&format!("--open-item={}", tag.id))
    })
}

/// The `version-history` command: open the file's versions in OpsDesk Drive's window.
pub fn version_history(path: &Path) -> Result<()> {
    with_menu_window("Could not open version history", || {
        ensure!(
            !fs::metadata(path)?.is_dir(),
            "Folders do not have version history."
        );
        let tag = item_tag(path)?;
        launch_app(&format!("--version-history={}", tag.id))
    })
}

/// The tag of an item under the signed-in vault's folder. Reading the tag does not download it.
fn item_tag(path: &Path) -> Result<Tag> {
    let account = Account::load().context("Open OpsDesk Drive and sign in first.")?;
    let vault = Vault::from_session(&account.server, &account.session_token, &account.kek)?;
    let root = folder_for(&vault.fingerprint(), &account.server)?;
    ensure!(
        inside_folder(&root, path),
        "This item is not in your OpsDesk Drive folder."
    );
    let (tag, _) = synced_state(path)?
        .context("This item has not been uploaded yet. Wait for syncing to finish.")?;
    Ok(tag)
}

fn inside_folder(root: &Path, path: &Path) -> bool {
    relative_to(root, path).is_some_and(|rest| !rest.as_os_str().is_empty())
}

fn launch_app(argument: &str) -> Result<()> {
    let app = std::env::current_exe()?.with_file_name("OpsDeskDrive.exe");
    Command::new(app)
        .arg(argument)
        .spawn()
        .context("could not start OpsDesk Drive")?;
    Ok(())
}

/// Run a command without a window and show any failure in a notification.
fn with_menu_window(failure_title: &str, action: impl FnOnce() -> Result<()>) -> Result<()> {
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("OpsDesk Drive"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }?;
    let result = action();
    if let Err(err) = &result {
        crate::event_log::global().log_action_failed(
            crate::event_log::SyncAction::ExplorerCommand,
            Some(err),
        );
        crate::event_log::global().flush(Duration::from_millis(500));
        notify(window, failure_title, &format!("{err:#}"), true);
    }
    let _ = unsafe { DestroyWindow(window) };
    result
}

fn share(path: &Path) -> Result<String> {
    let account = Account::load().context("Open OpsDesk Drive and sign in first.")?;
    let vault = Vault::from_session(&account.server, &account.session_token, &account.kek)?;
    let root = folder_for(&vault.fingerprint(), &account.server)?;
    ensure!(
        relative_to(&root, path).is_some_and(|rest| !rest.as_os_str().is_empty()),
        "This file is not in your OpsDesk Drive folder."
    );
    ensure!(!fs::metadata(path)?.is_dir(), "Folders cannot be shared yet.");
    let name = path.file_name().context("no file name")?.to_string_lossy();
    let state = synced_state(path)?;
    let tag = saved_tag(&name, state).map_err(|why| anyhow!(why))?;

    ensure!(
        vault.existence(tag.id)? == Existence::Live,
        "This file is no longer in your drive. Wait for syncing to finish."
    );
    let node = vault.node(tag.id)?;
    // The link is for what the server holds, so that has to be what the user sees here.
    ensure!(
        node.version == tag.version && node.content_version() == tag.content_version,
        "This file changed on another device. Wait for syncing to finish, then try again."
    );
    ensure!(node.size() > 0, "Empty files cannot be shared.");
    let link = vault.share(&node)?;
    // The server attaches whatever it holds when the link is made. If that changed since the
    // file's key was read, the link would not open.
    ensure!(
        vault.node(tag.id)?.content_version() == node.content_version(),
        "The file changed while the link was being made. Try again."
    );
    Ok(link)
}

/// The tag of a file whose contents and name are stored as they are here, or why it is not one.
fn saved_tag(name: &str, state: Option<(Tag, bool)>) -> Result<Tag, &'static str> {
    match state {
        None => Err("This file has not been uploaded yet. Wait for syncing to finish."),
        Some((_, false)) => Err("This file has changes that are not uploaded yet. \
             Save it, wait for syncing to finish, then try again."),
        // A link carries the stored name, which the user may have meant to get rid of.
        Some((tag, true)) if tag.name != name => {
            Err("The new name of this file is not uploaded yet. Wait for syncing to finish.")
        }
        Some((tag, true)) => Ok(tag),
    }
}

/// Put the link on the clipboard, keeping it out of the cloud clipboard: it holds the key that
/// decrypts the file.
fn copy(window: HWND, link: &str) -> Result<()> {
    // Another program may be holding the clipboard for a moment.
    let mut tries = 0;
    while let Err(err) = unsafe { OpenClipboard(Some(window)) } {
        tries += 1;
        ensure!(tries < 20, "the clipboard is busy: {err}");
        thread::sleep(Duration::from_millis(50));
    }
    let result = (|| {
        unsafe { EmptyClipboard() }?;
        // First, so that the link is never there without it.
        let format = unsafe { RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")) };
        ensure!(format != 0, "the clipboard refused the link");
        put(format, &[0u16; 2])?;
        put(CF_UNICODETEXT, &wide(link))
    })();
    let _ = unsafe { CloseClipboard() };
    result
}

/// Hand a copy of `data` to the open clipboard.
fn put(format: u32, data: &[u16]) -> Result<()> {
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(data))?;
        let target = GlobalLock(memory).cast::<u16>();
        if target.is_null() {
            let _ = GlobalFree(Some(memory));
            return Err(anyhow!("out of memory"));
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), target, data.len());
        // Reports an "error" when the lock count reaches zero, as it should here.
        let _ = GlobalUnlock(memory);
        // The clipboard owns the memory only if this succeeds.
        if let Err(err) = SetClipboardData(format, Some(HANDLE(memory.0))) {
            let _ = GlobalFree(Some(memory));
            return Err(err.into());
        }
    }
    Ok(())
}

/// Show a balloon from a temporary icon by the clock. Never pass the link: it is a secret.
fn notify(window: HWND, title: &str, message: &str, failed: bool) {
    if failed {
        log(&format!("could not run a File Explorer menu command: {message}"));
    }
    let Ok(icon) = icon::load([37, 99, 235]) else {
        return;
    };
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_ICON | NIF_INFO,
        hIcon: icon,
        dwInfoFlags: if failed { NIIF_WARNING } else { NIIF_INFO },
        ..Default::default()
    };
    let title = wide(title);
    let len = (title.len() - 1).min(data.szInfoTitle.len() - 1);
    data.szInfoTitle[..len].copy_from_slice(&title[..len]);
    let message = wide(message);
    let len = (message.len() - 1).min(data.szInfo.len() - 1);
    data.szInfo[..len].copy_from_slice(&message[..len]);
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            thread::sleep(SHOWN);
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        let _ = DestroyIcon(icon);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn tag(name: &str) -> Tag {
        Tag {
            id: Uuid::nil(),
            version: 1,
            content_version: 1,
            parent: None,
            name: name.to_string(),
        }
    }

    #[test]
    fn only_saved_files_can_be_shared() {
        assert!(saved_tag("a.txt", None).is_err());
        assert!(saved_tag("a.txt", Some((tag("a.txt"), false))).is_err());
        assert!(saved_tag("b.txt", Some((tag("a.txt"), true))).is_err());
        assert_eq!(saved_tag("a.txt", Some((tag("a.txt"), true))), Ok(tag("a.txt")));
    }

    #[test]
    fn menu_is_limited_to_the_folder_itself() {
        assert_eq!(
            applies_to(Path::new(r"C:\Users\a\OpsDesk Drive")),
            r#"System.ItemPathDisplay:~<"C:\Users\a\OpsDesk Drive\""#
        );
    }

    #[test]
    fn command_arguments_point_at_our_own_commands() {
        assert_eq!(
            command(r"C:\Program Files\OpsDesk Drive\OpsDeskDriveSync.exe", "open-in-app"),
            r#""C:\Program Files\OpsDesk Drive\OpsDeskDriveSync.exe" open-in-app "%1""#
        );
        assert_eq!(
            command("sync.exe", "version-history"),
            r#""sync.exe" version-history "%1""#
        );
    }

    #[test]
    fn only_items_inside_the_folder_are_accepted() {
        let root = Path::new(r"C:\Users\a\OpsDesk Drive");
        assert!(inside_folder(root, Path::new(r"C:\Users\a\OpsDesk Drive\a.txt")));
        assert!(inside_folder(root, Path::new(r"\\?\C:\Users\a\OpsDesk Drive\sub\b.txt")));
        assert!(!inside_folder(root, root));
        assert!(!inside_folder(
            root,
            Path::new(r"C:\Users\a\OpsDesk Drive - host\a.txt")
        ));
        assert!(!inside_folder(root, Path::new(r"C:\Users\a\Elsewhere\a.txt")));
    }

    #[test]
    fn only_our_entries_are_registered() {
        assert_eq!(COPY_KEY, r"Software\Classes\*\shell\OpsDeskDrive.CopyShareLink");
        assert_eq!(
            OPEN_KEY,
            r"Software\Classes\AllFilesystemObjects\shell\OpsDeskDrive.OpenInApp"
        );
        assert_eq!(
            VERSIONS_KEY,
            r"Software\Classes\*\shell\OpsDeskDrive.VersionHistory"
        );
        assert!(ALL_KEYS.iter().all(|key| !key.to_lowercase().contains("pin")));
    }
}
