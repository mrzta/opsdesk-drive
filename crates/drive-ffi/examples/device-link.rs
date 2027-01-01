//! The part of a PC in signing in a device with a QR code, for tries with a phone or an emulator:
//! `device-link ask SERVER` shows a code and waits to be let in, and
//! `device-link offer SERVER USERNAME PASSWORD` shows one and lets in whoever scans it.

use std::{env, thread::sleep, time::Duration};

use drive_ffi::{device_link::NewDeviceLink, sign_in_account, trust::find_unknown_certificate, DriveClient};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let trusted = |server: &str| match find_unknown_certificate(server.to_string()).unwrap() {
        Some(found) => found.trusted_address,
        None => server.to_string(),
    };
    let files = |drive: &DriveClient| drive.list_nodes().unwrap().len();
    match args[..] {
        ["ask", server] => {
            let server = trusted(server);
            let new = NewDeviceLink::ask(server.clone(), None).unwrap();
            println!("{}\n{}", new.shown().unwrap().text, new.digits());
            let linked = loop {
                if let Some(linked) = new.collect().unwrap() {
                    break linked;
                }
                sleep(Duration::from_secs(1));
            };
            let (name, session) = (linked.username, linked.session);
            let drive = DriveClient::from_session(server, session.session_token, session.kek_b64).unwrap();
            println!("signed in as {name}, {} items", files(&drive));
        }
        ["offer", server, username, password] => {
            let server = trusted(server);
            let session = sign_in_account(server.clone(), username.into(), password.into()).unwrap();
            let drive = DriveClient::from_session(server, session.session_token, session.kek_b64).unwrap();
            let offer = drive.offer_device_link().unwrap();
            println!("{}", offer.text);
            let digits = loop {
                if let Some(digits) = drive.device_link_digits(offer.code.clone()).unwrap() {
                    break digits;
                }
                sleep(Duration::from_secs(1));
            };
            println!("{digits}");
            // So that the other side has time to show them.
            sleep(Duration::from_secs(6));
            drive.approve_device_link(offer.code, digits, username.into(), password.into()).unwrap();
            println!("let in, {} devices", drive.list_devices().unwrap().len());
        }
        _ => panic!("see the top of this file"),
    }
}
