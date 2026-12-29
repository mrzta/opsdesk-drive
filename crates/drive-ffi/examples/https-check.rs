//! Run on a phone: does signing in reach a server over HTTPS? Android checks certificates in its
//! own way, which plain HTTP to a test server says nothing about. The site is not a drive server,
//! so any answer from it will do.

use drive_ffi::{two_step::begin_two_step_sign_in, DriveClient, DriveError};

fn main() {
    let site = || "https://example.com".to_string();
    let answered = |what: &str, result: Result<(), DriveError>| match result {
        Err(DriveError::Server { .. } | DriveError::NotFound { .. } | DriveError::Unauthorized { .. }) => {
            println!("{what}: answered over HTTPS");
        }
        other => panic!("{what}: {other:?}"),
    };
    answered("sign in", begin_two_step_sign_in(site(), "bob@mail.test".into(), "pw".into()).map(drop));
    let client = DriveClient::new(site(), Some("token".into()), "pw".into()).unwrap();
    answered("use the drive", client.get_usage().map(drop));
}
