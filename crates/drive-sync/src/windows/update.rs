//! Keeps the program up to date while the app window is closed, which is most of the time.

use std::{process::Command, thread, time::Duration};

const FIRST: Duration = Duration::from_secs(2 * 60);
const EVERY: Duration = Duration::from_secs(4 * 60 * 60);

/// Now and then start the app without a window. It installs a newer release if there is one, and
/// the installer then restarts this program.
pub fn start() {
    // The Store updates its own version.
    if super::package::is_packaged() {
        return;
    }
    let Ok(app) = std::env::current_exe().map(|path| path.with_file_name("OpsDeskDrive.exe")) else {
        return;
    };
    thread::spawn(move || {
        thread::sleep(FIRST);
        loop {
            if app.exists()
                && let Err(err) = Command::new(&app).arg("--background-update").status()
            {
                super::account::log(&format!("could not look for updates: {err}"));
            }
            thread::sleep(EVERY);
        }
    });
}
