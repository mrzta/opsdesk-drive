//! The way in. There is no signing up: the admin of the server makes the accounts, and whoever is
//! invited gets a starting password, which only opens the way to a password of their own.

use std::{fmt, sync::Arc, time::Instant};

use drive_ffi::{device_link::NewDeviceLink, people::looks_like_starting_password, shared_folders::is_folder_invitation, trust, two_step, DriveError};

use crate::{
    session::Session,
    words::{plain, plain_sign_in},
};

/// What the person typed.
#[derive(Clone, PartialEq, Eq)]
pub struct Details {
    pub server: String,
    pub username: String,
    pub password: String,
}

impl fmt::Debug for Details {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Details")
    }
}

/// What comes after the sign-in page.
#[derive(Debug)]
pub enum Step {
    SignedIn(Session),
    /// The account asks for a code from an authenticator app.
    Code(Challenge),
    /// The starting password was right. Now the person chooses their own, and without a username that too.
    OwnPassword(Details),
    /// The server made its own certificate, so the person has to compare it once.
    Certificate(trust::UnknownCertificate),
}

#[derive(Clone)]
pub struct Challenge {
    details: Details,
    token: String,
}

impl fmt::Debug for Challenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Challenge")
    }
}

/// Somebody who just chose their own password.
#[derive(Debug)]
pub struct Welcome {
    pub session: Session,
    /// To write down, as it is shown only once. Or why there is none yet.
    pub recovery_key: Result<String, String>,
}

/// The whole address, as people leave out the first part.
pub fn address(typed: &str) -> String {
    let typed = typed.trim();
    if typed.is_empty() || typed.contains("://") {
        typed.to_string()
    } else {
        format!("https://{typed}")
    }
}

pub fn sign_in(typed: Details) -> Result<Step, String> {
    let details = Details {
        server: address(&typed.server),
        username: typed.username.trim().to_string(),
        password: typed.password,
    };
    if let Some(found) = unknown_certificate(&details.server) {
        return Ok(Step::Certificate(found));
    }
    let explain = |error: DriveError| plain_sign_in(&error);
    let status = drive_ffi::check_server_auth_status(details.server.clone()).map_err(explain)?;
    if !status.has_users && !status.needs_admin_login {
        return Err("This server has no account yet and runs an older version. Run its setup line \
                    again, and sign in with the admin login that it shows."
            .to_string());
    }
    // Somebody who was invited joins in the same way as the admin did. With a username it is somebody's own password,
    // which the server must not learn.
    if !status.has_users || has_only_a_starting_password(&details.username, &details.password) {
        let checked = drive_ffi::check_starting_password(
            details.server.clone(),
            details.password.clone(),
        );
        return match checked {
            Ok(()) => Ok(Step::OwnPassword(details)),
            Err(DriveError::Unauthorized { .. }) if status.has_users => {
                Err("This starting password was used already, or it ran out. Ask the person who \
                     invited you for a new one."
                    .to_string())
            }
            Err(error) => Err(explain(error)),
        };
    }
    let begun = two_step::begin_two_step_sign_in(
        details.server.clone(),
        details.username.clone(),
        details.password.clone(),
    )
    .map_err(|error| match error {
        DriveError::Unauthorized { .. } if looks_like_starting_password(details.password.clone()) => {
            format!("{} If this is a starting password, leave the username empty.", plain_sign_in(&error))
        }
        error => explain(error),
    })?;
    Ok(match begun.session {
        Some(made) => Step::SignedIn(Session::new(&details.server, &details.username, made)),
        None => Step::Code(Challenge { token: begun.challenge_token.unwrap_or_default(), details }),
    })
}

/// The way in with the link of an invitation. Until a password is chosen, the server only hears the starting
/// password. `username` is a suggestion, and can be empty.
pub fn accept(server: &str, username: &str, invitation: &Invitation) -> Result<Step, String> {
    let details = Details {
        server: address(server),
        username: username.to_string(),
        password: invitation.code.clone(),
    };
    if let Some(found) = unknown_certificate(&details.server) {
        return Ok(Step::Certificate(found));
    }
    match drive_ffi::check_starting_password(details.server.clone(), details.password.clone()) {
        Ok(()) => Ok(Step::OwnPassword(details)),
        Err(DriveError::Unauthorized { .. }) => Err(
            "This invitation was used already, or it ran out. Ask the person who invited you for a new one.".to_string(),
        ),
        Err(error) => Err(plain(&error)),
    }
}

