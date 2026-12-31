//! Several people on one server through the real client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test people -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::sync::Arc;

use common::{with_server, with_whole_server};
use drive_ffi::{
    account::delete_account,
    check_starting_password,
    people::{looks_like_starting_password, remove_person, MailSettings},
    register_account, set_up_account, sign_in_account, AuthSessionInfo, DriveClient, DriveError,
};
use sqlx::PgPool;

const ADMIN: &str = "correct horse battery";
const ANNA: &str = "green tea every morning";

fn client(server: &str, session: &AuthSessionInfo) -> Arc<DriveClient> {
    DriveClient::from_session(server.into(), session.session_token.clone(), session.kek_b64.clone())
        .unwrap()
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn the_owner_sees_what_the_server_has_to_say(pool: PgPool) {
    let rows = pool.clone();
    with_server(pool, move |server, _| {
        let session = register_account(server.into(), "owner@example.com".into(), ADMIN.into()).unwrap();
        let drive = client(server, &session);
        assert!(drive.get_usage().unwrap().warnings.is_empty());
        // As the server writes it down, and something that only a newer server knows.
        let noted = "INSERT INTO server_warnings (kind) VALUES ('backup_failed'), ('from_a_newer_server')";
        tokio::runtime::Handle::current().block_on(sqlx::query(noted).execute(&rows)).unwrap();
        assert_eq!(drive.get_usage().unwrap().warnings, ["The last backup of the server did not work."]);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn somebody_is_invited_joins_and_is_removed(pool: PgPool) {
    with_whole_server(pool, |server, dir, starting_password| {
        let s = || server.to_string();
        let session =
            set_up_account(s(), "admin".into(), starting_password.into(), ADMIN.into()).unwrap();
        let admin = client(server, &session);
        assert_eq!(admin.get_usage().unwrap().is_admin, Some(true));

        let invitation =
            admin.invite_person("Anna".into(), Some("anna@example.com".into()), Some(50_000_000)).unwrap();
        assert_eq!(invitation.link, format!("{server}/join#{}&name=anna", invitation.starting_password));
        assert!(looks_like_starting_password(invitation.starting_password.clone()));
        let people = admin.list_people().unwrap();
        assert_eq!((people.len(), people[0].name.as_deref()), (1, Some("Anna")));
        assert_eq!(people[0].email.as_deref(), Some("anna@example.com"));
        assert_eq!(people[0].joined_at, None);

        // She joins with it and chooses a password of her own.
        let code = invitation.starting_password.clone();
        check_starting_password(s(), code.clone()).unwrap();
        let taken = set_up_account(s(), "admin".into(), code.clone(), ANNA.into()).unwrap_err();
        assert!(matches!(&taken, DriveError::Server { status: 409, .. }), "{taken}");
        let joined = set_up_account(s(), "Anna".into(), code.clone(), ANNA.into()).unwrap();
        assert!(check_starting_password(s(), code).is_err());
        let anna = client(server, &joined);
        let usage = anna.get_usage().unwrap();
        assert_eq!((usage.is_admin, usage.limit_bytes), (Some(false), Some(50_000_000)));
        assert!(matches!(anna.list_people(), Err(DriveError::Server { status: 403, .. })));

        // Each has files that the other does not see, and opens them after signing in again.
        for (name, drive) in [("admin", &admin), ("anna", &anna)] {
            let path = dir.join(format!("{name}.txt"));
            std::fs::write(&path, format!("written by {name}")).unwrap();
            drive
                .upload_file(
                    path.to_string_lossy().into_owned(),
                    format!("{name}.txt"),
                    "text/plain".into(),
                    None,
                    false,
                )
                .unwrap();
        }
        let again = client(server, &sign_in_account(s(), "anna".into(), ANNA.into()).unwrap());
        let nodes = again.list_nodes().unwrap();
        assert_eq!(nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["anna.txt"]);
        let back = dir.join("back.txt");
        again.download_file(nodes[0].node_id.clone(), back.to_string_lossy().into_owned()).unwrap();
        assert_eq!(std::fs::read_to_string(&back).unwrap(), "written by anna");
        assert_eq!(admin.list_nodes().unwrap().len(), 1);

        let person = admin.list_people().unwrap().remove(0);
        assert!(person.joined_at.is_some() && person.used_bytes > 0 && person.devices == 2);
        assert_eq!(person.file_count, 1);
        let stats = admin.server_stats().unwrap();
        assert_eq!((stats.people, stats.invited), (1, 0));
        assert_eq!(stats.used_bytes, stats.admin_used_bytes + person.used_bytes);
        assert_eq!(stats.days.len(), 1);
        // What the server says about its health, as the console reads it.
        let health = admin.server_health().unwrap().expect("this server can tell");
        let ids: Vec<&str> = health.checks.iter().map(|check| check.id.as_str()).collect();
        assert_eq!(ids, ["copies", "database", "storage", "backup", "updates", "sign_ins", "requests", "mail"]);
        let database = health.database.unwrap();
        assert!(database.version.is_some() && database.answer_ms.unwrap() > 0.0 && !database.tables.is_empty());
        assert_eq!(health.storage.unwrap().kind.as_deref(), Some("folder"));
        assert_eq!(health.backup.unwrap().on, Some(false));
        assert_eq!(health.sign_ins.unwrap().devices, Some(3));
        assert!(health.traffic.unwrap().points[0].requests > 0);
        assert!(health.state.is_some() && health.checked_at.is_some() && health.problems.is_empty());
        assert_eq!(admin.mail_settings().unwrap(), None);
        // Where warnings about the server go is kept with its email. Nothing is wrong so far.
        assert!(stats.warns && admin.get_usage().unwrap().warnings.is_empty());
        let mail = MailSettings {
            host: "127.0.0.1".into(),
            port: 465,
            security: "tls".into(),
            username: "drive".into(),
            sender: "Our drive <drive@example.com>".into(),
            has_password: false,
            warn_to: Some("me@example.com".into()),
        };
        admin.save_mail_settings(mail.clone(), None).unwrap();
        assert_eq!(admin.mail_settings().unwrap(), Some(mail));
        admin.forget_mail_settings().unwrap();

        // A pause, and back.
        let id = person.person_id.clone();
        let change = |paused| admin.change_person(id.clone(), "Anna B.".into(), None, None, paused).unwrap();
        change(true);
        let refused = again.list_nodes().unwrap_err();
        assert!(refused.to_string().contains("paused"), "{refused}");
        change(false);
        assert_eq!(again.list_nodes().unwrap().len(), 1);
        assert_eq!(admin.list_people().unwrap()[0].name.as_deref(), Some("Anna B."));

        let token = session.session_token.clone();
        assert!(delete_account(s(), token.clone(), "admin".into(), ADMIN.into()).is_err());
        assert!(remove_person(s(), token.clone(), "admin".into(), ANNA.into(), id.clone()).is_err());
        remove_person(s(), token, "admin".into(), ADMIN.into(), id).unwrap();
        assert!(matches!(again.list_nodes(), Err(DriveError::Unauthorized { .. })));
        assert!(sign_in_account(s(), "anna".into(), ANNA.into()).is_err());
        assert!(admin.list_people().unwrap().is_empty());
        assert_eq!(admin.list_nodes().unwrap().len(), 1);
    })
    .await;
}
