//! Several copies of the server on one database and one folder: they must act as one. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test copies -- --ignored`

use std::{collections::HashSet, time::Duration};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use drive_server::BlobStore;
use futures_util::future::join_all;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::sync::watch;
use tower::ServiceExt;
use uuid::Uuid;

mod common;
use common::{account, account_id, auth_key, login, new_server, open_copies, open_copy, Server};

const SOON: Duration = Duration::from_secs(5);
const HEALTH: &str = "/api/v1/server/health";

async fn three(pool: &PgPool) -> Server {
    open_copies(pool, std::env::temp_dir().join(format!("opsdesk-copies-{}", Uuid::new_v4())), 3).await
}

fn change(limit: Option<u64>, paused: bool) -> Vec<u8> {
    json!({ "encrypted_label_b64": "bmFtZQ==", "limit_bytes": limit, "paused": paused }).to_string().into()
}

async fn count(pool: &PgPool, question: &'static str) -> i64 {
    sqlx::query_scalar(question).fetch_one(pool).await.unwrap()
}

/// All of them start at once on an empty database, as in a new cluster.
#[sqlx::test(migrations = false)]
#[ignore = "needs PostgreSQL"]
async fn copies_that_start_together_agree(pool: PgPool) {
    let migrated = join_all((0..3).map(|_| drive_server::run_migrations(&pool))).await;
    assert!(migrated.iter().all(Result::is_ok), "{migrated:?}");
    let server = three(&pool).await;
    let blobs = BlobStore::new(&server.dir, 1024);
    join_all((0..3).map(|_| drive_server::settle_data_folder(&pool, &blobs))).await;
    let admin = server.admin().await;
    for copy in 0..3 {
        assert_eq!(server.ask(copy, Method::GET, "/api/v1/nodes", &admin, vec![]).await.0, StatusCode::OK);
        assert_eq!(server.ask(copy, Method::GET, "/healthz", "", vec![]).await.0, StatusCode::OK);
    }
    let note = std::fs::read_to_string(server.dir.join("database.txt")).unwrap();
    assert!(Uuid::parse_str(note.trim()).is_ok(), "{note}");
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn what_one_copy_is_told_holds_for_all(pool: PgPool) {
    let server = three(&pool).await;
    let admin = server.admin().await;
    // Everything of this goes to the first copy, and the others have never heard of her.
    let (id, code) = server.invite(&admin, Some(1000)).await;
    let joining = account("anna", Some(&code)).to_string().into_bytes();
    let (status, made) = server.ask(0, Method::POST, "/api/v1/auth/register", "", joining).await;
    assert_eq!(status, StatusCode::CREATED);
    let made: Value = serde_json::from_slice(&made).unwrap();
    let anna = made["session_token"].as_str().unwrap().to_string();

    let nodes = async |copy, expected| {
        let (status, _) = server.ask(copy, Method::GET, "/api/v1/nodes", &anna, vec![]).await;
        assert_eq!(status, expected, "copy {copy}");
    };
    for copy in 0..3 {
        nodes(copy, StatusCode::OK).await;
        let sign_in = login("anna").to_string().into_bytes();
        assert_eq!(server.ask(copy, Method::POST, "/api/v1/auth/login", "", sign_in).await.0, StatusCode::OK);
    }

    let person = format!("/api/v1/people/{id}");
    for (paused, expected) in [(true, StatusCode::FORBIDDEN), (false, StatusCode::OK)] {
        let answer = server.ask(0, Method::PUT, &person, &admin, change(Some(1000), paused)).await;
        assert_eq!(answer.0, StatusCode::NO_CONTENT);
        for copy in [1, 2, 0] {
            nodes(copy, expected).await;
        }
    }

    // A new limit, too.
    let piece = |size: usize| (format!("/api/v1/blobs/{}", Uuid::new_v4()), vec![1u8; size]);
    let put = async |copy, size| {
        let (path, bytes) = piece(size);
        server.ask(copy, Method::PUT, &path, &anna, bytes).await.0
    };
    assert_eq!(put(1, 1001).await, StatusCode::INSUFFICIENT_STORAGE);
    server.ask(0, Method::PUT, &person, &admin, change(Some(2000), false)).await;
    assert_eq!(put(1, 1001).await, StatusCode::CREATED);
    server.ask(2, Method::PUT, &person, &admin, change(Some(1100), false)).await;
    assert_eq!(put(0, 100).await, StatusCode::INSUFFICIENT_STORAGE);

    // Gone everywhere at once, and nobody has a drive of hers open for long.
    let leave = json!({ "auth_key_b64": auth_key("admin") }).to_string().into_bytes();
    let removed = server.ask(0, Method::POST, &format!("{person}/remove"), &admin, leave).await;
    assert_eq!(removed.0, StatusCode::NO_CONTENT);
    for copy in 0..3 {
        nodes(copy, StatusCode::UNAUTHORIZED).await;
        assert_eq!(server.ask(copy, Method::GET, "/api/v1/people", &admin, vec![]).await.1, b"[]");
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn copies_share_the_limit_of_somebody(pool: PgPool) {
    let server = three(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", Some(1000)).await;
    let uploads = join_all((0..45).map(|_| server.upload(&anna, &[7; 100]))).await;
    let stored = uploads.iter().filter(|(status, _)| status.is_success()).count();
    let refused = uploads.iter().filter(|(status, _)| *status == StatusCode::INSUFFICIENT_STORAGE).count();
    assert_eq!((stored, refused), (10, 35));

    // The same piece again takes no more room, whichever copy gets it.
    let (_, piece) = uploads.iter().find(|(status, _)| status.is_success()).unwrap();
    let path = format!("/api/v1/blobs/{piece}");
    sqlx::query("UPDATE people SET limit_bytes = 1100").execute(&pool).await.unwrap();
    for _ in 0..6 {
        assert_eq!(server.raw(Method::PUT, &path, &anna, vec![7; 100]).await.0, StatusCode::OK);
    }
    assert_eq!(count(&pool, "SELECT SUM(used_bytes)::BIGINT FROM drive_sizes").await, 1000);
    assert_eq!(server.upload(&anna, &[7; 100]).await.0, StatusCode::CREATED);
    assert_eq!(server.upload(&anna, &[7; 1]).await.0, StatusCode::INSUFFICIENT_STORAGE);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn asking_another_copy_does_not_help_a_guesser(pool: PgPool) {
    let server = new_server(&pool).await;
    server.admin().await;
    let behind_proxy = join_all((0..3).map(|_| open_copy(&pool, &server.dir, 1))).await;
    let sign_in = async |copy: usize, from: &str, name: &str| {
        let body = json!({ "account_id": account_id("admin"), "auth_key_b64": auth_key(name) });
        let request = Request::post("/api/v1/auth/login")
            .header("content-type", "application/json")
            .header("x-forwarded-for", from)
            .body(Body::from(body.to_string()))
            .unwrap();
        behind_proxy[copy % 3].0.clone().oneshot(request).await.unwrap().status()
    };
    for guess in 0..10 {
        assert_eq!(sign_in(guess, "203.0.113.9", "eve").await, StatusCode::UNAUTHORIZED, "{guess}");
    }
    for copy in 0..3 {
        // Even with the right password, so that a guess that is right is not told apart.
        assert_eq!(sign_in(copy, "203.0.113.9", "admin").await, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(sign_in(copy, "203.0.113.10", "admin").await, StatusCode::OK);
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn an_invitation_works_once_whoever_gets_it_first(pool: PgPool) {
    let server = three(&pool).await;
    let admin = server.admin().await;
    let join = async |copy: usize, name: &str, code: &str| {
        let body = account(name, Some(code)).to_string().into_bytes();
        server.ask(copy, Method::POST, "/api/v1/auth/register", "", body).await.0
    };
    let (_, code) = server.invite(&admin, None).await;
    let names = ["a", "b", "c"];
    let mut all = join_all((0..3).map(|copy| join(copy, names[copy], &code))).await;
    all.sort();
    assert_eq!(all, [StatusCode::CREATED, StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED]);

    // And nobody gets a name that somebody else takes at the same moment.
    let codes = join_all((0..3).map(|_| server.invite(&admin, None))).await;
    let mut all = join_all((0..3).map(|copy| join(copy, "same", &codes[copy].1))).await;
    all.sort();
    assert_eq!(all, [StatusCode::CREATED, StatusCode::CONFLICT, StatusCode::CONFLICT]);
    assert_eq!(count(&pool, "SELECT COUNT(*) FROM pg_namespace WHERE nspname LIKE 'person_%'").await, 2);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn devices_hear_of_changes_through_any_copy(pool: PgPool) {
    let server = three(&pool).await;
    let admin = server.admin().await;
    let mut tokens = vec![admin.clone()];
    for name in ["anna", "ben", "carl"] {
        tokens.push(server.join(&admin, name, None).await.1);
    }
    // Everybody waits at every copy.
    let wait = |app: Router, token: String, since: i64| async move {
        let request = Request::get(format!("/api/v1/sync/wait?since={since}"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let answer = app.oneshot(request).await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        let body = answer.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<Value>(&body).unwrap()["latest_seq"].as_i64().unwrap()
    };
    let mut waiting = Vec::new();
    for (whose, token) in tokens.iter().enumerate() {
        for (app, _) in &server.copies {
            waiting.push((whose, tokio::spawn(wait(app.clone(), token.clone(), 0))));
        }
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(waiting.iter().all(|(_, task)| !task.is_finished()));
    // One connection of each copy hears of all drives.
    let listening = "SELECT COUNT(*) FROM pg_stat_activity
                     WHERE datname = current_database() AND query LIKE 'LISTEN%'";
    assert_eq!(count(&pool, listening).await, 3);

    // Only those whose drive it is are woken, at all copies.
    server.folder(&tokens[1]).await;
    let (hers, others): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|(whose, _)| *whose == 1);
    for (_, task) in hers {
        assert_eq!(tokio::time::timeout(SOON, task).await.expect("not woken").unwrap(), 1);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(others.iter().all(|(_, task)| !task.is_finished()));
    server.folder(&tokens[0]).await;
    for (whose, task) in others {
        if whose == 0 {
            assert_eq!(tokio::time::timeout(SOON, task).await.expect("not woken").unwrap(), 1);
        } else {
            task.abort();
        }
    }

    // The connection breaks, and changes that nobody could hear of meanwhile are found all the same.
    let app = &server.copies[2].0;
    let deaf = tokio::spawn(wait(app.clone(), tokens[2].clone(), 0));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let broken = "SELECT COUNT(pg_terminate_backend(pid)) FROM pg_stat_activity
                  WHERE datname = current_database() AND query LIKE 'LISTEN%'";
    assert!(count(&pool, broken).await > 0);
    server.folder(&tokens[2]).await;
    assert_eq!(tokio::time::timeout(SOON, deaf).await.expect("not woken").unwrap(), 1);
}

/// Somebody is removed while another copy still takes a file of theirs.
#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn nothing_comes_back_of_somebody_who_was_removed(pool: PgPool) {
    let server = three(&pool).await;
    let admin = server.admin().await;
    let (id, anna) = server.join(&admin, "anna", None).await;
    server.file(&anna, &[1; 50]).await;
    let folder = server.dir.join("people").join(id.simple().to_string());

    let (first, rest) = (vec![1u8; 10], vec![2u8; 10]);
    let (go_on, may_go_on) = tokio::sync::oneshot::channel::<()>();
    let body = Body::from_stream(futures_util::stream::unfold(
        (Some(first), Some(rest), Some(may_go_on)),
        |(first, rest, may_go_on)| async move {
            if let Some(first) = first {
                return Some((Ok::<_, std::io::Error>(first), (None, rest, may_go_on)));
            }
            may_go_on?.await.ok();
            Some((Ok(rest?), (None, None, None)))
        },
    ));
    let request = Request::put(format!("/api/v1/blobs/{}", Uuid::new_v4()))
        .header("authorization", format!("Bearer {anna}"))
        .body(body)
        .unwrap();
    let slow = tokio::spawn(server.copies[1].0.clone().oneshot(request));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!slow.is_finished());

    let leave = json!({ "auth_key_b64": auth_key("admin") }).to_string().into_bytes();
    let path = format!("/api/v1/people/{id}/remove");
    assert_eq!(server.ask(0, Method::POST, &path, &admin, leave).await.0, StatusCode::NO_CONTENT);
    let schemas = "SELECT COUNT(*) FROM pg_namespace WHERE nspname LIKE 'person_%'";
    assert_eq!(count(&pool, schemas).await, 0);
    go_on.send(()).unwrap();
    let late = tokio::time::timeout(SOON, slow).await.expect("an answer").unwrap().unwrap();
    assert!(!late.status().is_success(), "{}", late.status());

    // Whatever it left behind goes when the row does, a while later.
    std::fs::create_dir_all(folder.join("blobs/tmp")).unwrap();
    sqlx::query("UPDATE people SET removed_at = NOW() - INTERVAL '4 minutes'").execute(&pool).await.unwrap();
    let _ = open_copy(&pool, &server.dir, 0).await;
    assert_eq!((folder.exists(), count(&pool, "SELECT COUNT(*) FROM people").await), (false, 1));
    sqlx::query("UPDATE people SET removed_at = NOW() - INTERVAL '6 minutes'").execute(&pool).await.unwrap();
    let _ = open_copy(&pool, &server.dir, 0).await;
    assert_eq!(count(&pool, "SELECT COUNT(*) FROM people").await, 0);
    assert_eq!(count(&pool, "SELECT COUNT(*) FROM drive_sizes").await, 0);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn the_admin_sees_how_all_copies_are_doing(pool: PgPool) {
    let server = three(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", Some(1000)).await;
    server.file(&anna, &[1; 50]).await;
    let quick = Duration::from_millis(100);
    let mut running: Vec<_> = server
        .copies
        .iter()
        .map(|(_, people)| {
            let (stop, stopped) = watch::channel(false);
            let (duty, seeking) = people.seek_duty(quick, stopped.clone());
            (stop, people.spawn_workers(3600, 604_800, 48, duty, stopped), seeking)
        })
        .collect();

    let health = async |copy: usize| {
        let (status, body) = server.ask(copy, Method::GET, HEALTH, &admin, vec![]).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        serde_json::from_slice::<Value>(&body).unwrap()
    };
    let settled = async |how_many: usize| {
        let settled = async {
            loop {
                let seen = health(0).await;
                let copies = seen["copies"].as_array().unwrap();
                let on_duty = copies.iter().filter(|copy| copy["on_duty"] == json!(true)).count();
                if copies.len() == how_many && on_duty == 1 {
                    return seen;
                }
                tokio::time::sleep(quick).await;
            }
        };
        tokio::time::timeout(SOON * 4, settled).await.expect("all copies, and one on duty")
    };
    settled(3).await;
    // Each writes down its start right after it says that it is there.
    let started = async {
        while count(&pool, "SELECT COUNT(*) FROM server_events WHERE kind = 'started'").await < 3 {
            tokio::time::sleep(quick).await;
        }
    };
    tokio::time::timeout(SOON * 4, started).await.expect("three starts");
    let seen = settled(3).await;
    let copies = seen["copies"].as_array().unwrap();
    assert_eq!(copies.iter().filter(|copy| copy["answered_this"] == json!(true)).count(), 1);
    let ids: HashSet<&str> = copies.iter().map(|copy| copy["id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), 3);
    for (what, kinds) in [("checks", 8), ("events", 3)] {
        assert_eq!(seen[what].as_array().unwrap().len(), kinds, "{}", seen[what]);
    }
    let check = |seen: &Value, id: &str| {
        let all = seen["checks"].as_array().unwrap().clone();
        all.into_iter().find(|check| check["id"] == json!(id)).unwrap()
    };
    assert_eq!(check(&seen, "copies")["detail"], json!("All 3 copies are running."));
    // No backups are set up here, and somebody should know.
    assert_eq!((&check(&seen, "backup")["state"], &seen["state"]), (&json!("off"), &json!("attention")));
    assert_eq!(check(&seen, "requests")["state"], json!("good"));
    assert!(seen["database"]["answer_ms"].as_f64().unwrap() > 0.0);
    assert!(seen["database"]["tables"].as_array().unwrap().len() == 8, "{}", seen["database"]);
    assert_eq!(seen["database"]["standbys"], json!([]));
    assert_eq!((&seen["storage"]["kind"], &seen["storage"]["used_bytes"]), (&json!("folder"), &json!(50)));
    assert_eq!(seen["sign_ins"]["devices"], json!(2));
    let points = seen["traffic"]["points"].as_array().unwrap();
    assert!(points.iter().map(|point| point["requests"].as_i64().unwrap()).sum::<i64>() > 0);

    // It is nobody else's business.
    for copy in 0..3 {
        assert_eq!(server.ask(copy, Method::GET, HEALTH, &anna, vec![]).await.0, StatusCode::FORBIDDEN);
        assert_eq!(server.ask(copy, Method::GET, HEALTH, "", vec![]).await.0, StatusCode::UNAUTHORIZED);
    }

    // One stops as it should, and is not missed. The duty goes on.
    let (stop, working, seeking) = running.pop().unwrap();
    stop.send_replace(true);
    working.await.unwrap();
    seeking.await.unwrap();
    let seen = settled(2).await;
    assert_eq!(check(&seen, "copies")["state"], json!("good"));

    // One is gone without a word.
    let (_stop, working, seeking) = running.pop().unwrap();
    working.abort();
    seeking.abort();
    let answered = settled(2).await["copies"].as_array().unwrap().clone();
    let other = answered.iter().find(|copy| copy["answered_this"] == json!(false)).unwrap()["id"].clone();
    sqlx::query("UPDATE server_copies SET seen_at = NOW() - INTERVAL '2 minutes' WHERE id = $1::UUID")
        .bind(other.as_str().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let seen = health(0).await;
    assert_eq!((&check(&seen, "copies")["state"], &seen["state"]), (&json!("trouble"), &json!("trouble")));
    let (stop, working, _) = running.pop().unwrap();
    stop.send_replace(true);
    working.await.unwrap();
}

/// A copy that cannot reach the database is alive, but of no use.
#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn a_copy_without_its_database_is_alive_but_not_ready(pool: PgPool) {
    let server = new_server(&pool).await;
    let ask = async |path| server.ask(0, Method::GET, path, "", vec![]).await.0;
    assert_eq!((ask("/livez").await, ask("/healthz").await), (StatusCode::OK, StatusCode::OK));
    pool.close().await;
    assert_eq!((ask("/livez").await, ask("/healthz").await), (StatusCode::OK, StatusCode::SERVICE_UNAVAILABLE));
}
