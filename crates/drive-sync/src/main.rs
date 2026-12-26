//! OpsDesk Drive's background program for Windows.
//!
//! - `run`: sync until told to quit, with an icon by the clock. Used when Windows starts.
//! - `sign-in`: read `{"server", "session_token", "kek"}` from standard input, save it, then `run`.
//! - `sign-out`: forget the sign-in and stop. Files already on this device stay there.
//! - `stop`: close the running copy, for updates.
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

    use anyhow::{bail, ensure, Result};
    use drive_sync::{
        windows::{
            account::{known_vaults, start_with_windows, Account},
            folder,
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
        let shared = Arc::new(Shared::with_notifications(
            move || window.status_changed(),
            move |notification| window.notify(notification),
        ));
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
        stop()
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
