//! Folders that several people share, through the real client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test shared_folders -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::{path::Path, sync::Arc};

use common::{with_lying_server, with_whole_server, Hostile, TOKEN};
use drive_core::{
    decode_b64, encode_b64, encrypt_pq_secret_key, generate_key, generate_pq_keypair, generate_salt, open_folder_key,
    open_folder_name, seal_folder_key, seal_folder_name, seal_older_keys, unwrap_master_key_with_kek, verify_metadata,
    wrap_master_key_with_kek, EncryptedMasterKey, FolderInvite, NodeBinding, NodeKind, OlderKeys, SecretKey, VaultKeys,
};
use drive_ffi::{
    account::replace_vault_keys,
    people::remove_person,
    set_up_account,
    shared_folders::{is_folder_invitation, FolderRole},
    AuthSessionInfo, DriveClient, DriveError, TransferProgress,
};
use reqwest::{blocking::Client, Method};
use sqlx::PgPool;

struct Person {
    name: &'static str,
    session: AuthSessionInfo,
    drive: Arc<DriveClient>,
}

fn password(name: &str) -> String {
    format!("password of {name}")
}

fn client(server: &str, session: &AuthSessionInfo) -> Arc<DriveClient> {
    DriveClient::from_session(server.into(), session.session_token.clone(), session.kek_b64.clone()).unwrap()
}

fn join(server: &str, name: &'static str, code: &str) -> Person {
    let session = set_up_account(server.into(), name.into(), code.into(), password(name)).unwrap();
    Person { name, drive: client(server, &session), session }
}

fn invited(server: &str, admin: &Person, name: &'static str, limit: Option<u64>) -> Person {
    let invitation = admin.drive.invite_person(name.into(), None, limit).unwrap();
    join(server, name, &invitation.starting_password)
}

fn upload(dir: &Path, drive: &DriveClient, name: &str, contents: &[u8]) -> Result<String, DriveError> {
    let path = dir.join("source");
    std::fs::write(&path, contents).unwrap();
    drive.upload_file(path.to_string_lossy().into_owned(), name.into(), "text/plain".into(), None, false).map(|stored| stored.node_id)
}

fn download(dir: &Path, drive: &DriveClient, node: &str) -> Result<Vec<u8>, DriveError> {
    let path = dir.join("back");
    drive.download_file(node.into(), path.to_string_lossy().into_owned())?;
    Ok(std::fs::read(path).unwrap())
}

fn names(drive: &DriveClient) -> Vec<String> {
    let mut names: Vec<String> = drive.list_nodes().unwrap().into_iter().map(|node| node.name).collect();
    names.sort();
    names
}

fn refused<T: std::fmt::Debug>(result: Result<T, DriveError>) {
    assert!(matches!(result, Err(DriveError::Server { status: 403, .. })), "{result:?}");
}

