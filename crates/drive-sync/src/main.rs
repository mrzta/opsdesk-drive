//! OpsDesk Drive's background program for Windows.
//!
//! - `run`: sync until told to quit, with an icon by the clock. Used when Windows starts.
//! - `sign-in`: read `{"server", "session_token", "kek"}` from standard input, save it, then `run`.
//! - `sign-out`: forget the sign-in and stop. Files already on this device stay there.
//! - `stop`: close the running copy, for updates.
//! - `copy-share-link <file>`: what File Explorer's right-click menu runs.
//! - `sync-now`, `pause`, `resume`: ask the running copy, for the app's Settings page.
//! - `uninstall`: also forget the sign-in and take the folder out of File Explorer.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("OpsDesk Drive's File Explorer folder needs Windows.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    if let Err(err) = app::main() {
        drive_sync::windows::account::log(&format!("stopped: {err:#}"));
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod app {
    use std::{
        io::Read,
        os::windows::process::CommandExt,
        process::Command,
        sync::{mpsc, Arc},
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{bail, ensure, Context, Result};
    use drive_sync::{
        status,
        windows::{
            account::{data_dir, known_vaults, start_with_windows, Account},
            folder, menu,
            runner::{self, Event, Shared},
            tray::{tell_running, RunningCopy, Window},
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
            None => run(true),
            Some("run") => run(false),
            Some("sign-in") => sign_in(),
            Some("stop") => stop(),
            Some("copy-share-link") => {
                // Not `args`, which panics on a file name that is not valid Unicode.
                let path = std::env::args_os().nth(2).context("no file given")?;
                menu::copy_share_link(path.as_ref())
            }
            Some("sync-now") => ask(RunningCopy::SyncNow),
            Some("pause") => ask(RunningCopy::Pause),
            Some("resume") => ask(RunningCopy::Resume),
            Some("sign-out") => sign_out(),
            Some("uninstall") => {
                sign_out()?;
                for fingerprint in known_vaults() {
                    // Not registered any more if the user removed the folder.
                    let _ = folder::unregister(&fingerprint);
                }
                Ok(())
            }
            Some(other) => bail!("unknown command {other}"),
        }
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
        let _ = sender.send(Event::Quit);
        // Give the current step a moment. Stopping halfway is safe: the next start carries on.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !worker.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    fn sign_in() -> Result<()> {
        let mut input = Zeroizing::new(String::new());
        std::io::stdin().read_to_string(&mut input)?;
        let account: Account = serde_json::from_str(input.trim_start_matches('\u{feff}'))
            .map_err(|_| anyhow::anyhow!("the sign-in could not be read"))?;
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
    }

    fn sign_out() -> Result<()> {
        Account::forget();
        start_with_windows(false)?;
        let stopped = stop();
        // After stopping, so that the running copy cannot add them again.
        menu::unregister();
        forget_status();
        stopped
    }

    /// The status names files of the account that was signed in.
    fn forget_status() {
        if let Ok(dir) = data_dir() {
            let _ = std::fs::remove_file(dir.join(status::FILE_NAME));
        }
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
