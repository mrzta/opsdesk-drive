//! Starts and stops the program that syncs the folder, now and whenever the person logs in.

use std::{
    io,
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread::sleep,
    time::Duration,
};

use crate::{
    places::Places,
    sync::{talk, Check, Request, Status},
};

const PROGRAM: &str = "opsdesk-drive-sync";
/// What the package tells the desktop about it.
const UNIT: &str = "opsdesk-drive-sync.service";

/// It is always next to the app.
fn program() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(PROGRAM))
}

fn systemd(words: &[&str]) -> io::Result<Output> {
    Command::new("systemctl").arg("--user").args(words).stdin(Stdio::null()).output()
}

/// Whether the desktop starts programs by itself, and knows this one. Where nothing runs that could, the
/// command says so only here, and everything else it is asked for counts as done.
fn is_known() -> bool {
    let runs = |state: &str| ["running", "degraded", "starting", "initializing"].contains(&state);
    systemd(&["is-system-running"]).is_ok_and(|told| runs(String::from_utf8_lossy(&told.stdout).trim()))
        && systemd(&["cat", UNIT]).is_ok_and(|told| told.status.success())
}

fn is_running(places: &Places) -> bool {
    talk::ask(places, Request::Status).is_ok()
}

fn wait_until(is_so: impl Fn() -> bool) -> bool {
    for _ in 0..50 {
        if is_so() {
            return true;
        }
        sleep(Duration::from_millis(100));
    }
    false
}

/// From now on, also after the next login.
pub fn start(places: &Places) -> Result<(), String> {
    if is_known() {
        let told = systemd(&["enable", "--now", UNIT]).map_err(|error| error.to_string())?;
        if !told.status.success() {
            return Err(String::from_utf8_lossy(&told.stderr).trim().to_string());
        }
    } else if !is_running(places) {
        // On a desktop without systemd, it runs until the person logs out, and the app starts it the next time.
        let program = program().map_err(|error| error.to_string())?;
        let mut run = Command::new(program);
        run.arg("run").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut run, 0);
        let mut child = run.spawn().map_err(|error| error.to_string())?;
        // Somebody has to ask how it ended, or Linux keeps a trace of it.
        std::thread::spawn(move || child.wait());
    }
    if wait_until(|| is_running(places)) { Ok(()) } else { Err("The program that syncs did not start.".into()) }
}

/// Makes sure that it runs, and that it is the one of this version, after an update. Asks it nothing if it
/// is not to run at all.
pub fn look_after(places: &Places, version: &str) -> Result<(), String> {
    match talk::ask(places, Request::Status) {
        Ok(status) if status.program == version => Ok(()),
        Ok(_) if is_known() => systemd(&["restart", UNIT]).map(drop).map_err(|error| error.to_string()),
        Ok(_) => Ok(()),
        Err(_) => start(places),
    }
}

/// Once the choices say that nothing is to be synced. It ends by itself then, and does not start again.
pub fn stop(places: &Places) {
    let _ = talk::ask(places, Request::Reload);
    if is_known() {
        let _ = systemd(&["disable", "--now", UNIT]);
    }
}

pub fn ask(places: &Places, request: Request) -> Option<Status> {
    talk::ask(places, request).ok()
}

/// What turning it on would mean, without the folders in `left_out`.
pub fn check<'a>(left_out: impl IntoIterator<Item = &'a String>) -> Result<Check, String> {
    let program = program().map_err(|error| error.to_string())?;
    let told = Command::new(program).arg("check").args(left_out).stdin(Stdio::null()).output();
    let told = told.map_err(|error| error.to_string())?;
    serde_json::from_slice(&told.stdout).map_err(|_| "The program that syncs did not answer.".into())
}

/// Makes the folder. Returns where it is.
pub fn prepare() -> Result<PathBuf, String> {
    let program = program().map_err(|error| error.to_string())?;
    let told = Command::new(program).arg("prepare").stdin(Stdio::null()).output().map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&told.stdout).trim_end_matches('\n').to_string();
    if told.status.success() { Ok(text.into()) } else { Err(text) }
}