/// A code on this screen, which a phone that is signed in scans.
pub enum CodeStep {
    Waiting(Arc<NewDeviceLink>),
    /// As with a password, the person has to compare it once.
    Certificate(trust::UnknownCertificate),
}

/// The way in without a password: another device says yes.
pub fn ask_with_code(typed_server: &str) -> Result<CodeStep, String> {
    let server = address(typed_server);
    if let Some(found) = unknown_certificate(&server) {
        return Ok(CodeStep::Certificate(found));
    }
    NewDeviceLink::ask(server, None).map(CodeStep::Waiting).map_err(|error| plain(&error))
}

/// `None` while nobody has said anything. Each code works only once, so until `end` it is no problem when the
/// connection is gone for a moment.
pub fn collect_with_code(typed_server: &str, waiting: &NewDeviceLink, end: Instant) -> Result<Option<Session>, String> {
    match waiting.collect() {
        Ok(linked) => Ok(linked.map(|linked| Session::new(&address(typed_server), &linked.username, linked.session))),
        // The last part is for when the yes came, and the connection was gone just then.
        Err(DriveError::NotFound { .. }) => Err(
            "The other device said no, or it took too long. Start again with a new code. If you did say yes, look \
             under Devices there and sign out the extra one."
                .to_string(),
        ),
        Err(error) if may_pass(&error) && Instant::now() < end => Ok(None),
        Err(error) => Err(plain_link(&error)),
    }
}

/// What is wrong with a code, in words.
pub fn plain_link(error: &DriveError) -> String {
    match error {
        DriveError::NotFound { .. } | DriveError::Integrity { .. } | DriveError::Crypto { .. } => {
            "This code does not work any more. Start again with a new one.".to_string()
        }
        _ => plain(error),
    }
}

/// Whether nothing more comes of a code after this. 409 means that somebody else has answered it.
pub fn ends_link(error: &DriveError) -> bool {
    matches!(
        error,
        DriveError::NotFound { .. }
            | DriveError::Integrity { .. }
            | DriveError::Crypto { .. }
            | DriveError::Server { status: 409, .. }
    )
}

/// Whether asking again may help: the connection is gone for a moment, or the server starts again.
pub fn may_pass(error: &DriveError) -> bool {
    matches!(error, DriveError::Network { .. } | DriveError::Server { status: 429 | 500.., .. })
}

/// Any other problem with the server shows up right after.
fn unknown_certificate(server: &str) -> Option<trust::UnknownCertificate> {
    trust::find_unknown_certificate(server.to_string()).ok().flatten()
}

/// What the link of an invitation says. Whoever has it can join, so it stays out of logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Invitation {
    /// Such as `drive.example.com:8443`.
    pub server: String,
    /// What whoever invited them calls them.
    pub name: Option<String>,
    code: String,
}

impl fmt::Debug for Invitation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Invitation")
    }
}

impl Invitation {
    /// Whether this is meant to be one, complete or not.
    pub fn is_link(text: &str) -> bool {
        text.split_once(':').is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("opsdeskdrive"))
    }

    /// `opsdeskdrive://join?server=HOST[:PORT][&name=NAME]#XXXX-XXXX-XXXX-XXXX` and nothing else, as anybody
    /// can write such a link and put it on a page.
    pub fn read(link: &str) -> Option<Self> {
        let (scheme, rest) = link.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("opsdeskdrive") {
            return None;
        }
        let rest = rest.strip_prefix("join")?;
        let rest = rest.strip_prefix('/').unwrap_or(rest).strip_prefix("?server=")?;
        let (asked, code) = rest.split_once('#')?;
        let (server, name) = match asked.split_once("&name=") {
            Some((server, name)) => (server, Some(name)),
            None => (asked, None),
        };
        // Browsers write the `:` before the port in either way.
        let server = server.replace("%3A", ":").replace("%3a", ":");
        let is_whole = is_place(&server) && name.is_none_or(is_name) && is_code(code);
        is_whole.then(|| Self { server, name: name.map(str::to_string), code: code.to_string() })
    }
}

