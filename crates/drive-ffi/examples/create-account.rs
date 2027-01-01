//! usage: create-account SERVER EMAIL PASSWORD STARTING_PASSWORD
//! Gives a new test server its account, so that a test can sign in to it.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [server, email, password, starting_password] = args.as_slice() else {
        panic!("usage: create-account SERVER EMAIL PASSWORD STARTING_PASSWORD");
    };
    // One that it made itself is fine for a test server.
    let found = drive_ffi::trust::find_unknown_certificate(server.clone()).unwrap();
    let server = found.map_or_else(|| server.clone(), |found| found.trusted_address);
    drive_ffi::set_up_account(server, email.clone(), starting_password.clone(), password.clone()).unwrap();
}
