//! For the page that opens a drive in the browser: what its session may do, and a list that it can read in parts.

use std::sync::OnceLock;

use axum::{
    body::Body,
    extract::{Query, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::{DateTime, Duration, Utc};
use futures_util::TryStreamExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    error::AppError,
    history,
    routes::{AppState, NodeRow},
};

/// The page with everything in it, and what goes with it.
struct Page {
    text: String,
    policy: HeaderValue,
    tag: HeaderValue,
}

fn put_together() -> Page {
    let script = include_str!("../static/drive.js");
    let style = include_str!("../static/drive.css");
    let worker = concat!(include_str!("../static/drive-core.js"), "\n", include_str!("../static/drive-worker.js"));
    let wasm = B64.encode(include_bytes!("../static/drive-core.wasm"));
    let parts = [("__STYLE__", style), ("__WASM__", &wasm), ("__WORKER__", worker), ("__SCRIPT__", script)];
    let mut rest = include_str!("../static/drive.html");
    let mut text = String::with_capacity(rest.len() + parts.iter().map(|(_, part)| part.len()).sum::<usize>());
    // One after the other, so that no part is looked through for the names of the others.
    for (name, part) in parts {
        let (before, after) = rest.split_once(name).expect("the page has a place for each part");
        text.push_str(before);
        text.push_str(part);
        rest = after;
    }
    text.push_str(rest);
    let hash = |part: &str| format!("'sha256-{}'", B64.encode(Sha256::digest(part)));
    let policy = format!(
        "default-src 'none'; script-src {} 'wasm-unsafe-eval'; style-src {}; worker-src blob:; connect-src 'self'; \
         img-src blob:; media-src blob:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; \
         require-trusted-types-for 'script'; trusted-types drive",
        hash(script),
        hash(style),
    );
    let tag = format!("\"{}\"", hex(&Sha256::digest(&text)));
    let header = |text: String| HeaderValue::from_str(&text).expect("only letters and signs that are allowed");
    Page { policy: header(policy), tag: header(tag), text }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `GET /drive` — opens a drive in the browser. The same for everybody, and it says nothing about this server.
pub(crate) async fn page(headers: HeaderMap) -> Response {
    static PAGE: OnceLock<Page> = OnceLock::new();
    let page = PAGE.get_or_init(put_together);
    let known = headers.get(header::IF_NONE_MATCH).is_some_and(|known| {
        // A proxy that compresses the page marks its tag as weak.
        let plain = |one: &[u8]| one.trim_ascii().strip_prefix(b"W/").unwrap_or(one.trim_ascii()) == page.tag.as_bytes();
        known.as_bytes().split(|byte| *byte == b',').any(plain)
    });
    let mut response = if known {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], page.text.as_str()).into_response()
    };
    let set = response.headers_mut();
    set.insert(header::CONTENT_SECURITY_POLICY, page.policy.clone());
    set.insert(header::ETAG, page.tag.clone());
    set.insert(header::VARY, HeaderValue::from_static("Service-Worker"));
    // Asks each time, so that a new version shows at once.
    set.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

/// The server has no service worker. One that is there all the same was left by somebody who had broken in, and
/// would go on answering in this browser after the server is well again. The browser asks for it anew now and then,
/// and gets this one, which takes itself away.
pub(crate) async fn end_service_workers(request: Request, next: Next) -> Response {
    const GO: &str = "self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', event => event.waitUntil(self.registration.unregister()
  .then(() => self.clients.matchAll({ type: 'window' })).then(all => Promise.all(all.map(one => one.navigate(one.url))))));
";
    if matches!(*request.method(), Method::GET | Method::HEAD)
        && request.headers().get("service-worker").is_some_and(|what| what == "script") {
        // It may have been put below any path, and then only leaves if this one may stand in the same place.
        let allowed = [(header::CONTENT_TYPE.as_str(), "text/javascript"), ("service-worker-allowed", "/"), ("vary", "Service-Worker")];
        return (allowed, Body::from(GO)).into_response();
    }
    next.run(request).await
}

/// The page sends it with each sign-in, and gets a session that can do less.
pub(crate) const BROWSER_HEADER: &str = "x-opsdesk-browser";

/// However much it is used.
const LONGEST_HOURS: i64 = 12;
/// Without a single request.
#[cfg(test)]
const IDLE_MINUTES: i64 = 60;

