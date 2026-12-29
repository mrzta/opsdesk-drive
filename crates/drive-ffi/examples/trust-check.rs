//! usage: trust-check SERVER OTHER
//! Both have certificates they made themselves. Run by scripts/test-self-signed.sh.

use drive_ffi::{check_server_auth_status, trust::find_unknown_certificate, DriveError};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [server, other] = args.as_slice() else {
        panic!("usage: trust-check SERVER OTHER");
    };
    let refused = |address: &str| {
        let result = check_server_auth_status(address.to_string());
        assert!(matches!(result, Err(DriveError::Network { .. })), "{address}: {result:?}");
    };
    refused(server);
    let found = find_unknown_certificate(server.clone())
        .expect("the server could not be asked")
        .expect("the certificate was not noticed");
    assert!(!found.changed);
    check_server_auth_status(found.trusted_address.clone()).expect("trusted, but refused");
    assert!(find_unknown_certificate(found.trusted_address.clone()).unwrap().is_none());

    // The same address with another certificate, as when somebody gets in between.
    let certificate = found.trusted_address.split_once('#').unwrap().1;
    let swapped = format!("{other}#{certificate}");
    refused(&swapped);
    assert!(find_unknown_certificate(swapped).unwrap().unwrap().changed, "the swap was not noticed");
    println!("{}", found.fingerprint);
}
