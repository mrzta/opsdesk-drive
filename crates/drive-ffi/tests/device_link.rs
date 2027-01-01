//! Signing in a new device with a QR code, through the real client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test device_link -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::sync::Arc;

use common::{with_hostile_server, with_whole_server};
use drive_core::{decode_b64, encode_b64, seal_for_device, DeviceLinkCode, PqPublicKey, SecretKey};
use drive_ffi::{
    account::change_password,
    device_link::{read_device_link, NewDeviceLink},
    set_up_account, sign_in_account, AuthSessionInfo, DriveClient, DriveError,
};
use sqlx::PgPool;

fn client(server: &str, session: &AuthSessionInfo) -> Arc<DriveClient> {
    DriveClient::from_session(server.into(), session.session_token.clone(), session.kek_b64.clone()).unwrap()
}

/// The admin and Anna, each with a file of their own.
fn two_people(server: &str, dir: &std::path::Path, starting_password: &str) -> [Arc<DriveClient>; 2] {
    let join = |name: &str, code: &str| {
        let session = set_up_account(server.into(), name.into(), code.into(), format!("password of {name}")).unwrap();
        let drive = client(server, &session);
        let path = dir.join(name);
        std::fs::write(&path, format!("written by {name}")).unwrap();
        let path = path.to_string_lossy().into_owned();
        drive.upload_file(path, format!("{name}.txt"), "text/plain".into(), None, false).unwrap();
        drive
    };
    let admin = join("admin", starting_password);
    let invitation = admin.invite_person("Anna".into(), None, None).unwrap();
    [admin, join("anna", &invitation.starting_password)]
}

fn names(drive: &DriveClient) -> Vec<String> {
    drive.list_nodes().unwrap().into_iter().map(|node| node.name).collect()
}