fn is_gone<T: std::fmt::Debug>(result: Result<T, DriveError>) {
    assert!(matches!(result, Err(DriveError::NotFound { .. })), "{result:?}");
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn each_member_can_do_what_their_role_allows(pool: PgPool) {
    with_whole_server(pool, |server, dir, starting_password| {
        let admin = join(server, "admin", starting_password);
        let [anna, ben, carl] = ["anna", "ben", "carl"].map(|name| invited(server, &admin, name, None));
        upload(dir, &anna.drive, "private.txt", b"of anna alone").unwrap();

        // Anna makes a folder and lets the two others in.
        let id = anna.drive.create_shared_folder("  Family ".into(), "Anna".into()).unwrap();
        let invite = |role| anna.drive.invite_to_folder(id.clone(), role).unwrap();
        let for_admin = invite(FolderRole::Editor);
        assert!(for_admin.link.starts_with(&format!("{server}/shared#folder.")));
        assert!(is_folder_invitation(for_admin.link.clone()) && !is_folder_invitation(server.into()));
        let offered = admin.drive.look_at_folder_invitation(for_admin.link.clone()).unwrap();
        assert_eq!((offered.name.as_str(), offered.role), ("Family", FolderRole::Editor));
        assert!(admin.drive.list_shared_folders().unwrap().is_empty(), "looking is not joining");
        assert_eq!(admin.drive.accept_folder_invitation(for_admin.link.clone(), "The admin".into()).unwrap(), id);
        ben.drive.accept_folder_invitation(invite(FolderRole::Viewer).link, "Ben".into()).unwrap();
        // It works once, and not for somebody who is in already.
        is_gone(carl.drive.look_at_folder_invitation(for_admin.link.clone()));
        is_gone(carl.drive.accept_folder_invitation(for_admin.link, "Carl".into()));
        let another = invite(FolderRole::Editor);
        assert!(ben.drive.accept_folder_invitation(another.link.clone(), "Ben".into()).is_err());
        assert_eq!(anna.drive.list_folder_invites(id.clone()).unwrap().len(), 1, "it is still there for somebody else");
        anna.drive.take_back_folder_invite(id.clone(), another.invite_id).unwrap();
        is_gone(carl.drive.accept_folder_invitation(another.link, "Carl".into()));

        let open = |person: &Person| person.drive.open_shared_folder(id.clone()).unwrap();
        let (of_anna, of_admin, of_ben) = (open(&anna), open(&admin), open(&ben));
        for (person, role) in [(&anna, FolderRole::Owner), (&admin, FolderRole::Editor), (&ben, FolderRole::Viewer)] {
            let folders = person.drive.list_shared_folders().unwrap();
            assert_eq!((folders.len(), folders[0].name.as_deref(), folders[0].role), (1, Some("Family"), role), "{}", person.name);
            let mut members: Vec<_> = person.drive.list_folder_members(id.clone()).unwrap().into_iter().map(|m| m.name.unwrap()).collect();
            members.sort();
            assert_eq!(members, ["Anna", "Ben", "The admin"]);
        }

        // Everybody sees what an editor adds and changes, and nobody anything of somebody's own drive.
        let file = upload(dir, &of_admin, "plan.txt", b"the plan").unwrap();
        for folder in [&of_anna, &of_admin, &of_ben] {
            assert_eq!(names(folder), ["plan.txt"]);
            assert_eq!(download(dir, folder, &file).unwrap(), b"the plan");
        }
        assert_eq!(names(&anna.drive), ["private.txt"]);
        assert!(names(&admin.drive).is_empty() && names(&ben.drive).is_empty());
        of_anna.rename_node(file.clone(), "better plan.txt".into(), None).unwrap();
        assert_eq!(names(&of_ben), ["better plan.txt"]);
        assert!(!of_ben.list_changes(0, 0).unwrap().is_empty());

        // Whoever only looks changes nothing.
        refused(upload(dir, &of_ben, "mine.txt", b"x"));
        refused(of_ben.create_folder("mine".into(), None));
        refused(of_ben.delete_node(file.clone()));
        refused(of_ben.rename_node(file.clone(), "x".into(), None));
        refused(ben.drive.invite_to_folder(id.clone(), FolderRole::Viewer));
        refused(ben.drive.rename_shared_folder(id.clone(), "Mine".into()));
        // An editor deletes, but what they delete can be brought back, and is not theirs to delete for good.
        of_admin.delete_node(file.clone()).unwrap();
        refused(of_admin.delete_forever(file.clone()));
        refused(of_admin.empty_trash());
        refused(admin.drive.delete_shared_folder(id.clone()));
        let anna_in_it = anna.drive.list_folder_members(id.clone()).unwrap().into_iter().find(|m| m.is_me).unwrap();
        refused(admin.drive.remove_folder_member(id.clone(), anna_in_it.member_id.clone(), false));
        refused(admin.drive.change_folder_member(id.clone(), anna_in_it.member_id.clone(), FolderRole::Viewer));
        of_anna.restore_from_trash(file.clone(), false).unwrap();
        assert_eq!(names(&of_ben), ["better plan.txt"]);

        // More rights, and fewer, from one request to the next.
        let member = |name: &str| {
            let members = anna.drive.list_folder_members(id.clone()).unwrap();
            members.into_iter().find(|m| m.name.as_deref() == Some(name)).unwrap().member_id
        };
        anna.drive.change_folder_member(id.clone(), member("Ben"), FolderRole::Editor).unwrap();
        upload(dir, &of_ben, "from ben.txt", b"now I may").unwrap();
        assert!(anna.drive.change_folder_member(id.clone(), member("Ben"), FolderRole::Owner).is_err());
        anna.drive.change_folder_member(id.clone(), member("Ben"), FolderRole::Viewer).unwrap();
        refused(upload(dir, &of_ben, "again.txt", b"x"));

        // Taken out: at once, also with everything that Ben's app still remembers, and with a second link that he has.
        let second = invite(FolderRole::Editor).link;
        anna.drive.remove_folder_member(id.clone(), member("Ben"), true).unwrap();
        is_gone(ben.drive.accept_folder_invitation(second, "Ben".into()));
        assert_eq!(anna.drive.list_shared_folders().unwrap()[0].problem, None);
        is_gone(download(dir, &of_ben, &file));
        is_gone(of_ben.list_nodes());
        assert!(ben.drive.list_shared_folders().unwrap().is_empty());
        // The admin leaves by himself, and the owner cannot.
        admin.drive.remove_folder_member(id.clone(), member("The admin"), false).unwrap();
        is_gone(of_admin.list_nodes());
        assert!(anna.drive.remove_folder_member(id.clone(), anna_in_it.member_id, false).is_err());

        anna.drive.rename_shared_folder(id.clone(), "Only me".into()).unwrap();
        assert_eq!(anna.drive.list_shared_folders().unwrap()[0].name.as_deref(), Some("Only me"));
        assert_eq!(admin.drive.list_people().unwrap().len(), 3, "a folder is nobody");
        assert_eq!(admin.drive.server_stats().unwrap().people, 3);
        anna.drive.delete_shared_folder(id.clone()).unwrap();
        is_gone(of_anna.list_nodes());
        assert!(anna.drive.list_shared_folders().unwrap().is_empty());
        assert_eq!(names(&anna.drive), ["private.txt"]);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn nobody_else_gets_in_whatever_they_send(pool: PgPool) {
    with_whole_server(pool, |server, dir, starting_password| {
        let admin = join(server, "admin", starting_password);
        let [anna, carl] = ["anna", "carl"].map(|name| invited(server, &admin, name, None));
        let id = anna.drive.create_shared_folder("Secret".into(), "Anna".into()).unwrap();
        let folder = anna.drive.open_shared_folder(id.clone()).unwrap();
        let file = upload(dir, &folder, "a.txt", b"a").unwrap();
        let viewer = invited(server, &admin, "vera", None);
        viewer.drive.accept_folder_invitation(anna.drive.invite_to_folder(id.clone(), FolderRole::Viewer).unwrap().link, "Vera".into()).unwrap();

        let http = Client::new();
        let send = |method: Method, path: &str, token: &str, folder: &str| {
            let request = http.request(method, format!("{server}/api/v1/{path}")).header("x-opsdesk-folder", folder).header("x-opsdesk-folder-key", "1");
            let request = if token.is_empty() { request } else { request.bearer_auth(token) };
            request.json(&serde_json::json!({})).send().unwrap().status().as_u16()
        };
        let [of_anna, of_carl, of_admin, of_vera] =
            [&anna, &carl, &admin, &viewer].map(|person| person.session.session_token.clone());
        assert_eq!(send(Method::GET, "nodes", &of_anna, &id), 200);
        // Somebody else, the admin of the server, the token for scripts, and nobody.
        for path in ["nodes", "sync/changes?since=0", "keystore/default", &format!("nodes/{file}"), "trash"] {
            assert_eq!(send(Method::GET, path, &of_carl, &id), 404, "{path}");
            assert_eq!(send(Method::GET, path, &of_admin, &id), 404, "{path}");
            assert_eq!(send(Method::GET, path, TOKEN, &id), 401, "{path}");
            assert_eq!(send(Method::GET, path, "", &id), 401, "{path}");
        }
        // Somebody's own drive is no shared folder, and nor is anything else.
        let ids: Vec<String> = admin.drive.list_people().unwrap().into_iter().map(|person| person.person_id).collect();
        for drive in ids.iter().map(String::as_str).chain(["00000000-0000-0000-0000-000000000000"]) {
            for token in [&of_anna, &of_carl, &of_admin] {
                assert_eq!(send(Method::GET, "nodes", token, drive), 404, "{drive}");
            }
        }
        assert_eq!(send(Method::GET, "nodes", &of_anna, "../people"), 400);
        // Even the owner reaches nothing in it that is about a person.
        for (method, path) in [
            (Method::GET, "devices"), (Method::GET, "auth/two-step"), (Method::POST, "auth/password"),
            (Method::POST, "auth/new-keys"), (Method::PUT, "keystore/default"),
            (Method::GET, "shares"), (Method::POST, "shares"), (Method::GET, "requests"), (Method::GET, "photo-search/packs"),
        ] {
            assert_eq!(send(method, path, &of_anna, &id), 403, "{path}");
        }
        // Signing up is about the server, whatever folder is named with it. Nothing is made in the folder.
        assert_eq!(send(Method::POST, "auth/register", &of_anna, &id), 422);
        assert_eq!(send(Method::DELETE, "trash", &of_vera, &id), 403);
        assert_eq!(send(Method::PUT, "keystore/default", &of_vera, &id), 403);
        // The admin manages people, and not what they share.
        assert!(remove_person(server.into(), of_admin.clone(), "admin".into(), password("admin"), id.clone()).is_err());
        assert!(admin.drive.invite_again(id.clone()).is_err());
        assert_eq!(names(&folder), ["a.txt"]);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn it_counts_for_its_owner_and_goes_with_them(pool: PgPool) {
    with_whole_server(pool, |server, dir, starting_password| {
        let admin = join(server, "admin", starting_password);
        let anna = invited(server, &admin, "anna", Some(1_000_000));
        let ben = invited(server, &admin, "ben", None);
        let id = anna.drive.create_shared_folder("Photos".into(), "Anna".into()).unwrap();
        ben.drive.accept_folder_invitation(anna.drive.invite_to_folder(id.clone(), FolderRole::Editor).unwrap().link, "Ben".into()).unwrap();
        let of_ben = ben.drive.open_shared_folder(id.clone()).unwrap();

        // Ben has no limit, but the folder is Anna's.
        upload(dir, &of_ben, "one", &[1; 400_000]).unwrap();
        upload(dir, &anna.drive, "two", &[2; 400_000]).unwrap();
        for full in [upload(dir, &of_ben, "three", &[3; 400_000]), upload(dir, &anna.drive, "three", &[3; 400_000])] {
            assert!(matches!(full, Err(DriveError::Server { status: 507, .. })), "{full:?}");
        }
        upload(dir, &ben.drive, "three", &[3; 400_000]).unwrap();
        let used = |name: &str| {
            let people = admin.drive.list_people().unwrap();
            people.into_iter().find(|person| person.name.as_deref() == Some(name)).unwrap().used_bytes
        };
        assert!((800_000..900_000).contains(&used("anna")), "{}", used("anna"));
        assert!((400_000..500_000).contains(&used("ben")));

        // With new keys after a lost device, the folder still opens, and is sealed with the new ones from then on.
        let renewed = replace_vault_keys(
            server.into(), anna.session.session_token.clone(), "anna".into(), password("anna"), "another password".into(),
        ).unwrap();
        let again = client(server, &renewed);
        for _ in 0..2 {
            assert_eq!(names(&again.open_shared_folder(id.clone()).unwrap()), ["one"]);
        }

        // Anna is removed, and with her what she shared.
        let person = admin.drive.list_people().unwrap().into_iter().find(|p| p.name.as_deref() == Some("anna")).unwrap();
        remove_person(server.into(), admin.session.session_token.clone(), "admin".into(), password("admin"), person.person_id).unwrap();
        is_gone(of_ben.list_nodes());
        assert!(ben.drive.list_shared_folders().unwrap().is_empty());
        assert_eq!(names(&ben.drive), ["three"]);
    })
    .await;
}

/// As the server has it, for whoever asks with this session.
fn ask(server: &str, session: &AuthSessionInfo, folder: Option<(&str, i64)>, path: &str) -> serde_json::Value {
    let request = Client::new().get(format!("{server}/api/v1/{path}")).bearer_auth(&session.session_token);
    let request = request.header("x-opsdesk-older-keys", "1");
    let request = match folder {
        Some((id, key)) => request.header("x-opsdesk-folder", id).header("x-opsdesk-folder-key", key),
        None => request,
    };
    request.send().unwrap().error_for_status().unwrap().json().unwrap()
}

/// Which key the folder has now.
fn key_now(server: &str, person: &Person) -> i64 {
    ask(server, &person.session, None, "shared-folders")[0]["key"].as_i64().unwrap()
}

/// What the owner sees: the names, and a star for everybody with whom something is wrong.
fn people_in(owner: &Person, folder: &str) -> Vec<String> {
    let name = |member: drive_ffi::shared_folders::FolderMember| {
        member.name.unwrap_or_else(|| "?".into()) + if member.problem.is_some() { "*" } else { "" }
    };
    owner.drive.list_folder_members(folder.into()).unwrap().into_iter().map(name).collect()
}

/// The id of somebody in a folder, by the name that they have there.
fn id_of(owner: &Person, folder: &str, name: &str) -> String {
    let members = owner.drive.list_folder_members(folder.into()).unwrap();
    members.into_iter().find(|member| member.name.as_deref() == Some(name)).unwrap().member_id
}

/// The own master key of somebody, which opens what they share with the owners of folders.
fn own_key(server: &str, person: &Person) -> SecretKey {
    let kek = SecretKey::from_bytes(decode_b64(&person.session.kek_b64).unwrap().try_into().unwrap());
    unwrap(&ask(server, &person.session, None, "keystore/default"), &kek).unwrap()
}

fn unwrap(keystore: &serde_json::Value, with: &SecretKey) -> Option<SecretKey> {
    let bytes = |field: &str| decode_b64(keystore[field].as_str().unwrap()).unwrap();
    let wrapped = EncryptedMasterKey { salt: bytes("salt_b64").try_into().unwrap(), wrapped_key: bytes("wrapped_master_key_b64") };
    unwrap_master_key_with_kek(with, &wrapped).ok()
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn whoever_is_taken_out_has_no_key_for_what_comes_later(pool: PgPool) {
    with_whole_server(pool, |server, dir, starting_password| {
        let admin = join(server, "admin", starting_password);
        let [anna, ben, carl, dora] = ["anna", "ben", "carl", "dora"].map(|name| invited(server, &admin, name, None));
        let id = anna.drive.create_shared_folder("Family".into(), "Anna".into()).unwrap();
        let invite = |role| anna.drive.invite_to_folder(id.clone(), role).unwrap().link;
        ben.drive.accept_folder_invitation(invite(FolderRole::Editor), "Ben".into()).unwrap();
        carl.drive.accept_folder_invitation(invite(FolderRole::Editor), "Carl".into()).unwrap();
        let for_dora = invite(FolderRole::Viewer);
        let open = |person: &Person| person.drive.open_shared_folder(id.clone()).unwrap();
        let member = |name: &str| {
            let members = anna.drive.list_folder_members(id.clone()).unwrap();
            members.into_iter().find(|m| m.name.as_deref() == Some(name)).unwrap().member_id
        };

        let (of_anna, of_ben, of_carl) = (open(&anna), open(&ben), open(&carl));
        let plan = upload(dir, &of_anna, "plan.txt", b"first").unwrap();
        upload(dir, &of_carl, "plan.txt", b"second").unwrap();
        let deleted = upload(dir, &of_ben, "deleted.txt", b"deleted").unwrap();
        of_ben.delete_node(deleted.clone()).unwrap();
        let old = of_ben.create_folder("Old".into(), None).unwrap();
        for folder in [&of_anna, &of_ben, &of_carl] {
            assert_eq!(names(folder), ["Old", "plan.txt"]);
        }

        // Everything that Carl's app knows.
        let own = own_key(server, &carl);
        let folder_id: uuid::Uuid = id.parse().unwrap();
        let listed = ask(server, &carl.session, None, "shared-folders")[0].clone();
        let shared = open_folder_key(&own, "member-key", folder_id, listed["member_key_b64"].as_str().unwrap()).unwrap();
        let key = open_folder_key(&shared, "key", folder_id, listed["sealed_key_b64"].as_str().unwrap()).unwrap();
        let master = unwrap(&ask(server, &carl.session, Some((&id, 1)), "keystore/default"), &key).unwrap();
        let opens = |node: &str, version: i64, master: &SecretKey| {
            let node = ask(server, &anna.session, Some((&id, version)), &format!("nodes/{node}"));
            let binding = NodeBinding {
                node_id: node["id"].as_str().unwrap().parse().unwrap(),
                parent_id: node["parent_id"].as_str().map(|id| id.parse().unwrap()),
                version: node["version"].as_u64().unwrap(),
                kind: NodeKind::File,
            };
            verify_metadata(master, &binding, &decode_b64(node["encrypted_meta_b64"].as_str().unwrap()).unwrap()).is_ok()
        };
        assert!(opens(&plan, 1, &master));

        assert_eq!(key_now(server, &anna), 1);
        anna.drive.remove_folder_member(id.clone(), member("Carl"), false).unwrap();
        assert_eq!(key_now(server, &anna), 2);
        is_gone(of_carl.list_nodes());

        // The apps that had it open go on by themselves, with all that was there.
        upload(dir, &of_ben, "new.txt", b"new").unwrap();
        for folder in [&of_anna, &of_ben, &open(&anna), &open(&ben)] {
            assert_eq!(names(folder), ["Old", "new.txt", "plan.txt"]);
            assert_eq!(download(dir, folder, &plan).unwrap(), b"second");
        }
        let new = of_anna.list_nodes().unwrap().into_iter().find(|node| node.name == "new.txt").unwrap().node_id;
        // What came later does not open with what Carl has, and neither do the new keys.
        assert!(!opens(&new, 2, &master) && opens(&plan, 2, &master));
        assert!(unwrap(&ask(server, &anna.session, Some((&id, 2)), "keystore/default"), &key).is_none());
        for sealed in ask(server, &anna.session, None, &format!("shared-folders/{id}/members")).as_array().unwrap() {
            assert!(open_folder_name(&key, "member", folder_id, sealed["encrypted_name_b64"].as_str().unwrap()).is_none());
        }
        // A new version of something old is no exception.
        upload(dir, &of_ben, "plan.txt", b"third").unwrap();
        assert!(!opens(&plan, 2, &master));
        // Earlier versions, the trash and folders from before.
        assert_eq!(of_anna.list_versions(plan.clone()).unwrap().len(), 2);
        of_anna.restore_version(plan.clone(), 1).unwrap();
        assert_eq!(download(dir, &of_ben, &plan).unwrap(), b"first");
        of_ben.restore_from_trash(deleted.clone(), false).unwrap();
        of_ben.move_node(deleted.clone(), Some(old.clone())).unwrap();
        of_ben.rename_node(old, "Older".into(), None).unwrap();
        assert_eq!(download(dir, &of_anna, &deleted).unwrap(), b"deleted");

        // An app that still has the old key stores nothing with it.
        let stale = Client::new().post(format!("{server}/api/v1/nodes")).bearer_auth(&ben.session.session_token)
            .header("x-opsdesk-folder", &id).header("x-opsdesk-folder-key", "1").json(&serde_json::json!({})).send().unwrap();
        assert_eq!(stale.status(), 412);

        // The invitation from before still works, for what it was made for.
        assert_eq!(dora.drive.look_at_folder_invitation(for_dora.clone()).unwrap().name, "Family");
        dora.drive.accept_folder_invitation(for_dora, "Dora".into()).unwrap();
        let of_dora = open(&dora);
        assert_eq!(names(&of_dora), ["Older", "deleted.txt", "new.txt", "plan.txt"]);
        assert_eq!(download(dir, &of_dora, &plan).unwrap(), b"first");

        // Whoever leaves does so at once, and the owner's app replaces the key when it looks the next time.
        let of_ben = member("Ben");
        ben.drive.remove_folder_member(id.clone(), of_ben.clone(), false).unwrap();
        dora.drive.list_shared_folders().unwrap();
        assert_eq!(key_now(server, &dora), 2, "it is not hers to replace");
        assert_eq!(people_in(&anna, &id), ["Anna", "Dora", "Ben*"]);
        let listed = anna.drive.list_shared_folders().unwrap().remove(0);
        assert_eq!((listed.name.as_deref(), listed.problem), (Some("Family"), None));
        assert_eq!(key_now(server, &anna), 3);
        assert_eq!(people_in(&anna, &id), ["Anna", "Dora"]);
        // Another device of the owner may still show him. Taking him out then does no harm.
        anna.drive.remove_folder_member(id.clone(), of_ben, true).unwrap();
        assert_eq!(people_in(&anna, &id), ["Anna", "Dora"]);
        let anna_key = key_now(server, &anna);
        assert_eq!(anna_key, 4);
        upload(dir, &of_anna, "latest.txt", b"latest").unwrap();
        for folder in [&of_dora, &of_anna, &open(&dora)] {
            assert_eq!(names(folder), ["Older", "deleted.txt", "latest.txt", "new.txt", "plan.txt"]);
            assert_eq!(download(dir, folder, &new).unwrap(), b"new");
            assert_eq!(download(dir, folder, &deleted).unwrap(), b"deleted");
        }

        // So it is when somebody is removed from the server, and after the owner's own keys were replaced.
        let renewed = replace_vault_keys(
            server.into(), anna.session.session_token.clone(), "anna".into(), password("anna"), "another password".into(),
        ).unwrap();
        let anna = Person { name: "anna", drive: client(server, &renewed), session: renewed };
        let person = admin.drive.list_people().unwrap().into_iter().find(|p| p.name.as_deref() == Some("dora")).unwrap();
        remove_person(server.into(), admin.session.session_token.clone(), "admin".into(), password("admin"), person.person_id).unwrap();
        assert_eq!(key_now(server, &anna), 4);
        assert_eq!(anna.drive.list_shared_folders().unwrap()[0].members, 1);
        assert_eq!(key_now(server, &anna), 5);
        assert_eq!(names(&open(&anna)), ["Older", "deleted.txt", "latest.txt", "new.txt", "plan.txt"]);
        anna.drive.rename_shared_folder(id.clone(), "Mine".into()).unwrap();
        assert_eq!(anna.drive.list_shared_folders().unwrap()[0].name.as_deref(), Some("Mine"));
    })
    .await;
}

/// A folder of Anna's with Ben and Carl in it, of whom the server remembers everything. Carl has a second link too.
fn remembered(server: &str, dir: &Path, starting_password: &str, hostile: &Hostile) -> ([Person; 3], String) {
    let admin = join(server, "admin", starting_password);
    let people = ["anna", "ben", "carl"].map(|name| invited(server, &admin, name, None));
    let [anna, ben, carl] = &people;
    anna.drive.remember_history_in(dir.join("notes").to_string_lossy().into_owned()).unwrap();
    let id = anna.drive.create_shared_folder("Family".into(), "anna".into()).unwrap();
    for person in [ben, carl] {
        let link = anna.drive.invite_to_folder(id.clone(), FolderRole::Editor).unwrap().link;
        person.drive.accept_folder_invitation(link, person.name.into()).unwrap();
    }
    anna.drive.invite_to_folder(id.clone(), FolderRole::Editor).unwrap();
    upload(dir, &anna.drive.open_shared_folder(id.clone()).unwrap(), "plan.txt", b"plan").unwrap();
    hostile.sql(&keep(&id, ""));
    (people, id)
}

fn tables_of(id: &str) -> String {
    format!("person_{}", id.replace('-', ""))
}

/// Statements that keep what the server has about a shared folder under another name.
fn keep(id: &str, name: &str) -> String {
    let inside = tables_of(id);
    format!(
        "CREATE TABLE {name}members AS SELECT * FROM folder_members; CREATE TABLE {name}links AS SELECT * FROM folder_invites;
         CREATE TABLE {name}folders AS SELECT * FROM people WHERE owner IS NOT NULL;
         CREATE TABLE {name}keystores AS SELECT * FROM {inside}.key_store;"
    )
}

/// And those that bring it back.
fn bring_back(id: &str, name: &str) -> String {
    let inside = tables_of(id);
    format!(
        "DELETE FROM folder_members; INSERT INTO folder_members SELECT * FROM {name}members;
         DELETE FROM folder_invites; INSERT INTO folder_invites SELECT * FROM {name}links;
         UPDATE people SET (folder_key, folder_list, folder_guests, encrypted_label, folder_held_until) =
             (SELECT folder_key, folder_list, folder_guests, encrypted_label, NULL::TIMESTAMPTZ FROM {name}folders) WHERE owner IS NOT NULL;
         DELETE FROM {inside}.key_store; INSERT INTO {inside}.key_store SELECT * FROM {name}keystores;"
    )
}

/// And those that give it keys which somebody made who knows one of its keys, `with`, and these master keys.
fn make_up(id: &str, with: &SecretKey, older: &[&SecretKey]) -> String {
    let (master, pair) = (generate_key(), generate_pq_keypair());
    let wrapped = wrap_master_key_with_kek(with, generate_salt(), &master).unwrap();
    let older: Vec<OlderKeys> = older
        .iter()
        .map(|key| {
            let nothing = std::iter::empty::<(&NodeBinding, &[u8])>;
            OlderKeys::new(VaultKeys { master_key: (*key).clone(), pq_keypair: None }, nothing(), nothing())
        })
        .collect();
    let sealed = if older.is_empty() { Vec::new() } else { seal_older_keys(&master, &older).unwrap() };
    let bytes = |bytes: &[u8]| format!("NULLIF(decode('{}', 'base64'), '')", encode_b64(bytes));
    format!(
        "UPDATE {}.key_store SET (salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key, wrapped_older_keys) =
             ({}, {}, {}, {}, {});",
        tables_of(id),
        bytes(&wrapped.salt),
        bytes(&wrapped.wrapped_key),
        bytes(&pair.public.to_bytes()),
        bytes(&encrypt_pq_secret_key(&pair.secret, with).unwrap()),
        bytes(&sealed),
    )
}

/// The key of a folder that somebody has, and the master key that it opens.
fn keys_in(server: &str, person: &Person, id: &str) -> (SecretKey, SecretKey) {
    let (folder, listed) = (id.parse().unwrap(), ask(server, &person.session, None, "shared-folders")[0].clone());
    let sealed = |field: &str| listed[field].as_str().unwrap().to_string();
    let shared = open_folder_key(&own_key(server, person), "member-key", folder, &sealed("member_key_b64")).unwrap();
    let key = open_folder_key(&shared, "key", folder, &sealed("sealed_key_b64")).unwrap();
    let keystore = ask(server, &person.session, Some((id, listed["key"].as_i64().unwrap())), "keystore/default");
    let master = unwrap(&keystore, &key).unwrap();
    (key, master)
}

fn is_older<T: std::fmt::Debug>(result: Result<T, DriveError>) {
    assert!(matches!(result, Err(DriveError::OlderCopy)), "{result:?}");
}

/// Somebody who is taken out controls the server.
#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn whoever_is_taken_out_gets_no_new_key_whatever_the_server_says(pool: PgPool) {
    with_lying_server(pool, |server, dir, starting_password, hostile| {
        let ([anna, ben, carl], id) = remembered(server, dir, starting_password, hostile);
        let (of_ben, of_carl) = (id_of(&anna, &id, "ben"), id_of(&anna, &id, "carl"));
        let take_out = || anna.drive.remove_folder_member(id.clone(), of_carl.clone(), true);
        let list = || anna.drive.list_shared_folders().unwrap().remove(0);

        // It says yes and does nothing. Anna hears of that, and still sees Carl.
        hostile.only_says_yes(true);
        let said = take_out();
        assert!(matches!(said, Err(DriveError::Integrity { .. })), "{said:?}");
        assert_eq!((key_now(server, &anna), people_in(&anna, &id)), (1, ["anna", "ben", "carl"].map(String::from).to_vec()));
        hostile.only_says_yes(false);

        take_out().unwrap();
        assert_eq!((key_now(server, &anna), people_in(&anna, &id)), (2, ["anna", "ben"].map(String::from).to_vec()));
        // It puts him back, and his link.
        let back = "INSERT INTO folder_members SELECT * FROM members ON CONFLICT DO NOTHING; INSERT INTO folder_invites SELECT * FROM links";
        hostile.sql(back);
        assert_eq!(people_in(&anna, &id), ["anna", "ben", "?*", "?*"]);
        assert!(anna.drive.list_folder_invites(id.clone()).unwrap().is_empty());
        assert!(list().problem.unwrap().contains("did not invite"));
        assert_eq!(key_now(server, &anna), 2, "that alone is no reason for a new key");
        assert!(carl.drive.open_shared_folder(id.clone()).is_err() || carl.drive.open_shared_folder(id.clone()).unwrap().list_nodes().is_err());

        // Ben leaves. The next key is for nobody of them either, and an honest server throws them out with it.
        ben.drive.remove_folder_member(id.clone(), of_ben, false).unwrap();
        assert_eq!(list().problem, None);
        assert_eq!((key_now(server, &anna), people_in(&anna, &id)), (3, ["anna".to_string()].to_vec()));
        hostile.sql(back);
        let folder: uuid::Uuid = id.parse().unwrap();
        let listed = ask(server, &carl.session, None, "shared-folders")[0].clone();
        let shared = open_folder_key(&own_key(server, &carl), "member-key", folder, listed["member_key_b64"].as_str().unwrap()).unwrap();
        let old = open_folder_key(&shared, "key", folder, listed["sealed_key_b64"].as_str().unwrap()).unwrap();
        assert!(unwrap(&ask(server, &carl.session, Some((&id, 3)), "keystore/default"), &old).is_none());
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn the_owners_app_goes_by_its_own_list_and_never_by_an_older_one(pool: PgPool) {
    with_lying_server(pool, |server, dir, starting_password, hostile| {
        let ([anna, _, carl], id) = remembered(server, dir, starting_password, hostile);
        let (of_ben, of_carl) = (id_of(&anna, &id, "ben"), id_of(&anna, &id, "carl"));
        let admin_id = "00000000-0000-0000-0000-000000000000";
        anna.drive.remove_folder_member(id.clone(), of_carl.clone(), true).unwrap();
        let fails = || {
            let result = anna.drive.remove_folder_member(id.clone(), of_ben.clone(), false);
            assert!(result.is_err() && key_now(server, &anna) == 2, "{result:?}");
            result.unwrap_err()
        };

        // No list, something else instead of it, and the one that came with the key before.
        for list in ["NULL", "'\\x00'::BYTEA", "(SELECT folder_guests FROM folders)"] {
            hostile.sql("CREATE TABLE IF NOT EXISTS right_one AS SELECT folder_guests FROM people WHERE owner IS NOT NULL");
            hostile.sql(&format!("UPDATE people SET folder_guests = {list} WHERE owner IS NOT NULL"));
            fails();
            assert!(anna.drive.list_folder_members(id.clone()).is_err());
            assert!(anna.drive.invite_to_folder(id.clone(), FolderRole::Viewer).is_err());
            assert!(anna.drive.list_shared_folders().unwrap()[0].problem.is_some());
        }
        hostile.sql("UPDATE people SET folder_guests = (SELECT folder_guests FROM right_one) WHERE owner IS NOT NULL");

        // Somebody whom nobody invited, with something made up, and with what Ben shares with Anna.
        let stranger = |copy: &str| {
            hostile.sql(&format!(
                "INSERT INTO folder_members (folder, person, role, member_key, owners_copy, sealed_key, encrypted_name, owners_name)
                 SELECT folder, '{admin_id}', 'editor', member_key, {copy}, sealed_key, encrypted_name, owners_name
                 FROM folder_members WHERE person = '{of_ben}'"
            ));
        };
        for copy in ["'made up'", "owners_copy"] {
            stranger(copy);
            assert_eq!(people_in(&anna, &id), ["anna", "ben", "?*"]);
            assert!(anna.drive.list_shared_folders().unwrap()[0].problem.is_some());
            hostile.sql(&format!("DELETE FROM folder_members WHERE person = '{admin_id}'"));
        }
        // A name of somebody else beside Ben, so that Anna takes out the wrong one.
        hostile.sql(&format!("UPDATE folder_members SET owners_name = (SELECT owners_name FROM members WHERE person = '{of_carl}') WHERE person = '{of_ben}'"));
        assert_eq!(people_in(&anna, &id), ["anna", "?"]);
        hostile.sql(&format!("UPDATE folder_members SET owners_name = (SELECT owners_name FROM members WHERE person = '{of_ben}') WHERE person = '{of_ben}'"));

        // Everything as it was before Carl was taken out. Anna's device knows better.
        hostile.sql(&bring_back(&id, ""));
        is_older(anna.drive.list_folder_members(id.clone()));
        is_older(anna.drive.invite_to_folder(id.clone(), FolderRole::Viewer));
        is_older(anna.drive.remove_folder_member(id.clone(), of_ben, false));
        is_older(upload(dir, &anna.drive.open_shared_folder(id.clone()).unwrap(), "new.txt", b"new"));
        assert_eq!(key_now(server, &anna), 1);
        drop(carl);
    })
    .await;
}

/// Carl was taken out. He runs the server, and knows what he was given before.
#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn nobody_goes_on_with_keys_that_somebody_knows_who_was_taken_out(pool: PgPool) {
    with_lying_server(pool, |server, dir, starting_password, hostile| {
        let ([anna, ben, carl], id) = remembered(server, dir, starting_password, hostile);
        let of_ben = id_of(&anna, &id, "ben");
        let (first_key, first_master) = keys_in(server, &carl, &id);
        anna.drive.remove_folder_member(id.clone(), id_of(&anna, &id, "carl"), true).unwrap();
        hostile.sql(&keep(&id, "new_"));
        let (second_key, _) = keys_in(server, &ben, &id);
        let (before, after) = (bring_back(&id, ""), bring_back(&id, "new_"));

        // The list and its key are from before, and whoever looks whether the folder is new enough sees the new one.
        hostile.sql(&before);
        hostile.changes_between(vec![("/keys", after.clone()), ("/sync/changes", before.clone())]);
        let taken_out = anna.drive.remove_folder_member(id.clone(), of_ben.clone(), false);
        assert!(taken_out.is_err(), "{taken_out:?}");
        hostile.sql(&before);
        let invited = anna.drive.invite_to_folder(id.clone(), FolderRole::Viewer);
        assert!(invited.is_err(), "{invited:?}");
        hostile.changes_between(Vec::new());
        hostile.sql(&before);
        assert_eq!(key_now(server, &anna), 1);

        // Ben is still in it and helps: after the look, the keystore is one that he made.
        hostile.sql(&after);
        hostile.changes_between(vec![("/sync/changes", make_up(&id, &second_key, &[&first_master]))]);
        is_older(anna.drive.remove_folder_member(id.clone(), of_ben.clone(), false));
        hostile.changes_between(Vec::new());

        // Carl makes one for the key that he knows, which looks like the next one after his, or like a new folder.
        for older in [&[&first_master][..], &[]] {
            hostile.sql(&format!("{before} UPDATE people SET folder_key = 7 WHERE owner IS NOT NULL; {}", make_up(&id, &first_key, older)));
            let folder = anna.drive.open_shared_folder(id.clone()).unwrap();
            is_older(folder.list_nodes());
            is_older(upload(dir, &folder, "secret.txt", b"secret"));
            is_older(anna.drive.list_folder_members(id.clone()));
            is_older(anna.drive.invite_to_folder(id.clone(), FolderRole::Viewer));
            is_older(anna.drive.remove_folder_member(id.clone(), of_ben.clone(), true));
            assert_eq!(key_now(server, &anna), 7);
        }

        // The honest one is fine, and so is going back if Anna says so, also in a folder that was open all the time.
        hostile.sql(&after);
        let folder = anna.drive.open_shared_folder(id.clone()).unwrap();
        assert_eq!(names(&folder), ["plan.txt"]);
        hostile.sql(&before);
        is_older(folder.list_nodes());
        folder.accept_older_copy().unwrap();
        assert_eq!(names(&folder), ["plan.txt"]);
        assert_eq!(people_in(&anna, &id), ["anna", "ben", "carl"]);
        // From there on it gets another key, and the one that Anna gave up is not missed.
        anna.drive.remove_folder_member(id.clone(), id_of(&anna, &id, "carl"), true).unwrap();
        assert_eq!(names(&folder), ["plan.txt"]);
        is_older({
            hostile.sql(&after);
            anna.drive.open_shared_folder(id.clone()).unwrap().list_nodes()
        });
    })
    .await;
}

/// The server keeps the link with which Ben came in.
#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_link_that_was_used_is_not_shown_as_an_open_one(pool: PgPool) {
    with_lying_server(pool, |server, dir, starting_password, hostile| {
        let ([anna, ben, _], id) = remembered(server, dir, starting_password, hostile);
        assert_eq!(anna.drive.list_folder_invites(id.clone()).unwrap().len(), 1);
        hostile.sql(&format!(
            "INSERT INTO folder_invites (id, folder, role, proof, owners_copy, sealed_key, expires_at)
             SELECT gen_random_uuid(), folder, 'editor', 'x', owners_copy, sealed_key, NOW() + INTERVAL '1 day'
             FROM folder_members WHERE person = '{}'",
            id_of(&anna, &id, "ben"),
        ));
        assert_eq!(people_in(&anna, &id), ["anna", "ben", "carl", "?*"]);
        assert_eq!(anna.drive.list_folder_invites(id.clone()).unwrap().len(), 1);
        assert!(anna.drive.list_shared_folders().unwrap()[0].problem.is_some());
        assert_eq!(names(&ben.drive.open_shared_folder(id.clone()).unwrap()), ["plan.txt"]);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn links_end_with_a_new_key_and_a_name_stops_none(pool: PgPool) {
    with_lying_server(pool, |server, dir, starting_password, hostile| {
        let admin = join(server, "admin", starting_password);
        let [anna, ben] = ["anna", "ben"].map(|name| invited(server, &admin, name, None));
        let id = anna.drive.create_shared_folder("Family".into(), "anna".into()).unwrap();
        let invite = || anna.drive.invite_to_folder(id.clone(), FolderRole::Editor).unwrap();
        let folder = anna.drive.open_shared_folder(id.clone()).unwrap();
        upload(dir, &folder, "plan.txt", b"plan").unwrap();

        // Whoever looked at a link knows the key, so it is replaced when the link is taken back or runs out.
        let taken_back = invite();
        ben.drive.look_at_folder_invitation(taken_back.link.clone()).unwrap();
        anna.drive.take_back_folder_invite(id.clone(), taken_back.invite_id).unwrap();
        assert_eq!(key_now(server, &anna), 2);
        is_gone(ben.drive.look_at_folder_invitation(taken_back.link));
        invite();
        anna.drive.list_shared_folders().unwrap();
        assert_eq!(key_now(server, &anna), 2);
        hostile.sql("UPDATE folder_invites SET expires_at = NOW() - INTERVAL '1 minute'");
        assert_eq!(anna.drive.list_shared_folders().unwrap()[0].problem, None);
        assert_eq!((key_now(server, &anna), people_in(&anna, &id)), (3, ["anna".to_string()].to_vec()));

        // Somebody with an app of their own joins with a name that is none.
        let link = invite().link;
        let shared = FolderInvite::read(link.split('#').nth(1).unwrap()).unwrap().key();
        ben.drive.accept_folder_invitation(link, "ben".into()).unwrap();
        for name in ["", "  ", "\u{7}\u{8}"] {
            let sealed = seal_folder_name(&shared, "name for the owner", id.parse().unwrap(), name).unwrap();
            hostile.sql(&format!("UPDATE folder_members SET owners_name = decode('{sealed}', 'base64') WHERE role <> 'owner'"));
            assert_eq!(people_in(&anna, &id), ["anna", "?"]);
            let before = key_now(server, &anna);
            anna.drive.take_back_folder_invite(id.clone(), invite().invite_id).unwrap();
            assert_eq!(key_now(server, &anna), before + 1);
        }
        assert_eq!(names(&ben.drive.open_shared_folder(id.clone()).unwrap()), ["plan.txt"]);

        // Two devices of the owner at once. Each link counts, and so does each of them with the next key.
        let other = client(server, &anna.session);
        let links = std::thread::scope(|scope| {
            let links = [&anna.drive, &other].map(|drive| {
                let id = id.clone();
                scope.spawn(move || [(); 3].map(|()| drive.invite_to_folder(id.clone(), FolderRole::Viewer).unwrap().link))
            });
            links.map(|links| links.join().unwrap()).concat()
        });
        assert_eq!(other.list_folder_invites(id.clone()).unwrap().len(), 6);
        let of_ben = other.list_folder_members(id.clone()).unwrap().into_iter().find(|member| !member.is_me).unwrap().member_id;
        other.remove_folder_member(id.clone(), of_ben, false).unwrap();
        assert_eq!(anna.drive.list_folder_invites(id.clone()).unwrap().len(), 6);
        for link in links {
            assert_eq!(ben.drive.look_at_folder_invitation(link).unwrap().name, "Family");
        }
    })
    .await;
}

/// Somebody has a lost device of Anna's and controls the server.
#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn keys_from_before_a_lost_device_open_no_folder_from_later(pool: PgPool) {
    with_lying_server(pool, |server, dir, starting_password, hostile| {
        let anna = join(server, "anna", starting_password);
        let before = anna.drive.create_shared_folder("Before".into(), "anna".into()).unwrap();
        upload(dir, &anna.drive.open_shared_folder(before.clone()).unwrap(), "old.txt", b"old").unwrap();
        let lost = own_key(server, &anna);
        // Of one of them, only the copy that Anna keeps as the owner opens, as it can be after a restore. Another one
        // comes from a folder in her drive at just this moment, by another device.
        hostile.sql(&format!("UPDATE folder_members SET member_key = 'of later' WHERE folder = '{before}'"));
        let at_once = anna.drive.create_shared_folder("At once".into(), "anna".into()).unwrap();
        let hidden = format!("FROM people WHERE id = '{at_once}' AND joined_at IS NULL");
        hostile.sql(&format!("UPDATE people SET joined_at = NULL WHERE id = '{at_once}'"));
        hostile.changes_between(vec![("/api/v1/nodes", format!(
            "INSERT INTO sync_events (node_id, action) SELECT gen_random_uuid(), 'DELETE' {hidden};
             UPDATE people SET joined_at = NOW() WHERE id = '{at_once}' AND joined_at IS NULL"
        ))]);
        let renewed = replace_vault_keys(
            server.into(), anna.session.session_token.clone(), "anna".into(), password("anna"), "another password".into(),
        ).unwrap();
        let anna = Person { name: "anna", drive: client(server, &renewed), session: renewed };
        let later = anna.drive.create_shared_folder("Later".into(), "anna".into()).unwrap();
        let named = |id: &str| {
            let folders = anna.drive.list_shared_folders().unwrap();
            folders.into_iter().find(|folder| folder.folder_id == id).unwrap().name
        };
        hostile.changes_between(Vec::new());
        assert_eq!(named(&at_once).as_deref(), Some("At once"));
        assert!(anna.drive.open_shared_folder(at_once).is_ok());
        assert_eq!((named(&before).as_deref(), named(&later).as_deref()), (Some("Before"), Some("Later")));

        // After a restore, what Anna has of the folder can be sealed with keys from after her own backup. The other
        // copy that she keeps as its owner still opens, and the first one is right again after that.
        let sealed = |id: &str| ask(server, &anna.session, None, "shared-folders").as_array().unwrap().iter()
            .find(|folder| folder["id"] == id).unwrap()["member_key_b64"].as_str().unwrap().to_string();
        hostile.sql(&format!("UPDATE folder_members SET member_key = 'of later' WHERE folder = '{before}'"));
        assert_eq!(names(&anna.drive.open_shared_folder(before.clone()).unwrap()), ["old.txt"]);
        assert!(open_folder_key(&own_key(server, &anna), "member-key", before.parse().unwrap(), &sealed(&before)).is_some());

        // The same folder with keys that the thief made.
        let (id, mine, key) = (later.parse().unwrap(), generate_key(), generate_key());
        hostile.sql(&format!(
            "UPDATE folder_members SET member_key = decode('{}', 'base64'), sealed_key = decode('{}', 'base64') WHERE folder = '{later}';
             UPDATE people SET encrypted_label = decode('{}', 'base64') WHERE id = '{later}'",
            seal_folder_key(&lost, "member-key", id, &mine).unwrap(),
            seal_folder_key(&mine, "key", id, &key).unwrap(),
            seal_folder_name(&key, "name", id, "Later").unwrap(),
        ));
        assert_eq!((named(&before).as_deref(), named(&later)), (Some("Before"), None));
        assert!(anna.drive.open_shared_folder(later).is_err());
        assert_eq!(names(&anna.drive.open_shared_folder(before).unwrap()), ["old.txt"]);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn nothing_is_lost_that_is_stored_while_the_key_is_replaced(pool: PgPool) {
    with_whole_server(pool, |server, dir, starting_password| {
        let admin = join(server, "admin", starting_password);
        let ben = invited(server, &admin, "ben", None);
        let id = admin.drive.create_shared_folder("Busy".into(), "Admin".into()).unwrap();
        let invite = |person: &Person| {
            let link = admin.drive.invite_to_folder(id.clone(), FolderRole::Editor).unwrap().link;
            person.drive.accept_folder_invitation(link, person.name.into()).unwrap();
        };
        invite(&ben);
        let others = ["one", "two", "three"].map(|name| invited(server, &admin, name, None));
        others.iter().for_each(invite);
        let of_ben = ben.drive.open_shared_folder(id.clone()).unwrap();
        let stored = std::thread::scope(|scope| {
            let (ben_dir, is_over) = (dir.join("ben"), std::sync::atomic::AtomicBool::new(false));
            std::fs::create_dir_all(&ben_dir).unwrap();
            let is_over = Arc::new(is_over);
            let over = is_over.clone();
            let of_ben = &of_ben;
            let busy = scope.spawn(move || {
                let mut stored = Vec::new();
                while !over.load(std::sync::atomic::Ordering::Relaxed) {
                    let name = format!("{:04}.txt", stored.len());
                    // The key can be replaced twice during one, which then says so and is tried again.
                    match upload(&ben_dir, of_ben, &name, name.as_bytes()) {
                        Ok(_) => stored.push(name),
                        Err(DriveError::Server { status: 412, .. }) => {}
                        Err(err) => panic!("{err:?}"),
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                stored
            });
            for other in &others {
                let members = admin.drive.list_folder_members(id.clone()).unwrap();
                let member = members.into_iter().find(|m| m.name.as_deref() == Some(other.name)).unwrap().member_id;
                admin.drive.remove_folder_member(id.clone(), member, false).unwrap();
            }
            is_over.store(true, std::sync::atomic::Ordering::Relaxed);
            busy.join().unwrap()
        });
        admin.drive.list_shared_folders().unwrap();
        // Each of them was taken out with a new key, although files came in all the time.
        assert_eq!(key_now(server, &admin), 4);
        assert!(!stored.is_empty());
        for folder in [&of_ben, &admin.drive.open_shared_folder(id.clone()).unwrap()] {
            let nodes = folder.list_nodes().unwrap();
            assert_eq!(names(folder), stored);
            for node in nodes {
                assert_eq!(download(dir, folder, &node.node_id).unwrap(), node.name.as_bytes());
            }
        }
    })
    .await;
}

struct Watch(Box<dyn Fn(u64, u64) -> bool + Send + Sync>);

impl TransferProgress for Watch {
    fn on_progress(&self, done: u64, total: u64) -> bool {
        assert!(done <= total);
        (self.0)(done, total)
    }
}

fn put(dir: &Path, drive: &DriveClient, name: &str, into: &str, contents: &[u8]) -> String {
    let path = dir.join("source");
    std::fs::write(&path, contents).unwrap();
    drive.upload_file(path.to_string_lossy().into_owned(), name.into(), "text/plain".into(), Some(into.into()), true).unwrap().node_id
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_that_is_there_already_is_shared_with_everything_in_it(pool: PgPool) {
    with_whole_server(pool, |server, dir, starting_password| {
        // The admin's drive has its tables elsewhere than that of everybody else.
        let admin = join(server, "admin", starting_password);
        let anna = invited(server, &admin, "anna", None);
        let ben = invited(server, &admin, "ben", None);
        for person in [&admin, &anna] {
            let drive = &person.drive;
            let trip = drive.create_folder("Trip".into(), None).unwrap();
            let days = drive.create_folder("Days".into(), Some(trip.clone())).unwrap();
            let empty = drive.create_folder("Empty".into(), Some(days.clone())).unwrap();
            let big: Vec<u8> = (0..3_500_000u32).map(|n| (n % 251) as u8).collect();
            let plan = put(dir, drive, "plan.txt", &trip, b"first");
            put(dir, drive, "plan.txt", &trip, b"second");
            let video = put(dir, drive, "video.mp4", &days, &big);
            let nothing = put(dir, drive, "nothing.txt", &days, b"");
            // A name says nothing about the contents, but raises the version.
            drive.rename_node(video.clone(), "film.mp4".into(), Some(days.clone())).unwrap();
            drive.set_starred(plan.clone(), true).unwrap();
            drive.change_albums(video.clone(), vec!["Not for others".into()], vec![]).unwrap();
            let deleted = put(dir, drive, "deleted.txt", &trip, b"deleted");
            drive.delete_node(deleted.clone()).unwrap();
            let alone = put(dir, drive, "alone.txt", &trip, b"alone");
            drive.move_node(alone.clone(), None).unwrap();
            let before = drive.list_nodes().unwrap();
            let link = drive.share_file(plan.clone(), None).unwrap();

            // Stopped, at the start and in the middle: nothing happened.
            for at in [0, 1] {
                let stop = Watch(Box::new(move |done, _| done < at));
                let stopped = drive.share_existing_folder(trip.clone(), "Me".into(), Some(Arc::new(stop)));
                assert!(matches!(stopped, Err(DriveError::Cancelled)), "{stopped:?}");
                assert!(drive.list_shared_folders().unwrap().is_empty());
                assert_eq!(drive.list_nodes().unwrap(), before);
            }

            // Another device adds, changes and deletes something meanwhile.
            let other = client(server, &person.session);
            let (at, into, gone, path) = (std::sync::Once::new(), days.clone(), nothing.clone(), dir.to_path_buf());
            let meanwhile = Watch(Box::new(move |done, total| {
                if done == total {
                    at.call_once(|| {
                        put(&path, &other, "late.txt", &into, b"late");
                        put(&path, &other, "film.mp4", &into, b"another film");
                        other.delete_node(gone.clone()).unwrap();
                    });
                }
                true
            }));
            let id = drive.share_existing_folder(trip.clone(), "Me".into(), Some(Arc::new(meanwhile))).unwrap();
            let folders = drive.list_shared_folders().unwrap();
            assert_eq!((folders.len(), folders[0].name.as_deref(), folders[0].role), (1, Some("Trip"), FolderRole::Owner));
            assert_eq!(names(drive), ["alone.txt"]);

            ben.drive.accept_folder_invitation(drive.invite_to_folder(id.clone(), FolderRole::Editor).unwrap().link, "Ben".into()).unwrap();
            let of_ben = ben.drive.open_shared_folder(id.clone()).unwrap();
            assert_eq!(names(&of_ben), ["Days", "Empty", "film.mp4", "late.txt", "plan.txt"]);
            let nodes = of_ben.list_nodes().unwrap();
            for (item, parent) in [(&days, None), (&plan, None), (&empty, Some(&days)), (&video, Some(&days))] {
                let node = nodes.iter().find(|node| node.node_id == *item).unwrap();
                assert_eq!(node.parent_id.as_ref(), parent, "{}", node.name);
                assert!(!node.starred && node.albums.is_empty(), "{}", node.name);
            }
            assert_eq!(download(dir, &of_ben, &plan).unwrap(), b"second");
            assert_eq!(download(dir, &of_ben, &video).unwrap(), b"another film");
            // It goes on from there like in any other folder.
            put(dir, &of_ben, "film.mp4", &days, b"from ben");
            of_ben.rename_node(plan.clone(), "new plan.txt".into(), None).unwrap();
            let shared = drive.open_shared_folder(id.clone()).unwrap();
            assert_eq!(download(dir, &shared, &video).unwrap(), b"from ben");
            assert!(shared.share_existing_folder(days.clone(), "Me".into(), None).is_err());
            // The earlier versions stay with their owner.
            assert!(of_ben.list_versions(plan.clone()).unwrap().iter().all(|version| version.version >= 2));

            // The old one can be brought back, as it was, beside the shared one.
            assert_eq!(drive.list_trash().unwrap().len(), 7 + 1);
            drive.restore_from_trash(trip.clone(), true).unwrap();
            assert_eq!(download(dir, drive, &video).unwrap(), b"another film");
            assert!(drive.list_versions(plan.clone()).unwrap().len() >= 2);
            assert_eq!(download(dir, &shared, &video).unwrap(), b"from ben");
            // Neither needs the other one's pieces.
            drive.trash_with_contents(trip.clone()).unwrap();
            drive.empty_trash().unwrap();
            assert_eq!(download(dir, &shared, &plan).unwrap(), b"second");
            drop(link);
            // One that is not there any more.
            is_gone(drive.share_existing_folder(trip, "Me".into(), None));
            drive.delete_shared_folder(id).unwrap();
        }
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_that_does_not_fit_twice_stays_where_it_is(pool: PgPool) {
    with_whole_server(pool, |server, dir, starting_password| {
        let admin = join(server, "admin", starting_password);
        let anna = invited(server, &admin, "anna", Some(1_000_000));
        let trip = anna.drive.create_folder("Trip".into(), None).unwrap();
        for n in 0..3u8 {
            put(dir, &anna.drive, &format!("{n}"), &trip, &[n; 200_000]);
        }
        let full = anna.drive.share_existing_folder(trip.clone(), "Anna".into(), None);
        assert!(matches!(&full, Err(DriveError::Server { status: 507, message }) if message.contains("twice")), "{full:?}");
        assert_eq!(names(&anna.drive), ["0", "1", "2", "Trip"]);
        assert!(anna.drive.list_shared_folders().unwrap().is_empty());
        // Nothing of the try counts any more.
        put(dir, &anna.drive, "3", &trip, &[3; 300_000]);
    })
    .await;
}
