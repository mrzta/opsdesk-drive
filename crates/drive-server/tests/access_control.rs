//! Tests that only token holders reach the API. No PostgreSQL needed: rejected requests must never
//! get as far as the database.

use axum::{
    body::Body,
    http::{Method, Request, Response, StatusCode},
    Router,
};
use drive_server::{build_router, AppState, BlobStore};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "test-token";

fn app() -> Router {
    build_router(AppState {
        pool: PgPool::connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").unwrap().into(),
        blobs: BlobStore::new(std::env::temp_dir().join(Uuid::new_v4().to_string()), 1024),
        api_token: TOKEN.to_string(),
    })
}

async fn send(method: Method, uri: &str, headers: &[(&str, &str)]) -> Response<Body> {
    let mut req = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    app().oneshot(req.body(Body::empty()).unwrap()).await.unwrap()
}

#[tokio::test]
async fn every_api_route_requires_the_exact_token() {
    let id = Uuid::new_v4();
    let blob = format!("/api/v1/blobs/{id}");
    let node = format!("/api/v1/nodes/{id}");
    let versions = format!("{node}/versions");
    let version = format!("{node}/versions/1");
    let trashed = format!("/api/v1/trash/{id}");
    let restore = format!("{trashed}/restore");
    let file_request = format!("/api/v1/file-requests/{id}");
    let request_uploads = format!("{file_request}/uploads");
    let request_upload = format!("{request_uploads}/{id}");
    let share = format!("/api/v1/shares/{id}");
    let (share_secret, share_expiry) = (format!("{share}/secret"), format!("{share}/expiry"));
    let routes = [
        (Method::GET, "/api/v1/keystore/default"),
        (Method::PUT, "/api/v1/keystore/default"),
        (Method::GET, "/api/v1/nodes"),
        (Method::POST, "/api/v1/nodes"),
        (Method::GET, node.as_str()),
        (Method::DELETE, node.as_str()),
        (Method::GET, versions.as_str()),
        (Method::GET, version.as_str()),
        (Method::GET, "/api/v1/trash"),
        (Method::DELETE, "/api/v1/trash"),
        (Method::DELETE, trashed.as_str()),
        (Method::POST, restore.as_str()),
        (Method::GET, "/api/v1/sync/changes"),
        (Method::GET, "/api/v1/retention"),
        (Method::PUT, "/api/v1/retention"),
        (Method::GET, "/api/v1/usage"),
        (Method::GET, blob.as_str()),
        (Method::HEAD, blob.as_str()),
        (Method::PUT, blob.as_str()),
        (Method::GET, "/api/v1/file-requests"),
        (Method::POST, "/api/v1/file-requests"),
        (Method::DELETE, file_request.as_str()),
        (Method::GET, request_uploads.as_str()),
        (Method::DELETE, request_upload.as_str()),
        (Method::GET, "/api/v1/shares"),
        (Method::POST, "/api/v1/shares"),
        (Method::DELETE, share.as_str()),
        (Method::PUT, share_secret.as_str()),
        (Method::PUT, share_expiry.as_str()),
    ];
    for (method, uri) in routes {
        let no_token = send(method.clone(), uri, &[]).await;
        assert_eq!(no_token.status(), StatusCode::UNAUTHORIZED, "{method} {uri}");
        for bad in ["Bearer ", "Bearer wrong", "Bearer test-token2", "test-token"] {
            let resp = send(method.clone(), uri, &[("authorization", bad)]).await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{method} {uri} {bad:?}");
        }
    }

    // The right token gets through to the (empty) blob store.
    let auth = format!("Bearer {TOKEN}");
    let resp = send(Method::HEAD, &blob, &[("authorization", &auth)]).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn browsers_are_never_granted_cross_origin_access() {
    let uri = format!("/api/v1/nodes/{}", Uuid::new_v4());
    let auth = format!("Bearer {TOKEN}");
    let origin = ("origin", "https://evil.example");
    let preflight = send(
        Method::OPTIONS,
        &uri,
        &[
            origin,
            ("access-control-request-method", "DELETE"),
            ("access-control-request-headers", "authorization"),
        ],
    )
    .await;
    assert!(!preflight.status().is_success());

    let blob = format!("/api/v1/blobs/{}", Uuid::new_v4());
    let actual = send(Method::GET, &blob, &[origin, ("authorization", &auth)]).await;
    for resp in [preflight, actual] {
        assert!(
            !resp
                .headers()
                .keys()
                .any(|name| name.as_str().starts_with("access-control-")),
            "unexpected CORS headers: {:?}",
            resp.headers()
        );
    }
}
