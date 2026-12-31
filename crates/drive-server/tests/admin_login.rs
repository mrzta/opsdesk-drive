//! Only the person who set the server up can create its account. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test admin_login -- --ignored`

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use drive_server::{admin_login, build_router_with, Access, AppState, BlobStore};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

fn server(pool: &PgPool) -> Router {
    let state = AppState {
        pool: pool.clone().into(),
        blobs: BlobStore::new(std::env::temp_dir().join(Uuid::new_v4().to_string()), 1024),
        api_token: "test-token".to_string(),
    };
    build_router_with(state, Access { needs_admin_login: true, ..Access::default() })
}

async fn send(app: &Router, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(format!("/api/v1/auth/{path}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn account(starting_password: Option<&str>) -> Value {
    let salt = "AAAAAAAAAAAAAAAAAAAAAA==";
    let mut account = json!({
        "account_id": "0123456789abcdef".repeat(4),
        "salt_b64": salt,
        "auth_key_b64": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=",
        "keystore": { "salt_b64": salt, "wrapped_master_key_b64": "AAAA" }
    });
    if let Some(password) = starting_password {
        account["starting_password"] = json!(password);
    }
    account
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn nobody_gets_in_without_the_starting_password(pool: PgPool) {
    let app = server(&pool);
    let (_, status) = send(&app, Method::GET, "status", Value::Null).await;
    assert_eq!((&status["has_users"], &status["needs_admin_login"]), (&json!(false), &json!(true)));
    // Not even before there is one.
    for password in [None, Some("")] {
        assert_eq!(send(&app, Method::POST, "register", account(password)).await.0, StatusCode::FORBIDDEN);
    }

    let first = admin_login::make(&pool).await.unwrap().unwrap();
    let password = admin_login::make(&pool).await.unwrap().unwrap();
    let kept: (Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT salt, verifier FROM admin_login").fetch_one(&pool).await.unwrap();
    assert!(!format!("{kept:?}").contains(&format!("{:?}", password.as_bytes())));

    let (code, answer) = send(&app, Method::POST, "register", account(None)).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    assert!(answer["error"].as_str().unwrap().contains("update this app"), "{answer}");
    // The one from before counts no more, and nor do guesses.
    for wrong in [first.as_str(), "", "AAAA-AAAA-AAAA-AAAA"] {
        assert_eq!(send(&app, Method::POST, "register", account(Some(wrong))).await.0, StatusCode::UNAUTHORIZED);
        let check = json!({ "starting_password": wrong });
        assert_eq!(send(&app, Method::POST, "admin-login", check).await.0, StatusCode::UNAUTHORIZED);
    }
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(&pool).await.unwrap();
    assert_eq!(users, 0);

    // Too late.
    sqlx::query("UPDATE admin_login SET created_at = NOW() - INTERVAL '8 days'").execute(&pool).await.unwrap();
    assert_eq!(send(&app, Method::POST, "register", account(Some(&password))).await.0, StatusCode::FORBIDDEN);
    sqlx::query("UPDATE admin_login SET created_at = NOW()").execute(&pool).await.unwrap();

    // The right one, however it is typed. Asking does not use it up.
    let typed = password.to_lowercase().replace('-', " ");
    let check = json!({ "starting_password": typed });
    assert_eq!(send(&app, Method::POST, "admin-login", check.clone()).await.0, StatusCode::NO_CONTENT);
    assert_eq!(send(&app, Method::POST, "register", account(Some(&typed))).await.0, StatusCode::CREATED);

    // From then on it is worth nothing, and there is no new one.
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM admin_login").fetch_one(&pool).await.unwrap();
    assert_eq!(left, 0);
    assert_eq!(send(&app, Method::POST, "admin-login", check.clone()).await.0, StatusCode::CONFLICT);
    assert_eq!(send(&app, Method::POST, "register", account(Some(&typed))).await.0, StatusCode::CONFLICT);
    assert_eq!(admin_login::make(&pool).await.unwrap(), None);
    let (_, status) = send(&app, Method::GET, "status", Value::Null).await;
    assert_eq!((&status["has_users"], &status["needs_admin_login"]), (&json!(true), &json!(false)));

    // Not even after the account is gone: the owner has the setup make another one.
    sqlx::query("TRUNCATE users, key_store CASCADE").execute(&pool).await.unwrap();
    assert_eq!(send(&app, Method::POST, "register", account(Some(&typed))).await.0, StatusCode::FORBIDDEN);
    let next = admin_login::make(&pool).await.unwrap().unwrap();
    assert_eq!(send(&app, Method::POST, "register", account(Some(&next))).await.0, StatusCode::CREATED);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn guessing_is_slowed_down(pool: PgPool) {
    let app = server(&pool);
    admin_login::make(&pool).await.unwrap().unwrap();
    let mut answers = Vec::new();
    for n in 0..40 {
        let guess = json!({ "starting_password": format!("AAAA-AAAA-AAAA-{n:04}") });
        answers.push(send(&app, Method::POST, "admin-login", guess).await.0);
    }
    assert_eq!(answers[0], StatusCode::UNAUTHORIZED);
    assert_eq!(answers[39], StatusCode::TOO_MANY_REQUESTS);
}
