//! Only token holders reach the device list. No PostgreSQL needed: rejected requests must never get
//! as far as the database.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use drive_server::{build_router, AppState, BlobStore};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

#[tokio::test]
async fn device_routes_require_a_token() {
    let app = build_router(AppState {
        pool: PgPool::connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").unwrap().into(),
        blobs: BlobStore::new(std::env::temp_dir().join(Uuid::new_v4().to_string()), 1024),
        api_token: "test-token".to_string(),
    });
    let one = format!("/api/v1/devices/{}", Uuid::new_v4());
    for (method, uri) in [
        (Method::GET, "/api/v1/devices"),
        (Method::PUT, one.as_str()),
        (Method::DELETE, one.as_str()),
    ] {
        for auth in [None, Some("Bearer wrong")] {
            let mut req = Request::builder().method(method.clone()).uri(uri);
            if let Some(auth) = auth {
                req = req.header("authorization", auth);
            }
            let resp = app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{method} {uri} {auth:?}");
        }
    }
}
