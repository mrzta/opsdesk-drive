//! `opsdesk-drive-sync`: keeps the folder in sync from the moment the person logs in, without a window.
//!
//! - `run` is what the desktop starts. It ends at once if syncing is not turned on.
//! - `check` tells the app what turning it on would mean, and changes nothing. Folders to leave out can
//!   follow, by their ids.
//! - `prepare` makes the folder.
//! - `before-sign-out` tells the app which files are only on this computer, and removes nothing. `remove`, with the
//!   pass from that answer, takes the folder with what was seen then off this computer. `stay` says that the person
//!   decided otherwise. All three read the sign-in from the app.
//!
//! It stores nothing about the sign-in, which is in the keyring, and talks to nobody but the person's own
//! server, the desktop and the app.

#[cfg(target_os = "linux")]
mod desktop;
#[cfg(target_os = "linux")]
mod leave;
#[cfg(target_os = "linux")]
mod log;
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
    log::open(&places);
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
        Some(word @ ("before-sign-out" | "remove" | "stay")) => {
            let session = match leave::session() {
                Ok(session) => session,
                Err(err) => {
                    eprintln!("{err:#}");
                    return ExitCode::FAILURE;
                }
            };
            let answer = match word {
                "remove" => {
                    let pass = words.next().and_then(|pass| pass.parse().ok());
                    serde_json::to_string(&leave::remove(&places, &session, pass))
                }
                "stay" => serde_json::to_string(&leave::stay(&places, &session)),
                _ => serde_json::to_string(&leave::look(&places, &session)),
            };
            println!("{}", answer.expect("an answer is text"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: opsdesk-drive-sync run | check [ID...] | prepare | before-sign-out | remove [PASS] | stay");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("this program is only for Linux");
}
