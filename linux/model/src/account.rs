//! What people do with their account: another password, the recovery key, the code from an authenticator
//! app, a device that was lost, and the end of it.

use drive_ffi::{account, people, trust, two_step, AuthSessionInfo, DriveError};

pub use drive_ffi::two_step::{TwoStepSetup, TwoStepStatus};

use crate::{
    session::Session,
    sign_in::address,
    words::{plain, plain_sign_in},
};

/// What came of a recovery key.
#[derive(Debug)]
pub enum Recovery {
    /// Signed in with the new password, and what else changed.
    Done(Session, String),
    /// The server made its own certificate, so the person has to compare it once.
    Certificate(trust::UnknownCertificate),
}

/// A new password for somebody who forgot theirs.
pub fn recover(server: &str, username: &str, key: &str, new: &str) -> Result<Recovery, String> {
    let server = address(server);
    if let Ok(Some(found)) = trust::find_unknown_certificate(server.clone()) {
        return Ok(Recovery::Certificate(found));
    }
    let made = two_step::recover_account_with_notice(
        server.clone(),
        username.trim().to_string(),
        key.trim().to_string(),
        new.to_string(),
    );
    match made {
        Ok(made) => {
            let changed = if made.two_step_disabled {
                "You have a new password. Two-step sign-in was turned off, so set it up again."
            } else {
                "You have a new password. Your other devices were signed out."
            };
            Ok(Recovery::Done(Session::new(&server, username, made.session), changed.to_string()))
        }
        Err(DriveError::Unauthorized { .. }) => {
            Err("The username or the recovery key is not right.".to_string())
        }
        Err(error) => Err(plain_sign_in(&error)),
    }
}

/// For what needs the password again. A wrong one opens nothing, which is how it shows.
fn with_password(error: &DriveError) -> String {
    match error {
        DriveError::Crypto { .. } | DriveError::Unauthorized { .. } => "The password is not right.".to_string(),
        _ => plain(error),
    }
}

impl Session {
    fn renewed(&self, made: AuthSessionInfo) -> Self {
        Self::new(&self.server, &self.username, made)
    }

    /// Signs out every other device. What was signed in with the old password goes on with this.
    pub fn change_password(&self, current: &str, new: &str) -> Result<Self, String> {
        let made = account::change_password(
            self.server.clone(),
            self.token.clone(),
            self.username.clone(),
            current.to_string(),
            new.to_string(),
        );
        made.map(|made| self.renewed(made)).map_err(|error| with_password(&error))
    }

    /// New keys and a new password, so that a lost device opens nothing that is stored from now on.
    /// The recovery key and the links of file requests hold the old keys and stop working.
    pub fn lock_lost_device_out(&self, current: &str, new: &str) -> Result<Self, String> {
        let made = account::replace_vault_keys(
            self.server.clone(),
            self.token.clone(),
            self.username.clone(),
            current.to_string(),
            new.to_string(),
        );
        made.map(|made| self.renewed(made)).map_err(|error| with_password(&error))
    }

    /// The one before stops working.
    pub fn new_recovery_key(&self, password: &str) -> Result<String, String> {
        self.recovery_key(password).map_err(|error| with_password(&error))
    }

    pub fn two_step(&self) -> Result<TwoStepStatus, DriveError> {
        two_step::get_two_step_status(self.server.clone(), self.token.clone())
    }

    pub fn begin_two_step(&self, password: &str) -> Result<TwoStepSetup, String> {
        let begun = two_step::start_two_step_setup(
            self.server.clone(),
            self.token.clone(),
            self.username.clone(),
            password.to_string(),
        );
        begun.map_err(|error| with_password(&error))
    }

    /// From here on it is on. Gives the backup codes, which are shown only once.
    pub fn finish_two_step(&self, code: &str) -> Result<Vec<String>, String> {
        two_step::confirm_two_step_setup(self.server.clone(), self.token.clone(), digits(code)).map_err(|error| {
            match error {
                DriveError::Unauthorized { .. } | DriveError::Server { status: 400..=403, .. } => {
                    "That code is not right. Type the one that the app shows now. If this took long, go back and \
                     start again."
                        .to_string()
                }
                error => plain(&error),
            }
        })
    }

    pub fn end_two_step(&self, password: &str, code: &str) -> Result<(), String> {
        let ended = two_step::disable_two_step(
            self.server.clone(),
            self.token.clone(),
            self.username.clone(),
            password.to_string(),
            digits(code),
        );
        ended.map_err(|error| with_password(&error))
    }

    /// Everything on the server goes with it.
    pub fn delete_account(&self, password: &str) -> Result<(), String> {
        let deleted = account::delete_account(
            self.server.clone(),
            self.token.clone(),
            self.username.clone(),
            password.to_string(),
        );
        deleted.map_err(|error| with_password(&error))
    }

    /// Takes somebody else off the server, with the admin's own password.
    pub fn remove_person(&self, password: &str, person: &str) -> Result<(), String> {
        let removed = people::remove_person(
            self.server.clone(),
            self.token.clone(),
            self.username.clone(),
            password.to_string(),
            person.to_string(),
        );
        removed.map_err(|error| with_password(&error))
    }
}

/// Authenticator apps show a code in two halves, and people copy it like that.
fn digits(code: &str) -> String {
    code.chars().filter(|letter| !letter.is_whitespace()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_may_be_typed_as_it_is_shown() {
        assert_eq!(digits(" 123 456 "), "123456");
        assert_eq!(digits("abcd-efgh"), "abcd-efgh");
    }

    #[test]
    fn a_wrong_password_is_called_that() {
        assert_eq!(with_password(&DriveError::Crypto { message: "aead".into() }), "The password is not right.");
        assert!(with_password(&DriveError::Network { message: "timeout".into() }).contains("reach the server"));
    }

    #[test]
    fn a_mistyped_recovery_key_is_explained_without_asking_any_server() {
        let recover = |key: &str| recover("http://127.0.0.1:9", "anna", key, "four quite random words").unwrap_err();
        assert!(recover("ABCD-EFGH").contains("recovery key"), "{}", recover("ABCD-EFGH"));
    }
}
