//! Two-step sign-in through the HTTP API. The database tests need PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test two_step -- --ignored`

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::Utc;
use drive_server::{
    build_router,
    two_step::{decode_base32, totp_code},
    AppState, BlobStore,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "test-token";

struct Server {
    app: Router,
    pool: PgPool,
}

impl Server {
    fn new(pool: PgPool) -> Self {
        let app = build_router(AppState {
            pool: pool.clone().into(),
            blobs: BlobStore::new(std::env::temp_dir().join(Uuid::new_v4().to_string()), 1024),
            api_token: TOKEN.to_string(),
        });
        Self { app, pool }
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(token) = bearer {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let body = match body {
            Some(value) => Body::from(value.to_string()),
            None => Body::empty(),
        };
        let resp = self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn register(&self) -> (String, String, String) {
        let account_id = "a".repeat(64);
        let auth_key = B64.encode([2u8; 32]);
        let body = json!({
            "account_id": account_id,
            "salt_b64": B64.encode([1u8; 16]),
            "auth_key_b64": auth_key,
            "keystore": {
                "cipher_suite": "ML-KEM-1024+X25519+SHA3-256+AES-256-GCM",
                "salt_b64": B64.encode([3u8; 16]),
                "wrapped_master_key_b64": B64.encode([4u8; 32])
            }
        });
        let (status, reg) = self
            .send(Method::POST, "/api/v1/auth/register", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reg}");
        (
            account_id,
            auth_key,
            reg["session_token"].as_str().unwrap().to_string(),
        )
    }

    async fn login(&self, account_id: &str, auth_key: &str) -> (StatusCode, Value) {
        self.send(
            Method::POST,
            "/api/v1/auth/login",
            None,
            Some(json!({
                "account_id": account_id,
                "auth_key_b64": auth_key
            })),
        )
        .await
    }

    async fn setup_and_confirm(&self, session: &str, auth_key: &str) -> (Vec<u8>, Vec<String>) {
        let (status, setup) = self
            .send(
                Method::POST,
                "/api/v1/auth/two-step/setup",
                Some(session),
                Some(json!({ "auth_key_b64": auth_key })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{setup}");
        let secret = decode_base32(setup["secret_base32"].as_str().unwrap()).unwrap();
        let code = totp_code(&secret, Utc::now().timestamp());
        let wrong = if code == "000000" { "000001" } else { "000000" };
        let (status, _) = self
            .send(
                Method::POST,
                "/api/v1/auth/two-step/confirm",
                Some(session),
                Some(json!({ "code": wrong })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, confirm) = self
            .send(
                Method::POST,
                "/api/v1/auth/two-step/confirm",
                Some(session),
                Some(json!({ "code": code })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{confirm}");
        let codes = confirm["backup_codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        (secret, codes)
    }
}

fn assert_unique(codes: &[String]) {
    let mut set = std::collections::HashSet::new();
    for code in codes {
        assert!(set.insert(code.clone()), "duplicate backup code");
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn setup_confirm_login_backup_codes_and_disable(pool: PgPool) {
    let s = Server::new(pool);
    let (account_id, auth_key, session) = s.register().await;

    let (status, status_body) = s
        .send(Method::GET, "/api/v1/auth/two-step", Some(&session), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_body["enabled"], false);

    let (secret, codes) = s.setup_and_confirm(&session, &auth_key).await;
    assert_eq!(codes.len(), 10);
    assert_unique(&codes);
    let (status, status_body) = s
        .send(Method::GET, "/api/v1/auth/two-step", Some(&session), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_body["enabled"], true);
    assert_eq!(status_body["backup_codes_remaining"], 10);

    // The plaintext backup codes are not stored.
    let stored: Vec<Vec<u8>> = sqlx::query_scalar("SELECT code_hash FROM two_step_backup_codes")
        .fetch_all(&s.pool)
        .await
        .unwrap();
    assert_eq!(stored.len(), 10);
    for code in &codes {
        assert!(stored
            .iter()
            .all(|hash| !hash.windows(code.len()).any(|w| w == code.as_bytes())));
    }

    // Password alone no longer issues a session.
    let (status, challenge) = s.login(&account_id, &auth_key).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(challenge["two_step_required"], true);
    assert!(challenge.get("session_token").is_none());
    let token = challenge["challenge_token"].as_str().unwrap().to_string();

    // The code used to confirm cannot be used again.
    let used = totp_code(&secret, Utc::now().timestamp() - 30);
    let (status, _) = s
        .send(
            Method::POST,
            "/api/v1/auth/two-step/verify",
            None,
            Some(json!({ "challenge_token": token, "code": used })),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let next_code = totp_code(&secret, Utc::now().timestamp() + 30);
    let (status, verified) = s
        .send(
            Method::POST,
            "/api/v1/auth/two-step/verify",
            None,
            Some(json!({ "challenge_token": token, "code": next_code })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{verified}");
    assert!(verified["session_token"].as_str().unwrap().starts_with("opsd_"));

    // A backup code works once, then is refused.
    let (_, challenge) = s.login(&account_id, &auth_key).await;
    let token = challenge["challenge_token"].as_str().unwrap().to_string();
    let (status, _) = s
        .send(
            Method::POST,
            "/api/v1/auth/two-step/verify",
            None,
            Some(json!({ "challenge_token": token, "code": codes[0] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, challenge) = s.login(&account_id, &auth_key).await;
    let token = challenge["challenge_token"].as_str().unwrap().to_string();
    let (status, _) = s
        .send(
            Method::POST,
            "/api/v1/auth/two-step/verify",
            None,
            Some(json!({ "challenge_token": token, "code": codes[0] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = s
        .send(
            Method::POST,
            "/api/v1/auth/two-step/verify",
            None,
            Some(json!({ "challenge_token": token, "code": codes[1] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Turning off needs both the password and an unused code.
    let (status, _) = s
        .send(
            Method::POST,
            "/api/v1/auth/two-step/disable",
            Some(&session),
            Some(json!({
                "auth_key_b64": B64.encode([9u8; 32]),
                "code": codes[2]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = s
        .send(
            Method::POST,
            "/api/v1/auth/two-step/disable",
            Some(&session),
            Some(json!({ "auth_key_b64": auth_key, "code": codes[2] })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = s.login(&account_id, &auth_key).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["session_token"].as_str().is_some());
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM two_step_backup_codes")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(remaining, 0);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn repeated_wrong_codes_are_limited(pool: PgPool) {
    let s = Server::new(pool);
    let (account_id, auth_key, session) = s.register().await;
    let (secret, _) = s.setup_and_confirm(&session, &auth_key).await;

    let (_, challenge) = s.login(&account_id, &auth_key).await;
    let token = challenge["challenge_token"].as_str().unwrap().to_string();
    let good = totp_code(&secret, Utc::now().timestamp() + 30);
    let wrong = if good == "000000" { "000001" } else { "000000" };
    for attempt in 1..=5 {
        let (status, _) = s
            .send(
                Method::POST,
                "/api/v1/auth/two-step/verify",
                None,
                Some(json!({ "challenge_token": token, "code": wrong })),
            )
            .await;
        if attempt < 5 {
            assert_eq!(status, StatusCode::UNAUTHORIZED, "attempt {attempt}");
        } else {
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "attempt {attempt}");
        }
    }
    let (status, _) = s
        .send(
            Method::POST,
            "/api/v1/auth/two-step/verify",
            None,
            Some(json!({ "challenge_token": token, "code": good })),
        )
        .await;
    assert_ne!(status, StatusCode::OK);

    // A fresh password challenge cannot immediately brute through either.
    let (_, challenge) = s.login(&account_id, &auth_key).await;
    let token = challenge["challenge_token"].as_str().unwrap().to_string();
    let (status, _) = s
        .send(
            Method::POST,
            "/api/v1/auth/two-step/verify",
            None,
            Some(json!({ "challenge_token": token, "code": good })),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn two_step_management_routes_require_a_token() {
    let app = build_router(AppState {
        pool: PgPool::connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").unwrap().into(),
        blobs: BlobStore::new(std::env::temp_dir().join(Uuid::new_v4().to_string()), 1024),
        api_token: TOKEN.to_string(),
    });
    for (method, uri) in [
        (Method::GET, "/api/v1/auth/two-step"),
        (Method::POST, "/api/v1/auth/two-step/setup"),
        (Method::POST, "/api/v1/auth/two-step/confirm"),
        (Method::POST, "/api/v1/auth/two-step/disable"),
    ] {
        for auth in [None, Some("Bearer wrong")] {
            let mut req = Request::builder().method(method.clone()).uri(uri);
            if let Some(auth) = auth {
                req = req.header("authorization", auth);
            }
            let resp = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{method} {uri} {auth:?}");
        }
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn signing_in_while_turning_it_off_never_deadlocks(pool: PgPool) {
    let server = Server::new(pool.clone());
    let (account, auth_key, session) = server.register().await;
    for _ in 0..10 {
        // Codes that come too late count as wrong ones, and there may be more of them than a guesser gets.
        sqlx::query("DELETE FROM failed_sign_ins").execute(&pool).await.unwrap();
        let (_, codes) = server.setup_and_confirm(&session, &auth_key).await;
        let mut challenges = Vec::new();
        for _ in 0..4 {
            let (_, login) = server.login(&account, &auth_key).await;
            challenges.push(login["challenge_token"].as_str().unwrap().to_string());
        }
        let verify = |n: usize| {
            let body = json!({ "challenge_token": challenges[n], "code": codes[n] });
            server.send(Method::POST, "/api/v1/auth/two-step/verify", None, Some(body))
        };
        let off = json!({ "auth_key_b64": auth_key, "code": codes[9] });
        let disable = server.send(
            Method::POST,
            "/api/v1/auth/two-step/disable",
            Some(&session),
            Some(off),
        );
        let (a, b, off, c, d, login) = tokio::join!(
            verify(0),
            verify(1),
            disable,
            verify(2),
            verify(3),
            server.login(&account, &auth_key)
        );
        assert_eq!(off.0, StatusCode::NO_CONTENT, "{}", off.1);
        assert_eq!(login.0, StatusCode::OK);
        for (status, body) in [a, b, c, d] {
            assert!(matches!(status, StatusCode::OK | StatusCode::UNAUTHORIZED), "{status} {body}");
        }
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_session_alone_cannot_replace_the_keys(pool: PgPool) {
    let server = Server::new(pool);
    let (_, auth_key, session) = server.register().await;
    let put = |token: &'static str, session: Option<&str>, auth_key: Option<&str>| {
        let body = json!({
            "salt_b64": B64.encode([9u8; 16]),
            "wrapped_master_key_b64": token,
            "auth_key_b64": auth_key
        });
        let session = session.map(str::to_string);
        let server = &server;
        async move {
            let bearer = session.as_deref();
            server.send(Method::PUT, "/api/v1/keystore/default", bearer, Some(body)).await.0
        }
    };
    let wrong = B64.encode([7u8; 32]);
    assert_eq!(put("AAAA", Some(&session), None).await, StatusCode::FORBIDDEN);
    assert_eq!(put("AAAA", Some(&session), Some(&wrong)).await, StatusCode::FORBIDDEN);
    assert_eq!(put("AAAA", Some(&session), Some(&auth_key)).await, StatusCode::OK);
    // Sending what is already there changes nothing, so it needs no more than a session.
    assert_eq!(put("AAAA", Some(&session), None).await, StatusCode::OK);
    assert_eq!(put("BBBB", Some(TOKEN), None).await, StatusCode::OK);
}
