//! OpsDesk Drive's background program for Windows.
//!
//! - `run`: sync until told to quit, with an icon by the clock. Used when Windows starts.
//! - `sign-in`: read `{"server", "session_token", "kek"}` from standard input, save it, then `run`.
//! - `before-sign-out`: tell which files exist only on this PC, as JSON.
//! - `sign-out-and-remove [everything]`: also take the drive off this PC. Without `everything`, files that
//!   exist only here stay, and are named as JSON.
//! - `sign-out`: forget the sign-in and stop, for a deleted account and for updates. Files stay.
//! - `stop`: close the running copy, for updates.
//! - `copy-share-link <file>`, `open-in-app <item>`, `version-history <file>`: what File
//!   Explorer's right-click menu runs.
//! - `sync-now`, `pause`, `resume`, `accept-older-copy`: ask the running copy, for the app's Settings page.
//! - `problem-report <zip> [app version] [Windows version]`: write a cleaned report to show and save.
//! - `backup-on <folder>`, `backup-off <folder>`: choose what the running copy backs up.
//! - `backup-remove <folder> <count>`, `backup-keep <folder>`: what to do with the copies of the
//!   missing files it asked about.
//! - `uninstall`: also forget the sign-in and take the folder out of File Explorer.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("OpsDesk Drive's File Explorer folder needs Windows.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    // There is no window to print to, and Windows does not always keep a record.
    std::panic::set_hook(Box::new(|info| {
        drive_sync::windows::account::log(&format!("crashed: {info}"));
        drive_sync::event_log::log_panic(info.location());
    }));
    if let Err(err) = app::main() {
        drive_sync::windows::account::log(&format!("stopped: {err:#}"));
        drive_sync::event_log::global().log_action_failed(
            drive_sync::event_log::SyncAction::Other,
            Some(&err),
        );
        drive_sync::event_log::global().flush(std::time::Duration::from_millis(500));
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod app {
    use std::{
        collections::HashMap,
        io::Read,
        os::windows::process::CommandExt,
        path::PathBuf,
        process::Command,
        sync::{mpsc, Arc},
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{bail, ensure, Context, Result};
    use drive_sync::{
        ignore::Rules,
        selective::{self, Selection},
        settings::Settings,
        status,
        vault::Vault,
        windows::{
            account::{data_dir, folder_for, known_vaults, selection_path, shared_places, start_with_windows, Account},
            folder, leave, menu,
            runner::{self, Event, Shared},
            backup::Request,
            tray::{tell_backup, tell_running, RunningCopy, Window},
        },
    };
    use windows::{
        core::w,
        Win32::{
            Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE},
            System::Threading::{CreateMutexW, DETACHED_PROCESS},
        },
    };
    use zeroize::Zeroizing;

    pub fn main() -> Result<()> {
        match std::env::args().nth(1).as_deref() {
            // How the Store version starts with Windows, which must not open the folder.
            None => run(!drive_sync::windows::package::is_packaged()),
            Some("run") => run(false),
            Some("sign-in") => sign_in(),
            Some("problem-report") => problem_report(),
            Some("stop") => stop(),
            Some("copy-share-link") => {
                // Not `args`, which panics on a file name that is not valid Unicode.
                let path = std::env::args_os().nth(2).context("no file given")?;
                menu::copy_share_link(path.as_ref())
            }
            Some("open-in-app") => {
                let path = std::env::args_os().nth(2).context("no item given")?;
                menu::open_in_app(path.as_ref())
            }
            Some("version-history") => {
                let path = std::env::args_os().nth(2).context("no file given")?;
                menu::version_history(path.as_ref())
            }
            Some("sync-now") => ask(RunningCopy::SyncNow),
            Some("pause") => ask(RunningCopy::Pause),
            Some("resume") => ask(RunningCopy::Resume),
            Some("accept-older-copy") => ask(RunningCopy::AcceptOlder),
            Some("get-hidden-folders") => {
                let outcome = match hidden_folders() {
                    Ok(selection) => {
                        serde_json::json!({ "ok": true, "hidden": selection.hidden() })
                    }
                    Err(err) => {
                        serde_json::json!({ "ok": false, "error": format!("{err:#}") })
                    }
                };
                println!("{outcome}");
                Ok(())
            }
            Some("set-hidden-folders") => {
                let outcome = match set_hidden_folders() {
                    Ok(()) => serde_json::json!({ "ok": true }),
                    Err(err) => serde_json::json!({ "ok": false, "error": format!("{err:#}") }),
                };
                println!("{outcome}");
                Ok(())
            }
            Some("backup-on") => tell_backup(&Request::On(folder()?)),
            Some("backup-off") => tell_backup(&Request::Off(folder()?)),
            Some("backup-remove") => {
                let shown = std::env::args_os().nth(3).context("no count given")?;
                let shown = shown.to_string_lossy().parse()?;
                tell_backup(&Request::Remove(folder()?, shown))
            }
            Some("backup-keep") => tell_backup(&Request::Keep(folder()?)),
            Some("before-sign-out") => {
                let account = Account::load().context("nobody is signed in")?;
                println!("{}", serde_json::to_string(&leave::look(&account)?)?);
                Ok(())
            }
            Some("sign-out") => sign_out(),
            Some("sign-out-and-remove") => {
                let everything = std::env::args_os().nth(2).is_some_and(|word| word == "everything");
                let left = sign_out_and_remove(everything)?;
                println!("{}", serde_json::to_string(&left)?);
                Ok(())
            }
            Some("uninstall") => {
                sign_out()?;
                for fingerprint in known_vaults().into_iter().chain(shared_places().into_keys()) {
                    // Not registered any more if the user removed the folder.
                    let _ = folder::unregister(&fingerprint);
                }
                Ok(())
            }
            Some(other) => bail!("unknown command {other}"),
        }
    }

    fn folder() -> Result<PathBuf> {
        Ok(std::env::args_os().nth(2).context("no folder given")?.into())
    }

    /// Held while syncing, so that only one copy does.
    struct OnlyCopy(HANDLE);

    impl OnlyCopy {
        fn claim() -> Result<Option<Self>> {
            unsafe {
                let mutex = CreateMutexW(None, false, w!("Local\\OpsDeskDriveSync"))?;
                let taken = GetLastError() == ERROR_ALREADY_EXISTS;
                let copy = Self(mutex);
                Ok((!taken).then_some(copy))
            }
        }
    }

    impl Drop for OnlyCopy {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    fn run(open_folder: bool) -> Result<()> {
        let Some(_only) = OnlyCopy::claim()? else {
            if open_folder {
                tell_running(RunningCopy::OpenFolder);
            }
            return Ok(());
        };
        let Some(account) = Account::load() else {
            if open_folder {
                // The app asks for the sign-in and then starts this program again.
                let app = std::env::current_exe()?.with_file_name("OpsDeskDrive.exe");
                Command::new(app).spawn()?;
            }
            return Ok(());
        };
        drive_sync::windows::package::restart_after_update();
        let pkg_mode = if drive_sync::windows::package::is_packaged() {
            drive_sync::event_log::PackageMode::Store
        } else {
            drive_sync::event_log::PackageMode::Standalone
        };
        drive_sync::event_log::global().log_sync_started(pkg_mode);
        let window = Window::create()?;
        let shared = Shared::with_notifications(
            move || window.status_changed(),
            move |notification| window.notify(notification),
        );
        let shared = Arc::new(shared.writing_status(data_dir()?.join(status::FILE_NAME)));
        let (sender, events) = mpsc::channel();
        let worker = {
            let (shared, sender) = (shared.clone(), sender.clone());
            thread::spawn(move || runner::run(&account, &shared, &events, &sender))
        };
        drive_sync::windows::update::start();
        window.run(shared, sender.clone());
        drive_sync::windows::account::log("closed");
        let _ = sender.send(Event::Quit);
        // Give the current step a moment. Stopping halfway is safe: the next start carries on.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !worker.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        drive_sync::event_log::global().shutdown(drive_sync::event_log::StopReason::Normal);
        Ok(())
    }

    fn hidden_folders() -> Result<Selection> {
        let account = Account::load().context("Open OpsDesk Drive and sign in first.")?;
        let vault = Vault::from_session(&account.server, &account.session_token, &account.kek)?;
        Ok(Selection::load(&selection_path(&vault.fingerprint())?))
    }

    fn set_hidden_folders() -> Result<()> {
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input)?;
        let wanted: Selection = serde_json::from_str(input.trim_start_matches('\u{feff}'))
            .map_err(|_| anyhow::anyhow!("the folder choice could not be read"))?;
        let account = Account::load().context("Open OpsDesk Drive and sign in first.")?;
        let vault = Vault::from_session(&account.server, &account.session_token, &account.kek)?;
        let fingerprint = vault.fingerprint();
        let root = folder_for(&fingerprint, &account.server)?;
        let (remote, _) = vault.list()?;
        ensure!(
            wanted
                .hidden()
                .iter()
                .all(|id| remote.get(id).is_none_or(|node| node.is_dir())),
            "Only folders can be hidden."
        );
        let scanned = folder::ExplorerFolder::scan_existing(&root)?;
        let mut local = HashMap::new();
        let mut folder_ids = HashMap::new();
        for item in &scanned {
            if let Some(tag) = &item.tag
                && !local.contains_key(&tag.id)
            {
                if item.is_dir && remote.contains_key(&tag.id) {
                    folder_ids.insert(item.path.clone(), tag.id);
                }
                local.insert(tag.id, item.clone());
            }
        }
        let tree = selective::Tree::from_remote(&remote);
        let plan = selective::plan_with_rules(
            &tree,
            wanted.hidden(),
            &local,
            &folder_ids,
            &scanned,
            &Rules::from_settings(&Settings::load()),
        );
        if !plan.blocked.is_empty() {
            let mut names: Vec<String> = plan
                .blocked
                .iter()
                .map(|id| {
                    remote
                        .get(id)
                        .map_or_else(|| id.to_string(), |node| node.name.clone())
                })
                .collect();
            names.sort();
            names.dedup();
            bail!(
                "Cannot hide {}: it has changes that are not uploaded yet. Wait for syncing to finish, then try again.",
                names.join(", ")
            );
        }
        wanted.save(&selection_path(&fingerprint)?)?;
        let _ = tell_running(RunningCopy::SyncNow);
        Ok(())
    }

    fn sign_in() -> Result<()> {
        let result = (|| -> Result<()> {
            let mut input = Zeroizing::new(String::new());
            std::io::stdin().read_to_string(&mut input)?;
            let account: Account = serde_json::from_str(input.trim_start_matches('\u{feff}'))
                .map_err(|_| anyhow::anyhow!("the sign-in could not be read"))?;
            drive_core::validate_server_url(&account.server)
                .context("the sign-in has an invalid server address")?;
            let unchanged = Account::load().is_some_and(|saved| saved == account);
            account.save()?;
            start_with_windows(true)?;
            if !unchanged {
                stop()?;
                forget_status();
            }
            // Does nothing if a copy is already running.
            Command::new(std::env::current_exe()?)
                .arg("run")
                .creation_flags(DETACHED_PROCESS.0)
                .spawn()?;
            Ok(())
        })();
        match &result {
            Ok(()) => drive_sync::event_log::global().log_sign_in_result(
                drive_sync::event_log::SignInOutcome::Succeeded,
                None,
            ),
            Err(err) => drive_sync::event_log::global().log_sign_in_result(
                drive_sync::event_log::SignInOutcome::Failed,
                Some(err),
            ),
        }
        drive_sync::event_log::global().flush(Duration::from_millis(500));
        result
    }

    fn sign_out() -> Result<()> {
        Account::forget();
        start_with_windows(false)?;
        let stopped = stop();
        // After stopping, so that the running copy cannot add them again.
        menu::unregister();
        forget_status();
        match &stopped {
            Ok(()) => drive_sync::event_log::global().log_sign_out_result(
                drive_sync::event_log::SignOutOutcome::Succeeded,
                None,
            ),
            Err(err) => drive_sync::event_log::global().log_sign_out_result(
                drive_sync::event_log::SignOutOutcome::Failed,
                Some(err),
            ),
        }
        drive_sync::event_log::global().flush(Duration::from_millis(500));
        stopped
    }

    /// Take the drive off this PC, and then forget the sign-in, which is needed for the first.
    fn sign_out_and_remove(everything: bool) -> Result<leave::Left> {
        stop()?;
        // So that no other copy starts in the middle.
        let only = OnlyCopy::claim()?.context("syncing has started again")?;
        let left = Account::load().map(|account| leave::remove(&account, everything)).transpose();
        drop(only);
        // Whatever went wrong, nobody stays signed in.
        sign_out()?;
        leave::forget_notes()?;
        Ok(left?.unwrap_or_default())
    }

    /// The status names files of the account that was signed in.
    fn forget_status() {
        if let Ok(dir) = data_dir() {
            let _ = std::fs::remove_file(dir.join(status::FILE_NAME));
        }
    }

    fn problem_report() -> Result<()> {
        let mut args = std::env::args_os().skip(2);
        let path = args.next().context("no output file given")?;
        let app_version = args
            .next()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unknown".to_string());
        let windows_version = args
            .next()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unknown".to_string());
        drive_sync::windows::report::write(
            std::path::Path::new(&path),
            &app_version,
            &windows_version,
        )
    }

    fn ask(request: RunningCopy) -> Result<()> {
        ensure!(tell_running(request), "syncing is not running");
        Ok(())
    }

    fn stop() -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while OnlyCopy::claim()?.is_none() {
            ensure!(Instant::now() < deadline, "the running copy did not close");
            tell_running(RunningCopy::Quit);
            thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }
}