/// What the link of an invitation to a shared folder says. Whoever has it can come in, so it stays out of logs.
#[derive(Clone, PartialEq, Eq)]
pub struct FolderLink {
    /// Such as `drive.example.com:8443`.
    pub server: String,
    pub code: String,
}

impl fmt::Debug for FolderLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FolderLink")
    }
}

impl FolderLink {
    /// `opsdeskdrive://shared?server=HOST[:PORT]#CODE`, as the page in the browser makes it, or the
    /// `https://HOST[:PORT]/shared#CODE` that people send each other. Nothing else.
    pub fn read(link: &str) -> Option<Self> {
        let (scheme, rest) = link.trim().split_once("://")?;
        let (asked, code) = rest.split_once('#')?;
        let server = if scheme.eq_ignore_ascii_case("opsdeskdrive") {
            let rest = asked.strip_prefix("shared")?;
            rest.strip_prefix('/').unwrap_or(rest).strip_prefix("?server=")?
        } else if ["https", "http"].iter().any(|web| scheme.eq_ignore_ascii_case(web)) {
            asked.strip_suffix('/').unwrap_or(asked).strip_suffix("/shared")?
        } else {
            return None;
        };
        let server = server.replace("%3A", ":").replace("%3a", ":");
        let is_whole = is_place(&server) && is_folder_invitation(code.to_string());
        is_whole.then(|| Self { server, code: code.to_string() })
    }
}

fn is_place(server: &str) -> bool {
    let (host, port) = match server.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (server, None),
    };
    let is_host = (1..=253).contains(&host.len())
        && host.chars().all(|letter| letter.is_ascii_alphanumeric() || letter == '.' || letter == '-');
    let is_port = |port: &str| {
        (1..=5).contains(&port.len())
            && port.chars().all(|digit| digit.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|port| port > 0)
    };
    is_host && port.is_none_or(is_port)
}

fn is_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name.chars().all(|letter| letter.is_ascii_lowercase() || letter.is_ascii_digit() || "._-".contains(letter))
}

fn is_code(code: &str) -> bool {
    let is_part = |part: &str| {
        part.len() == 4 && part.chars().all(|letter| letter.is_ascii_uppercase() || ('2'..='9').contains(&letter))
    };
    code.split('-').count() == 4 && code.split('-').all(is_part)
}

/// A code from the authenticator app, or a backup code.
pub fn enter_code(challenge: &Challenge, code: &str) -> Result<Session, String> {
    let Details { server, username, password } = &challenge.details;
    let made = two_step::complete_two_step_sign_in(
        server.clone(),
        username.clone(),
        password.clone(),
        challenge.token.clone(),
        code.trim().to_string(),
    );
    match made {
        Ok(made) => Ok(Session::new(server, username, made)),
        Err(DriveError::Unauthorized { .. }) => {
            Err("That code is not right, or it took too long. Try again, or go back and sign in again."
                .to_string())
        }
        Err(error) => Err(plain_sign_in(&error)),
    }
}

/// Why this cannot be somebody's own password, if so. Nothing while they have not typed it yet.
pub fn password_problem(password: &str, again: &str) -> Option<&'static str> {
    if !password.is_empty() && password.chars().count() < 12 {
        Some("Use at least 12 characters, such as four random words")
    } else if !again.is_empty() && again != password {
        Some("The two are not the same")
    } else {
        None
    }
}

/// Whether this is somebody who was invited and has no username yet.
pub fn has_only_a_starting_password(username: &str, password: &str) -> bool {
    username.trim().is_empty() && looks_like_starting_password(password.to_string())
}