/// SQL for a session that still works. A browser's is judged by when it began, as a copy of the server from before
/// may have given it more time.
pub(crate) const STILL_WORKS: &str = "revoked_at IS NULL AND expires_at > NOW()
    AND NOT (browser AND (created_at < NOW() - INTERVAL '12 hours'
                          OR COALESCE(last_used_at, created_at) < NOW() - INTERVAL '60 minutes'))";

pub(crate) fn is_browser(headers: &HeaderMap) -> bool {
    headers.contains_key(BROWSER_HEADER)
}

pub(crate) fn ends_at(now: DateTime<Utc>) -> DateTime<Utc> {
    now + Duration::hours(LONGEST_HOURS)
}

/// Whether the page may ask for this. Whatever is not in here is refused, also what is added to the server later:
/// a browser that somebody left open, or a token that got out, can then not delete for good, sign out other
/// devices, or get the sealed keys to try passwords on.
pub(crate) fn may_ask(method: &Method, path: &str, session: Uuid) -> bool {
    let Some(path) = path.strip_prefix("/api/v1/") else { return false };
    let parts: Vec<&str> = path.split('/').collect();
    let id = |part: &str| Uuid::parse_str(part).ok();
    match (method.as_str(), parts.as_slice()) {
        ("GET", ["nodes", "list"] | ["trash"] | ["sync", "changes"] | ["usage"] | ["devices"]) => true,
        ("GET", ["nodes", node]) => id(node).is_some(),
        ("GET" | "HEAD" | "PUT", ["blobs", blob]) => id(blob).is_some(),
        ("POST", ["nodes"] | ["photo-previews"] | ["auth", "logout"]) => true,
        ("POST", ["trash", node, "restore"]) => id(node).is_some(),
        ("PUT", ["photo-previews", node]) => id(node).is_some(),
        // Only to say what it is itself.
        ("PUT", ["devices", device]) => id(device) == Some(session),
        // Into the trash.
        ("DELETE", ["nodes", node]) => id(node).is_some(),
        _ => false,
    }
}

const MOST_ITEMS: i64 = 2000;
/// A part ends after this many bytes, as the details of an item can be large.
const MOST_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
pub(crate) struct ListQuery {
    after: Option<String>,
    limit: Option<i64>,
}

/// Where a part of the list ended: folders first, then the newest.
struct Place {
    is_dir: bool,
    micros: i64,
    id: Uuid,
}

impl Place {
    fn read(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let place = Self {
            is_dir: parts.next()? == "1",
            micros: parts.next()?.parse().ok()?,
            id: parts.next()?.parse().ok()?,
        };
        parts.next().is_none().then_some(place)
    }
}

