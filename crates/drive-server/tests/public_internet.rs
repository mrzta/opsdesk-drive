//! What strangers on the internet can do to the server.

use std::{net::SocketAddr, time::Duration};

use axum::{
    body::{Body, Bytes},
    extract::ConnectInfo,
    http::{Method, Request, Response, StatusCode},
    Router,
};
use drive_server::{build_router_with, limits::SignInLimiter, Access, AppState, BlobStore};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

/// Nothing here gets as far as the database, which does not exist.
fn app(trust_proxy: bool) -> Router {
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(50))
        .connect_lazy("postgres://nobody:none@127.0.0.1:1/none")
        .unwrap();
    let data_dir = std::env::temp_dir().join(format!("opsdesk-public-{}", Uuid::new_v4()));
    let state = AppState {
        pool: pool.into(),
        blobs: BlobStore::new(data_dir, 1024),
        api_token: "test-token".to_string(),
    };
    let access = Access { limiter: SignInLimiter::new(trust_proxy.into()), ..Access::default() };
    build_router_with(state, access)
}

async fn send(app: &Router, uri: &str, forwarded: Option<&str>, body: Body) -> Response<Body> {
    let method = if uri.starts_with("/api/v1/blobs") { Method::PUT } else { Method::POST };
    let method = if uri.contains("/share") || uri == "/healthz" || uri.starts_with("/s/") {
        Method::GET
    } else {
        method
    };
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("authorization", "Bearer test-token");
    if let Some(forwarded) = forwarded {
        req = req.header("x-forwarded-for", forwarded).header("cf-connecting-ip", "9.9.9.9");
    }
    let mut req = req.body(body).unwrap();
    req.extensions_mut().insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 5], 4000))));
    app.clone().oneshot(req).await.unwrap()
}

#[tokio::test]
async fn every_answer_has_the_security_headers() {
    let app = app(false);
    let share = Uuid::new_v4();
    let page = format!("/s/{share}");
    let manifest = format!("/api/v1/share/{share}");
    for uri in ["/healthz", "/api/v1/auth/login", "/api/v1/nodes", "/nothing", &page, &manifest] {
        let response = send(&app, uri, None, Body::empty()).await;
        let header = |name: &str| {
            response.headers().get(name).map(|v| v.to_str().unwrap()).unwrap_or_default()
        };
        assert_eq!(header("x-content-type-options"), "nosniff", "{uri}");
        assert_eq!(header("referrer-policy"), "no-referrer", "{uri}");
        assert_eq!(header("cache-control"), "no-store", "{uri}");
        if uri == page {
            let policy = header("content-security-policy");
            assert!(policy.starts_with("default-src 'none'; script-src 'nonce-"), "{policy}");
            assert!(!policy.contains("unsafe"), "{policy}");
        }
    }
}

#[tokio::test]
async fn the_front_page_leads_to_the_newest_apps() {
    let request = Request::get("/").body(Body::empty()).unwrap();
    let response = app(false).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let header = |name: &str| response.headers()[name].to_str().unwrap().to_string();
    assert_eq!(header("content-type"), "text/html; charset=utf-8");
    assert_eq!(header("x-content-type-options"), "nosniff");
    // Nothing on it runs or is fetched from elsewhere.
    assert!(header("content-security-policy").starts_with("default-src 'none'; style-src 'unsafe-inline';"));
    let page = axum::body::to_bytes(response.into_body(), 100_000).await.unwrap();
    let page = String::from_utf8(page.to_vec()).unwrap();
    assert!(page.contains("https://github.com/mrzta/opsdesk-drive/releases/latest/download/OpsDeskDrive-android.apk"));
    assert!(page.contains("https://apps.microsoft.com/detail/9NJK8L97RDM1"));
    assert!(!page.contains("<script"));
}

#[tokio::test]
async fn one_address_cannot_ask_without_end() {
    let app = app(true);
    let ask = |forwarded: &'static str| {
        send(&app, "/api/v1/auth/challenge", Some(forwarded), Body::from("{}"))
    };
    let mut refused = None;
    for _ in 0..70 {
        // What the client puts in front of the address that the proxy adds changes nothing.
        let response = ask("1.2.3.4, 198.51.100.7").await;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            refused = Some(response);
            break;
        }
    }
    let refused = refused.expect("a limit");
    assert_eq!(refused.headers()["retry-after"], "1");
    assert_eq!(ask("5.6.7.8, 198.51.100.7").await.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_ne!(ask("198.51.100.8").await.status(), StatusCode::TOO_MANY_REQUESTS);
    // Links have an allowance of their own.
    let link = format!("/api/v1/share/{}", Uuid::new_v4());
    let link = send(&app, &link, Some("198.51.100.7"), Body::empty()).await;
    assert_ne!(link.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test(start_paused = true)]
async fn a_body_that_stops_arriving_is_dropped() {
    let app = app(false);
    let stalled = || {
        let first = futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from("{"))]);
        Body::from_stream(futures_util::StreamExt::chain(first, futures_util::stream::pending()))
    };
    let blob = format!("/api/v1/blobs/{}", Uuid::new_v4());
    for uri in ["/api/v1/auth/login", "/api/v1/nodes", &blob] {
        let answer = tokio::time::timeout(
            Duration::from_secs(90),
            send(&app, uri, None, stalled()),
        )
        .await
        .unwrap_or_else(|_| panic!("{uri} waits forever"));
        assert!(!answer.status().is_success(), "{uri}");
    }
}
