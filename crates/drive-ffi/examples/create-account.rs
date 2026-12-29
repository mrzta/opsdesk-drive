//! usage: create-account SERVER EMAIL PASSWORD STARTING_PASSWORD
//! Gives a new test server its account, so that a test can sign in to it.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [server, email, password, starting_password] = args.as_slice() else {
        panic!("usage: create-account SERVER EMAIL PASSWORD STARTING_PASSWORD");
    };
    drive_ffi::set_up_account(server.clone(), email.clone(), starting_password.clone(), password.clone()).unwrap();
}
