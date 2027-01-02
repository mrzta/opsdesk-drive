//! What a session of the page in the browser may do, how long it lasts, and the list in parts.

mod common;

use std::collections::HashSet;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use common::{account, new_server, Server};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

async fn sign_in(server: &Server, name: &str) -> String {
    let made = account(name, None);
    let body = json!({ "account_id": made["account_id"], "auth_key_b64": made["auth_key_b64"] });
    let request = Request::post("/api/v1/auth/login")
        .header("content-type", "application/json")
        .header("x-opsdesk-browser", "1")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = server.copies[0].0.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let answer: Value = serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    answer["session_token"].as_str().unwrap().to_string()
}

/// Every route that the source names, with something for each id.
fn all_routes() -> Vec<String> {
    let mut found = HashSet::new();
    for file in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        for part in text.split("\"/api/v1/").skip(1) {
            let path = part.split('"').next().unwrap();
            if path.contains([' ', '?', '\n']) || path.is_empty() {
                continue;
            }
            let path: Vec<String> = path
                .split('/')
                .map(|part| match part {
                    "{version}" => "1".to_string(),
                    "{id}" if path.starts_with("keystore") => "default".to_string(),
                    part if part.starts_with('{') => Uuid::new_v4().to_string(),
                    part => part.to_string(),
                })
                .collect();
            found.insert(format!("/api/v1/{}", path.join("/")));
        }
    }
    found.into_iter().collect()
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn a_browser_gets_nowhere_but_where_the_page_needs_to(pool: PgPool) {
    let server = new_server(&pool).await;
    let app = server.admin().await;
    let browser = sign_in(&server, "admin").await;
    // A server from before 2.1 does not know such a token, nor find the session by the hash it would make of it.
    assert!(browser.starts_with("opsb_") && app.starts_with("opsd_"));
    let found: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE token_hash = $1")
        .bind(blake3::hash(browser.as_bytes()).as_bytes().as_slice())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(found, 0);
    assert_eq!(server.get("/api/v1/nodes/list", &browser).await.0, StatusCode::OK);
    assert_eq!(server.get("/api/v1/usage", &browser).await.0, StatusCode::OK);

    let routes = all_routes();
    assert!(routes.len() > 60, "{}", routes.len());
    let open = ["nodes/list", "nodes", "trash", "sync", "usage", "devices", "blobs", "photo-previews"];
    for path in &routes {
        let rest = path.strip_prefix("/api/v1/").unwrap();
        // Signing in needs no session.
        if ["auth/", "share/", "request/", "device-links"].iter().any(|public| rest.starts_with(public)) {
            continue;
        }
        for method in [Method::GET, Method::POST, Method::PUT, Method::DELETE] {
            let (status, _) = server.raw(method.clone(), path, &browser, vec![]).await;
            let first = rest.split('/').next().unwrap();
            let may_be_open = open.iter().any(|open| open.split('/').next() == Some(first));
            assert!(
                // Some look at what was sent before they look at who sent it.
                may_be_open || matches!(status.as_u16(), 401 | 403 | 404 | 405 | 415),
                "{method} {path} gave {status}"
            );
        }
    }
    let other = Uuid::new_v4();
    for (method, path) in [
        (Method::GET, "keystore/default".to_string()),
        (Method::DELETE, "trash".to_string()),
        (Method::DELETE, format!("trash/{other}")),
        (Method::DELETE, format!("devices/{other}")),
        (Method::PUT, format!("devices/{other}")),
        (Method::GET, format!("nodes/{other}/versions")),
        (Method::POST, "auth/password".to_string()),
        (Method::PUT, "auth/recovery-key".to_string()),
        (Method::POST, "auth/delete-account".to_string()),
    ] {
        let (status, _) = server.raw(method.clone(), &format!("/api/v1/{path}"), &browser, b"{}".to_vec()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    // Neither the admin's pages nor shared folders nor letting in a device, which ask in a place of their own.
    for path in ["people", "server", "shared-folders"] {
        let (status, _) = server.get(&format!("/api/v1/{path}"), &browser).await;
        assert!(matches!(status.as_u16(), 401 | 403), "{path} gave {status}");
    }
    assert_eq!(server.get("/api/v1/people", &app).await.0, StatusCode::OK);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn a_browsers_session_ends_by_itself(pool: PgPool) {
    let server = new_server(&pool).await;
    let app = server.admin().await;
    let works = async |token: &str| server.get("/api/v1/usage", token).await.0 == StatusCode::OK;
    let devices = async || server.get("/api/v1/devices", &app).await.1.as_array().unwrap().len();
    for change in [
        "created_at = NOW() - INTERVAL '12 hours 1 minute', expires_at = NOW() + INTERVAL '30 days'",
        "created_at = NOW() - INTERVAL '2 hours', last_used_at = NOW() - INTERVAL '61 minutes'",
        "created_at = NOW() - INTERVAL '61 minutes', last_used_at = NULL",
    ] {
        let browser = sign_in(&server, "admin").await;
        assert!(works(&browser).await);
        assert_eq!(devices().await, 2);
        let lasts: bool = sqlx::query_scalar("SELECT bool_and(expires_at <= NOW() + INTERVAL '12 hours') FROM sessions WHERE browser")
            .fetch_one(&pool).await.unwrap();
        assert!(lasts, "using it does not make it last longer");
        for of in ["browser", "NOT browser"] {
            sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE sessions SET {change} WHERE {of}"))).execute(&pool).await.unwrap();
        }
        assert!(!works(&browser).await, "{change}");
        assert!(works(&app).await, "an app is not touched: {change}");
        assert_eq!(devices().await, 1);
        sqlx::query("DELETE FROM sessions WHERE browser").execute(&pool).await.unwrap();
    }
}

/// The ids in the list, read in parts of this many.
async fn listed(server: &Server, token: &str, limit: usize) -> Vec<(Uuid, bool, usize)> {
    let (mut found, mut after) = (Vec::new(), String::new());
    loop {
        let query = if after.is_empty() { String::new() } else { format!("&after={after}") };
        let path = format!("/api/v1/nodes/list?limit={limit}{query}");
        let (status, bytes) = server.raw(Method::GET, &path, token, vec![]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..4], b"ODL1");
        let long = usize::from(u16::from_be_bytes([bytes[28], bytes[29]]));
        after = String::from_utf8(bytes[30..30 + long].to_vec()).unwrap();
        let mut at = 30 + long;
        let before = found.len();
        while at < bytes.len() {
            let size = u32::from_be_bytes(bytes[at + 65..at + 69].try_into().unwrap()) as usize;
            found.push((Uuid::from_slice(&bytes[at..at + 16]).unwrap(), bytes[at + 32] == 1, size));
            at += 69 + size;
        }
        assert_eq!(at, bytes.len());
        assert!(found.len() - before <= limit);
        if after.is_empty() {
            return found;
        }
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn the_list_in_parts_has_everything_once(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    for _ in 0..7 {
        server.file(&admin, &[1; 50]).await;
    }
    server.file(&anna, &[2; 50]).await;
    // All at the same moment, as after a restore.
    sqlx::query("UPDATE nodes SET updated_at = date_trunc('second', NOW()) WHERE id IN (SELECT id FROM nodes LIMIT 4)")
        .execute(&pool).await.unwrap();
    let whole: HashSet<String> = server.get("/api/v1/nodes", &admin).await.1.as_array().unwrap()
        .iter().map(|node| node["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(whole.len(), 7);
    let browser = sign_in(&server, "admin").await;
    for limit in [1, 2, 3, 7, 2000] {
        let parts = listed(&server, &browser, limit).await;
        assert_eq!(parts.len(), 7, "in parts of {limit}");
        assert_eq!(parts.iter().map(|(id, ..)| id.to_string()).collect::<HashSet<_>>(), whole);
        assert!(parts.iter().all(|(.., size)| *size > 0));
    }
    let gone = listed(&server, &browser, 2000).await[0].0;
    assert!(server.raw(Method::DELETE, &format!("/api/v1/nodes/{gone}"), &browser, vec![]).await.0.is_success());
    assert_eq!(listed(&server, &browser, 2).await.len(), 6);
    let (status, _) = server.get("/api/v1/nodes/list?after=nonsense", &browser).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn the_page_is_there_only_if_the_admin_wants_it(pool: PgPool) {
    let server = new_server(&pool).await;
    let ask = async |router: &axum::Router, path: &str, header: Option<(&str, &str)>| {
        let mut request = Request::get(path);
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        let response = router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        let (parts, body) = response.into_parts();
        (parts.status, parts.headers, String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap())
    };
    let off = &server.copies[0].0;
    assert_eq!(ask(off, "/drive", None).await.0, StatusCode::NOT_FOUND);
    for path in ["/", "/join"] {
        assert!(!ask(off, path, None).await.2.contains("/drive\""));
    }
    let on = drive_server::build_server_with(server.copies[0].1.clone(), true);
    for path in ["/", "/join"] {
        assert!(ask(&on, path, None).await.2.contains("href=\"/drive\""), "{path}");
    }
    let (status, headers, text) = ask(&on, "/drive", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, ask(&on, "/drive", None).await.2);
    assert!(text.contains("could change this page and then read all your files"));
    for part in ["__STYLE__", "__WASM__", "__WORKER__", "__SCRIPT__"] {
        assert!(!text.contains(part), "{part}");
    }
    assert_eq!(text.matches("</script>").count(), 3);
    // Nothing from elsewhere.
    for address in text.split("http").skip(1).filter(|rest| rest.starts_with("://") || rest.starts_with("s://")) {
        assert!(address.starts_with("://www.w3.org/2000/svg"), "{}", &address[..40]);
    }
    let policy = headers["content-security-policy"].to_str().unwrap();
    for (from, to) in [("<style>", "</style>"), ("<script>", "</script>")] {
        let part = text.split(from).nth(1).unwrap().split(to).next().unwrap();
        let hash = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, <sha2::Sha256 as sha2::Digest>::digest(part));
        assert!(policy.contains(&format!("'sha256-{hash}'")), "{from}");
    }
    assert!(!policy.contains("unsafe-inline") && !policy.contains("unsafe-eval'") | policy.contains("'wasm-unsafe-eval'"));
    assert_eq!(headers["cross-origin-opener-policy"], "same-origin");
    let tag = headers["etag"].to_str().unwrap().to_string();
    for known in [tag.clone(), format!("W/{tag}"), format!("\"x\", {tag}")] {
        assert_eq!(ask(&on, "/drive", Some(("if-none-match", &known))).await.0, StatusCode::NOT_MODIFIED);
    }
    assert_eq!(ask(&on, "/drive", Some(("if-none-match", "\"x\""))).await.0, StatusCode::OK);
    // Whether it is on or off, a service worker that somebody left behind is sent away.
    for router in [off, &on] {
        let (status, headers, text) = ask(router, "/anything.js", Some(("service-worker", "script"))).await;
        assert_eq!((status, headers["content-type"].to_str().unwrap()), (StatusCode::OK, "text/javascript"));
        assert!(text.contains("unregister"));
    }
}