fn is_gone<T: std::fmt::Debug>(result: Result<T, DriveError>) {
    assert!(matches!(result, Err(DriveError::NotFound { .. })), "{result:?}");
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_new_device_gets_into_the_right_drive_both_ways_round(pool: PgPool) {
    with_whole_server(pool, |server, dir, starting_password| {
        for (signed_in, name) in two_people(server, dir, starting_password).iter().zip(["admin", "anna"]) {
            let file = format!("{name}.txt");
            let yes = |code: &str, digits: String| {
                signed_in.approve_device_link(code.into(), digits, name.into(), format!("password of {name}"))
            };
            // The new device shows a code, which the signed-in one scans.
            let new = NewDeviceLink::ask(server.into(), None).unwrap();
            let shown = new.shown().unwrap();
            let scanned = read_device_link(shown.text).unwrap();
            assert_eq!((scanned.server.as_str(), scanned.code.as_str(), scanned.is_offer), (server, shown.code.as_str(), false));
            assert!(new.collect().unwrap().is_none(), "nobody has said yes");
            let digits = signed_in.device_link_digits(shown.code.clone()).unwrap().unwrap();
            assert_eq!(digits, new.digits());
            yes(&shown.code, digits.clone()).unwrap();
            // Only once.
            is_gone(yes(&shown.code, digits));
            let linked = new.collect().unwrap().unwrap();
            assert_eq!(new.collect().unwrap().unwrap(), linked, "asking again gives the same");
            assert_eq!(linked.username, name);
            assert_eq!(names(&client(server, &linked.session)), [file.as_str()]);

            // The signed-in one shows a code, which the new device scans.
            let shown = signed_in.offer_device_link().unwrap();
            assert!(read_device_link(shown.text.clone()).unwrap().is_offer);
            assert!(signed_in.device_link_digits(shown.code.clone()).unwrap().is_none(), "nobody has scanned it");
            let new = NewDeviceLink::ask(server.into(), Some(shown.code.clone())).unwrap();
            assert!(new.shown().is_none());
            is_gone(NewDeviceLink::ask(server.into(), Some(shown.code.clone())).map(|_| ()));
            let digits = signed_in.device_link_digits(shown.code.clone()).unwrap().unwrap();
            assert_eq!(digits, new.digits());
            yes(&shown.code, digits).unwrap();
            let linked = client(server, &new.collect().unwrap().unwrap().session);
            is_gone(signed_in.refuse_device_link(shown.code));
            assert_eq!(names(&linked), [file.as_str()]);
            // It is a device like any other: listed, can let others in, and can be signed out.
            assert_eq!(signed_in.list_devices().unwrap().len(), 3);
            linked.offer_device_link().unwrap();
            linked.sign_out().unwrap();
            assert!(linked.offer_device_link().is_err());

            // The new device may not want it after all, and then is not one.
            let new = NewDeviceLink::ask(server.into(), None).unwrap();
            let code = new.shown().unwrap().code;
            yes(&code, new.digits()).unwrap();
            let linked = client(server, &new.collect().unwrap().unwrap().session);
            new.turn_down();
            assert!(linked.list_devices().is_err());
        }
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn nobody_else_gets_in(pool: PgPool) {
    with_hostile_server(pool, |server, dir, starting_password, sql| {
        let [admin, anna] = two_people(server, dir, starting_password);
        let yes = |drive: &DriveClient, name: &str, code: &str, digits: String| {
            drive.approve_device_link(code.into(), digits, name.into(), format!("password of {name}"))
        };

        // Not with something that is no code, or the code for the other side.
        let new = NewDeviceLink::ask(server.into(), None).unwrap();
        let code = new.shown().unwrap().code;
        assert!(NewDeviceLink::ask(server.into(), Some(code.clone())).is_err());

        // Not after a no, and not with other digits than those that were compared.
        assert!(yes(&admin, "admin", &code, "000 0000".into()).is_err());
        admin.refuse_device_link(code.clone()).unwrap();
        is_gone(new.collect());
        is_gone(admin.device_link_digits(code));

        // Nor with a wrong password, as somebody has who only has the session.
        let new = NewDeviceLink::ask(server.into(), None).unwrap();
        let code = new.shown().unwrap().code;
        let wrong = admin.approve_device_link(code.clone(), new.digits(), "admin".into(), "password of anna".into());
        assert!(wrong.is_err());
        assert!(new.collect().unwrap().is_none());
        yes(&admin, "admin", &code, new.digits()).unwrap();
        // A yes can be taken back until the new device is in, and only by whoever said it.
        is_gone(anna.refuse_device_link(code.clone()));
        admin.refuse_device_link(code.clone()).unwrap();
        is_gone(new.collect());

        // Not through somebody else: only the device that offered it can look and say yes.
        let shown = admin.offer_device_link().unwrap();
        let new = NewDeviceLink::ask(server.into(), Some(shown.code.clone())).unwrap();
        is_gone(anna.device_link_digits(shown.code.clone()));
        is_gone(yes(&anna, "anna", &shown.code, new.digits()));
        is_gone(anna.refuse_device_link(shown.code.clone()));
        assert!(new.collect().unwrap().is_none(), "her no does not count");
        // A new code ends the one before.
        admin.offer_device_link().unwrap();
        is_gone(new.collect());

        // A server that puts a key of its own in between is noticed, both ways round.
        let theirs = NewDeviceLink::ask(server.into(), None).unwrap();
        let shown = admin.offer_device_link().unwrap();
        let new = NewDeviceLink::ask(server.into(), Some(shown.code.clone())).unwrap();
        sql("UPDATE device_links SET public_key = (SELECT public_key FROM device_links WHERE offered_by IS NULL LIMIT 1)
             WHERE offered_by IS NOT NULL");
        assert!(matches!(admin.device_link_digits(shown.code.clone()), Err(DriveError::Integrity { .. })));
        assert!(matches!(yes(&admin, "admin", &shown.code, new.digits()), Err(DriveError::Integrity { .. })));
        let mine = NewDeviceLink::ask(server.into(), None).unwrap();
        sql("UPDATE device_links SET public_key = (SELECT public_key FROM device_links ORDER BY created_at LIMIT 1)");
        assert!(matches!(admin.device_link_digits(mine.shown().unwrap().code), Err(DriveError::Integrity { .. })));
        drop(theirs);
        // A server that answers with a vault of its own, which it can seal for the public key that it knows.
        let mine = NewDeviceLink::ask(server.into(), None).unwrap();
        let theirs = NewDeviceLink::ask(server.into(), None).unwrap();
        yes(&admin, "admin", &theirs.shown().unwrap().code, theirs.digits()).unwrap();
        let before = admin.list_devices().unwrap().len();
        sql("UPDATE device_links SET (sealed, drive, user_id, approved_by) =
             (SELECT sealed, drive, user_id, approved_by FROM device_links WHERE sealed IS NOT NULL) WHERE sealed IS NULL");
        assert!(mine.collect().is_err());
        assert_eq!(admin.list_devices().unwrap().len(), before, "and it leaves no device behind");

        // Not after five minutes, not even if somebody had said yes in time.
        let late = NewDeviceLink::ask(server.into(), None).unwrap();
        let code = late.shown().unwrap().code;
        yes(&admin, "admin", &code, late.digits()).unwrap();
        sql("UPDATE device_links SET created_at = NOW() - INTERVAL '6 minutes'");
        is_gone(late.collect());

        // Not through a device that was signed out after it said yes, as a stolen one could come back like that.
        let session = sign_in_account(server.into(), "anna".into(), "password of anna".into()).unwrap();
        let stolen = client(server, &session);
        let back = NewDeviceLink::ask(server.into(), None).unwrap();
        yes(&stolen, "anna", &back.shown().unwrap().code, back.digits()).unwrap();
        let of_it = anna.list_devices().unwrap().into_iter().find(|device| !device.is_current).unwrap();
        anna.sign_out_device(of_it.device_id).unwrap();
        is_gone(back.collect());
        assert_eq!(anna.list_devices().unwrap().len(), 1);

        // Not more than a few at once from one place, so that nobody takes all of them.
        sql("DELETE FROM device_links");
        let many: Vec<_> = (0..11).map(|_| NewDeviceLink::ask(server.into(), None).map(|_| ())).collect();
        assert!(many[..10].iter().all(Result::is_ok) && many[10].is_err(), "{many:?}");
        admin.offer_device_link().unwrap();
        sql("DELETE FROM device_links");

        // Not somebody who is paused, whose devices do not get in either.
        let new = NewDeviceLink::ask(server.into(), None).unwrap();
        sql("UPDATE people SET paused = TRUE");
        assert!(anna.device_link_digits(new.shown().unwrap().code).is_err());
        sql("UPDATE people SET paused = FALSE");

        // A new password in between, on the device that said yes: the old key opens nothing, and the new device keeps
        // nothing.
        let session = sign_in_account(server.into(), "admin".into(), "password of admin".into()).unwrap();
        let signed_in = client(server, &session);
        let new = NewDeviceLink::ask(server.into(), None).unwrap();
        yes(&signed_in, "admin", &new.shown().unwrap().code, new.digits()).unwrap();
        let (token, old) = (session.session_token, "password of admin".to_string());
        change_password(server.into(), token.clone(), "admin".into(), old, "another password".into()).unwrap();
        let refused = new.collect();
        assert!(!matches!(refused, Ok(_) | Err(DriveError::NotFound { .. })), "{refused:?}");
        let left = sign_in_account(server.into(), "admin".into(), "another password".into()).unwrap();
        assert_eq!(client(server, &left).list_devices().unwrap().len(), 2, "only these two");
    })
    .await;
}

/// What the app sends to show that somebody knows the password.
fn proof_of_password(server: &str, name: &str) -> String {
    let http = reqwest::blocking::Client::new();
    let ask = serde_json::json!({ "account_id": drive_core::derive_account_id(name) });
    let told: serde_json::Value =
        http.post(format!("{server}/api/v1/auth/challenge")).json(&ask).send().unwrap().json().unwrap();
    let salt = decode_b64(told["salt_b64"].as_str().unwrap()).unwrap();
    let split = drive_core::derive_split_auth_keys(name, &format!("password of {name}"), &salt).unwrap();
    encode_b64(split.auth_key.as_bytes())
}

/// What the app never sends, or notices before the server has to.
#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn the_server_does_not_rely_on_the_apps(pool: PgPool) {
    with_hostile_server(pool, |server, dir, starting_password, sql| {
        two_people(server, dir, starting_password);
        let [admin, anna] = ["admin", "anna"].map(|name| {
            sign_in_account(server.into(), name.into(), format!("password of {name}")).unwrap()
        });
        let [admins_proof, annas_proof] = ["admin", "anna"].map(|name| proof_of_password(server, name));
        let phone = client(server, &admin);
        let http = reqwest::blocking::Client::new();
        let place = |code: &DeviceLinkCode| format!("{server}/api/v1/device-links/{}", code.id);
        let key_of = |code: &DeviceLinkCode| -> String {
            let seen = http.get(place(code)).bearer_auth(&anna.session_token).send().unwrap();
            let seen = if seen.status().is_success() {
                seen
            } else {
                http.get(place(code)).bearer_auth(&admin.session_token).send().unwrap()
            };
            seen.json::<serde_json::Value>().unwrap()["public_key_b64"].as_str().unwrap().to_string()
        };
        let put = |code: &DeviceLinkCode, by: &AuthSessionInfo, proof: &str, key: &str, sealed: &[u8]| {
            let body = serde_json::json!({
                "sealed_b64": encode_b64(sealed), "public_key_b64": key, "auth_key_b64": proof,
            });
            http.put(place(code)).bearer_auth(&by.session_token).json(&body).send().unwrap().status().as_u16()
        };
        let read = |text: &str| DeviceLinkCode::read(text).unwrap();

        // Only the device that offered it, only for the key that asked, only with the password, and only once.
        let offer = phone.offer_device_link().unwrap();
        let code = read(&offer.code);
        NewDeviceLink::ask(server.into(), Some(offer.code)).unwrap();
        let key = key_of(&code);
        assert_eq!(put(&code, &anna, &annas_proof, &key, b"sealed"), 404);
        assert_eq!(put(&code, &admin, &admins_proof, "AAAA", b"sealed"), 404);
        assert_eq!(put(&code, &admin, &annas_proof, &key, b"sealed"), 403);
        assert_eq!(put(&code, &admin, &admins_proof, &key, b"sealed"), 204);
        assert_eq!(put(&code, &admin, &admins_proof, &key, b"sealed"), 404);

        // Somebody who saw the code lets the device into her own drive, under the name of its owner.
        let new = NewDeviceLink::ask(server.into(), None).unwrap();
        let text = new.shown().unwrap().code;
        let code = read(&text);
        let key = key_of(&code);
        let public_key = PqPublicKey::from_bytes(&decode_b64(&key).unwrap()).unwrap();
        let kek = SecretKey::from_bytes(decode_b64(&anna.kek_b64).unwrap().try_into().unwrap());
        let sealed = seal_for_device(&code, &public_key, &kek, "admin").unwrap();
        assert_eq!(put(&code, &anna, &annas_proof, &key, &sealed), 204);
        let told = phone.device_link_digits(text);
        assert!(matches!(&told, Err(error) if error.to_string().contains("somebody else")), "{told:?}");
        let refused = new.collect();
        assert!(matches!(refused, Err(DriveError::Integrity { .. })), "{refused:?}");
        assert_eq!(client(server, &anna).list_devices().unwrap().len(), 2, "and it leaves no device behind");

        // Each step ends after five minutes.
        let offered = phone.offer_device_link().unwrap().code;
        let asked = NewDeviceLink::ask(server.into(), None).unwrap().shown().unwrap().code;
        let key = key_of(&read(&asked));
        sql("UPDATE device_links SET created_at = NOW() - INTERVAL '6 minutes'");
        is_gone(NewDeviceLink::ask(server.into(), Some(offered)).map(|_| ()));
        is_gone(phone.device_link_digits(asked.clone()));
        assert_eq!(put(&read(&asked), &admin, &admins_proof, &key, b"sealed"), 404);
    })
    .await;
}