/// From here on only this password opens the files, and the starting password is worth nothing.
pub fn choose_password(invited: &Details, password: &str) -> Result<Welcome, String> {
    let made = drive_ffi::set_up_account(
        invited.server.clone(),
        invited.username.clone(),
        invited.password.clone(),
        password.to_string(),
    )
    .map_err(|error| plain_sign_in(&error))?;
    let session = Session::new(&invited.server, &invited.username, made);
    let recovery_key = session.recovery_key(password).map_err(|error| plain(&error));
    Ok(Welcome { session, recovery_key })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_link_to_a_shared_folder_is_read_only_if_it_is_whole() {
        let code = format!("folder.{}.{}", "0".repeat(32), "A".repeat(43));
        let read = |link: String| FolderLink::read(&link).map(|link| (link.server, link.code));
        let whole = Some(("drive.example.com:8443".to_string(), code.clone()));
        assert_eq!(read(format!("opsdeskdrive://shared?server=drive.example.com%3A8443#{code}")), whole);
        assert_eq!(read(format!("https://drive.example.com:8443/shared#{code}\n")), whole);
        for wrong in [
            format!("opsdeskdrive://join?server=drive.example.com#{code}"),
            format!("opsdeskdrive://shared?server=me@evil.example#{code}"),
            format!("https://drive.example.com/other/shared#{code}"),
            format!("ftp://drive.example.com/shared#{code}"),
            format!("https://drive.example.com/shared#{}", &code[1..]),
            code.clone(),
        ] {
            assert_eq!(read(wrong.clone()), None, "{wrong}");
        }
        assert!(!format!("{:?}", FolderLink::read(&format!("https://a.b/shared#{code}"))).contains(&code));
    }

    #[test]
    fn only_a_code_that_is_over_ends_the_wait() {
        let server = |status, message: &str| DriveError::Server { status, message: message.to_string() };
        for over in [
            DriveError::NotFound { message: "gone".into() },
            DriveError::Integrity { message: "another key".into() },
            DriveError::Crypto { message: "aead".into() },
        ] {
            assert_eq!(plain_link(&over), "This code does not work any more. Start again with a new one.");
            assert!(ends_link(&over) && !may_pass(&over));
        }
        let taken = server(409, "somebody else has answered this code already; say no on the new device");
        assert!(ends_link(&taken));
        assert_eq!(plain_link(&taken), "Somebody else has answered this code already; say no on the new device.");
        for passing in [DriveError::Network { message: "reset".into() }, server(429, ""), server(503, "")] {
            assert!(may_pass(&passing) && !ends_link(&passing));
        }
        let wrong = server(403, "the current password is wrong");
        assert!(!ends_link(&wrong) && !may_pass(&wrong));
        assert_eq!(plain_link(&wrong), "The current password is wrong.");
    }

    #[test]
    fn the_address_may_be_typed_without_its_first_part() {
        assert_eq!(address(" drive.example.com "), "https://drive.example.com");
        assert_eq!(address("http://localhost:8080"), "http://localhost:8080");
        assert_eq!(address("  "), "");
    }

    #[test]
    fn a_password_of_ones_own_is_long_and_typed_twice() {
        assert_eq!(password_problem("", ""), None);
        assert!(password_problem("short", "").unwrap().contains("12 characters"));
        assert_eq!(password_problem("four random words", ""), None);
        assert_eq!(password_problem("four random words", "four random"), Some("The two are not the same"));
        assert_eq!(password_problem("four random words", "four random words"), None);
        // Letters count, not the bytes that they take.
        assert!(password_problem("ääääääää", "").is_some());
    }

    #[test]
    fn an_invitation_says_where_to_and_for_whom() {
        const CODE: &str = "K7QF-92MD-WX4T-HB3N";
        let read = |link: &str| Invitation::read(&format!("{link}#{CODE}")).map(|found| {
            assert_eq!(found.code, CODE);
            (found.server, found.name)
        });
        let to = |server: &str, name: Option<&str>| Some((server.to_string(), name.map(str::to_string)));
        assert_eq!(read("opsdeskdrive://join?server=drive.example.com"), to("drive.example.com", None));
        assert_eq!(read("opsdeskdrive://join/?server=drive.example.com"), to("drive.example.com", None));
        assert_eq!(read("OpsDeskDrive://join?server=Drive-2.example.com"), to("Drive-2.example.com", None));
        assert_eq!(read("opsdeskdrive://join?server=10.0.0.5%3A9443&name=anna"), to("10.0.0.5:9443", Some("anna")));
        assert_eq!(read("opsdeskdrive://join?server=drive.lan:443&name=a.b_c-9"), to("drive.lan:443", Some("a.b_c-9")));
    }

    #[test]
    fn an_invitation_that_is_not_whole_or_holds_more_is_refused() {
        let long_name = format!("opsdeskdrive://join?server=a.example&name={}#K7QF-92MD-WX4T-HB3N", "a".repeat(41));
        let long_host = format!("opsdeskdrive://join?server={}#K7QF-92MD-WX4T-HB3N", "a".repeat(254));
        for link in [
            "",
            "opsdeskdrive:",
            "opsdeskdrive://join",
            "opsdeskdrive://join#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=drive.example.com",
            "opsdeskdrive://join?server=drive.example.com#",
            "opsdeskdrive://join?server=drive.example.com#short",
            "opsdeskdrive://join?server=drive.example.com#K7QF-92MD-WX4T",
            "opsdeskdrive://join?server=drive.example.com#K7QF-92MD-WX4T-HB3N-HB3N",
            "opsdeskdrive://join?server=drive.example.com#k7qf-92md-wx4t-hb3n",
            "opsdeskdrive://join?server=drive.example.com#K7QF-92MD-WX4T-HB31",
            "opsdeskdrive://join?server=drive.example.com#K7QF-92MD-WX4T-HB3N\n--more",
            "opsdeskdrive://join?server=drive.example.com#K7QF-92MD-WX4T-HB3N ",
            "opsdeskdrive://join?server=drive.example.com/evil#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=me@evil.example#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=drive.example.com%2Fevil#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=drivé.example#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=drive.example.com:#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=drive.example.com:0#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=drive.example.com:70000#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=drive.example.com:1:2#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=:443#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=a.example&name=#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=a.example&name=Anna#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=a.example&name=an%20na#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=a.example&name=anna&name=ben#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?server=a.example&more=1#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://join?name=anna&server=a.example#K7QF-92MD-WX4T-HB3N",
            "opsdeskdrive://other?server=a.example#K7QF-92MD-WX4T-HB3N",
            "https://join?server=a.example#K7QF-92MD-WX4T-HB3N",
            &long_name,
            &long_host,
        ] {
            assert_eq!(Invitation::read(link), None, "{link}");
        }
    }

    #[test]
    fn only_our_own_links_are_taken_for_invitations() {
        assert!(Invitation::is_link("opsdeskdrive://join") && Invitation::is_link("OPSDESKDRIVE:x"));
        assert!(!Invitation::is_link("/home/anna/opsdeskdrive") && !Invitation::is_link("https://example.com"));
    }

    #[test]
    fn a_starting_password_alone_is_enough() {
        assert!(has_only_a_starting_password(" ", "K7QF-92MD-WX4T-HB3N"));
        assert!(!has_only_a_starting_password("anna", "K7QF-92MD-WX4T-HB3N"));
        assert!(!has_only_a_starting_password("", "four quite random words"));
    }

    #[test]
    fn what_was_typed_stays_out_of_logs() {
        let invitation = Invitation::read("opsdeskdrive://join?server=a.example#K7QF-92MD-WX4T-HB3N").unwrap();
        assert_eq!(format!("{invitation:?}"), "Invitation");
        let details = Details { server: "s".into(), username: "u".into(), password: "hunter2".into() };
        assert!(!format!("{:?}", Step::OwnPassword(details)).contains("hunter2"));
    }

    #[test]
    fn a_wrong_address_is_explained_without_asking_any_server() {
        let typed = |server: &str| Details {
            server: server.into(),
            username: "anna".into(),
            password: "a long password".into(),
        };
        assert!(sign_in(typed("")).unwrap_err().ends_with('.'));
        // Not without encryption on the way, except on this computer itself.
        assert!(sign_in(typed("http://drive.example.com")).is_err());
    }
}
