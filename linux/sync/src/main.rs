//! `opsdesk-drive-sync`: keeps the folder in sync from the moment the person logs in, without a window.
//!
//! - `run` is what the desktop starts. It ends at once if syncing is not turned on.
//! - `check` tells the app what turning it on would mean, and changes nothing. Folders to leave out can
//!   follow, by their ids.
//! - `prepare` makes the folder.
//!
//! It stores nothing about the sign-in, which is in the keyring, and talks to nobody but the person's own
//! server, the desktop and the app.

#[cfg(target_os = "linux")]
mod desktop;
#[cfg(target_os = "linux")]
mod runner;
#[cfg(target_os = "linux")]
mod setup;
#[cfg(target_os = "linux")]
mod words;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;

    let mut words = std::env::args().skip(1);
    let Some(places) = drive_desktop::places::Places::of_this_person() else {
        eprintln!("this needs a home folder");
        return ExitCode::FAILURE;
    };
    match words.next().as_deref() {
        Some("run") => runner::run(places),
        Some("check") => {
            let answer = setup::check(&places, &words.collect());
            println!("{}", serde_json::to_string(&answer).expect("an answer is text"));
            ExitCode::SUCCESS
        }
        Some("prepare") => match setup::prepare(&places) {
            Ok(folder) => {
                println!("{}", folder.display());
                ExitCode::SUCCESS
            }
            Err(err) => {
                println!("{}", words::problem(&err));
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("usage: opsdesk-drive-sync run | check [ID...] | prepare");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("this program is only for Linux");
}