/// `GET /api/v1/nodes/list?after=&limit=` — everything that is not in the trash, without the pieces of the files,
/// in parts. All numbers are big-endian:
///
/// - `ODL1`, the newest change (8), the history's id (16)
/// - the length (2) of what to send as `after` for the next part, and that. Nothing at the end of the list
/// - for each item: id (16), folder (16, zeros for none), 1 for a folder (1), version (8), added, contents changed
///   and changed (8 each, seconds since 1970), the length of its sealed details (4), and those
pub(crate) async fn list_nodes(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<impl IntoResponse, AppError> {
    let wrong = || AppError::BadRequest("after is not from this list".to_string());
    let after = query.after.as_deref().map(|text| Place::read(text).ok_or_else(wrong)).transpose()?;
    let from = after.as_ref().map(|place| DateTime::from_timestamp_micros(place.micros).ok_or_else(wrong)).transpose()?;
    let limit = query.limit.unwrap_or(MOST_ITEMS).clamp(1, MOST_ITEMS);
    // Before the list: whatever changes meanwhile is then asked for twice rather than missed.
    let latest = history::latest_change(&state.pool).await?;
    let history_id = history::history_id(&state.pool).await?;
    // One more than asked for shows whether there is a next part. Read one by one, so that they are never all there.
    let mut nodes = sqlx::query_as::<_, NodeRow>(
        r#"
        SELECT id, parent_id, is_dir, encrypted_meta, version, created_at, contents_at, updated_at, deleted_at
        FROM nodes
        WHERE deleted_at IS NULL
          AND ($1::BOOLEAN IS NULL OR (is_dir, updated_at, id) < ($1, $2, $3))
        ORDER BY is_dir DESC, updated_at DESC, id DESC
        LIMIT $4 + 1
        "#,
    )
    .bind(after.as_ref().map(|place| place.is_dir))
    .bind(from)
    .bind(after.as_ref().map(|place| place.id))
    .bind(limit)
    .fetch(&state.pool);
    let (mut items, mut count, mut next, mut last) = (Vec::new(), 0, String::new(), String::new());
    while let Some(node) = nodes.try_next().await? {
        if count == limit || (count > 0 && items.len() + node.encrypted_meta.len() > MOST_BYTES) {
            next = last;
            break;
        }
        let changed = node.updated_at.timestamp();
        let seconds = |at: Option<DateTime<Utc>>| at.map_or(changed, |at| at.timestamp());
        items.extend_from_slice(node.id.as_bytes());
        items.extend_from_slice(node.parent_id.unwrap_or_default().as_bytes());
        items.push(u8::from(node.is_dir));
        for number in [node.version, seconds(node.created_at), seconds(node.contents_at), changed] {
            items.extend_from_slice(&number.to_be_bytes());
        }
        items.extend_from_slice(&(node.encrypted_meta.len() as u32).to_be_bytes());
        items.extend_from_slice(&node.encrypted_meta);
        last = format!("{}.{}.{}", u8::from(node.is_dir), node.updated_at.timestamp_micros(), node.id);
        count += 1;
    }
    let mut out = Vec::with_capacity(64 + next.len() + items.len());
    out.extend_from_slice(b"ODL1");
    out.extend_from_slice(&latest.to_be_bytes());
    out.extend_from_slice(history_id.unwrap_or_default().as_bytes());
    out.extend_from_slice(&(next.len() as u16).to_be_bytes());
    out.extend_from_slice(next.as_bytes());
    out.extend_from_slice(&items);
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], out))
}

/// The session that a request is made with.
#[derive(FromRow)]
pub(crate) struct Session {
    pub(crate) id: Uuid,
    pub(crate) browser: bool,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) expires_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_may_only_ask_for_what_the_page_needs() {
        let (me, other) = (Uuid::new_v4(), Uuid::new_v4());
        let may = |method: &str, path: &str| may_ask(&method.parse().unwrap(), &format!("/api/v1/{path}"), me);
        for (method, path) in [
            ("GET", "nodes/list".to_string()),
            ("GET", format!("nodes/{other}")),
            ("PUT", format!("blobs/{other}")),
            ("POST", "nodes".to_string()),
            ("POST", format!("trash/{other}/restore")),
            ("PUT", format!("devices/{me}")),
            ("DELETE", format!("nodes/{other}")),
        ] {
            assert!(may(method, &path), "{method} {path}");
        }
        for (method, path) in [
            ("GET", "keystore/default".to_string()),
            ("GET", "nodes".to_string()),
            ("GET", format!("nodes/{other}/versions")),
            ("DELETE", "trash".to_string()),
            ("DELETE", format!("trash/{other}")),
            ("DELETE", format!("devices/{other}")),
            ("PUT", format!("devices/{other}")),
            ("PUT", "retention".to_string()),
            ("POST", "auth/password".to_string()),
            // Else somebody with a stolen token could try out passwords there.
            ("PUT", "auth/recovery-key".to_string()),
            ("POST", "auth/delete-account".to_string()),
            ("POST", "nodes/".to_string()),
            ("GET", format!("nodes/{other}/../../keystore/default")),
        ] {
            assert!(!may(method, &path), "{method} {path}");
        }
        assert!(!may_ask(&Method::GET, "/metrics", me));
    }

    #[test]
    fn the_times_in_sql_are_those_in_the_code() {
        assert!(STILL_WORKS.contains(&format!("{LONGEST_HOURS} hours")));
        assert!(STILL_WORKS.contains(&format!("{IDLE_MINUTES} minutes")));
    }

    #[test]
    fn places_in_the_list_are_read_only_if_they_are_whole() {
        let id = Uuid::new_v4();
        assert!(Place::read(&format!("1.5.{id}")).is_some_and(|place| place.is_dir && place.micros == 5 && place.id == id));
        for wrong in ["", "1", "1.5", "1.x.y", &format!("1.5.{id}.6")] {
            assert!(Place::read(wrong).is_none(), "{wrong}");
        }
    }
}
