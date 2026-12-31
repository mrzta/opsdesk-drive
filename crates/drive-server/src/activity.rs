//! Newest-first, paged listing of the change journal. Metadata stays sealed; clients decrypt the
//! names they show.

use std::collections::HashMap;

use axum::{
    extract::{Query, State},
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{error::AppError, routes::AppState, tables::Tables};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/activity", get(list_activity))
}

#[derive(Deserialize)]
struct ActivityQuery {
    limit: Option<i64>,
    before_seq: Option<i64>,
}

#[derive(Debug, Serialize)]
struct ActivitySnapshot {
    parent_id: Option<Uuid>,
    is_dir: bool,
    version: i64,
    encrypted_meta_b64: String,
}

#[derive(Debug, Serialize)]
struct ActivityEvent {
    seq_id: i64,
    node_id: Uuid,
    action: String,
    created_at: i64,
    snapshot: Option<ActivitySnapshot>,
    previous_action: Option<String>,
    previous_snapshot: Option<ActivitySnapshot>,
}

#[derive(Debug, Serialize)]
struct ActivityResponse {
    events: Vec<ActivityEvent>,
    next_before_seq: Option<i64>,
    has_more: bool,
}

#[derive(FromRow)]
struct EventRow {
    seq_id: i64,
    node_id: Uuid,
    action: String,
    created_at: DateTime<Utc>,
    previous_action: Option<String>,
    previous_created_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct NodeStateRow {
    id: Uuid,
    parent_id: Option<Uuid>,
    is_dir: bool,
    encrypted_meta: Vec<u8>,
    version: i64,
    purged_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct VersionRow {
    node_id: Uuid,
    version: i64,
    parent_id: Option<Uuid>,
    encrypted_meta: Vec<u8>,
    created_at: DateTime<Utc>,
    replaced_at: DateTime<Utc>,
}

fn page_limit(requested: Option<i64>) -> i64 {
    requested.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

/// The node's details as they were around `at`. Kept versions of files give their old name and
/// folder; folders have no kept versions, so their newest sealed details are used.
fn snapshot_at(
    node: &NodeStateRow,
    versions: &[VersionRow],
    at: DateTime<Utc>,
) -> Option<ActivitySnapshot> {
    if node.purged_at.is_some() || node.encrypted_meta.is_empty() {
        return None;
    }
    if !node.is_dir
        && let Some(version) = versions
            .iter()
            .find(|version| version.created_at <= at && at < version.replaced_at)
    {
        return Some(ActivitySnapshot {
            parent_id: version.parent_id,
            is_dir: false,
            version: version.version,
            encrypted_meta_b64: B64_STANDARD.encode(&version.encrypted_meta),
        });
    }
    Some(ActivitySnapshot {
        parent_id: node.parent_id,
        is_dir: node.is_dir,
        version: node.version,
        encrypted_meta_b64: B64_STANDARD.encode(&node.encrypted_meta),
    })
}

async fn load_nodes(
    pool: &Tables,
    ids: &[Uuid],
) -> Result<(HashMap<Uuid, NodeStateRow>, HashMap<Uuid, Vec<VersionRow>>), sqlx::Error> {
    let nodes: Vec<NodeStateRow> = sqlx::query_as(
        r#"
        SELECT id, parent_id, is_dir, encrypted_meta, version, purged_at
        FROM nodes
        WHERE id = ANY($1)
        "#,
    )
    .bind(ids)
    .fetch_all(pool)
    .await?;

    let versions: Vec<VersionRow> = sqlx::query_as(
        r#"
        SELECT node_id, version, parent_id, encrypted_meta, created_at, replaced_at
        FROM node_versions
        WHERE node_id = ANY($1)
        ORDER BY node_id, version
        "#,
    )
    .bind(ids)
    .fetch_all(pool)
    .await?;

    let mut versions_by_node: HashMap<Uuid, Vec<VersionRow>> = HashMap::new();
    for version in versions {
        versions_by_node
            .entry(version.node_id)
            .or_default()
            .push(version);
    }
    let nodes_by_id = nodes.into_iter().map(|node| (node.id, node)).collect();
    Ok((nodes_by_id, versions_by_node))
}

/// A page of events, each with the one before it of the same node.
const PAGE_SQL: &str = r#"
        SELECT e.seq_id, e.node_id, e.action, e.created_at,
               p.action AS previous_action, p.created_at AS previous_created_at
        FROM (
            SELECT seq_id, node_id, action, created_at
            FROM sync_events
            WHERE seq_id < COALESCE($1, 9223372036854775807)
            ORDER BY seq_id DESC
            LIMIT $2
        ) AS e
        LEFT JOIN LATERAL (
            SELECT action, created_at
            FROM sync_events
            WHERE node_id = e.node_id AND seq_id < e.seq_id
            ORDER BY seq_id DESC
            LIMIT 1
        ) AS p ON TRUE
        ORDER BY e.seq_id DESC
"#;

/// `GET /api/v1/activity?limit=<n>&before_seq=<seq_id>` — newest first, with a cursor for older
/// events. Each event carries the sealed node details from around that change so the client can
/// show a name without the server reading it.
async fn list_activity(
    State(state): State<AppState>,
    Query(query): Query<ActivityQuery>,
) -> Result<Json<ActivityResponse>, AppError> {
    let before_seq = match query.before_seq {
        Some(seq) if seq < 1 => {
            return Err(AppError::BadRequest(
                "before_seq must be positive".to_string(),
            ));
        }
        seq => seq,
    };
    let limit = page_limit(query.limit);

    let mut rows: Vec<EventRow> = sqlx::query_as(
        PAGE_SQL,
    )
    .bind(before_seq)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await?;

    let has_more = rows.len() as i64 > limit;
    if has_more {
        rows.truncate(limit as usize);
    }
    let next_before_seq = if has_more {
        rows.last().map(|row| row.seq_id)
    } else {
        None
    };

    let mut ids: Vec<Uuid> = rows.iter().map(|row| row.node_id).collect();
    ids.sort_unstable();
    ids.dedup();
    let (nodes, versions) = if ids.is_empty() {
        (HashMap::new(), HashMap::new())
    } else {
        load_nodes(&state.pool, &ids).await?
    };

    let events = rows
        .into_iter()
        .map(|row| {
            let node = nodes.get(&row.node_id);
            let node_versions = versions
                .get(&row.node_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let snapshot = node.and_then(|node| snapshot_at(node, node_versions, row.created_at));
            let previous_snapshot = match (node, row.previous_created_at) {
                (Some(node), Some(at)) => snapshot_at(node, node_versions, at),
                _ => None,
            };
            ActivityEvent {
                seq_id: row.seq_id,
                node_id: row.node_id,
                action: row.action,
                created_at: row.created_at.timestamp(),
                snapshot,
                previous_action: row.previous_action,
                previous_snapshot,
            }
        })
        .collect();

    Ok(Json(ActivityResponse {
        events,
        next_before_seq,
        has_more,
    }))
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;

    use axum::{
        body::Body,
        http::{Method, Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    fn time(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(seconds, 0).unwrap()
    }

    #[test]
    fn limits_have_a_default_and_a_ceiling() {
        assert_eq!(page_limit(None), DEFAULT_LIMIT);
        assert_eq!(page_limit(Some(0)), 1);
        assert_eq!(page_limit(Some(-4)), 1);
        assert_eq!(page_limit(Some(12)), 12);
        assert_eq!(page_limit(Some(10_000)), MAX_LIMIT);
    }

    #[test]
    fn snapshot_uses_the_version_that_was_current_then() {
        let node = NodeStateRow {
            id: Uuid::new_v4(),
            parent_id: Some(Uuid::new_v4()),
            is_dir: false,
            encrypted_meta: b"current".to_vec(),
            version: 2,
            purged_at: None,
        };
        let old_parent = Some(Uuid::new_v4());
        let versions = vec![VersionRow {
            node_id: node.id,
            version: 1,
            parent_id: old_parent,
            encrypted_meta: b"older".to_vec(),
            created_at: time(100),
            replaced_at: time(200),
        }];

        let before = snapshot_at(&node, &versions, time(150)).unwrap();
        assert_eq!((before.version, before.parent_id), (1, old_parent));
        assert_eq!(before.encrypted_meta_b64, B64_STANDARD.encode(b"older"));
        let after = snapshot_at(&node, &versions, time(200)).unwrap();
        assert_eq!(after.version, 2);
        assert_eq!(after.encrypted_meta_b64, B64_STANDARD.encode(b"current"));

        let purged = NodeStateRow {
            purged_at: Some(time(300)),
            encrypted_meta: Vec::new(),
            ..node
        };
        assert!(snapshot_at(&purged, &versions, time(150)).is_none());
    }

    #[tokio::test]
    async fn activity_requires_a_token_before_touching_the_database() {
        let app = crate::build_router(AppState {
            pool: PgPool::connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").unwrap().into(),
            blobs: crate::BlobStore::new(
                std::env::temp_dir().join(format!("opsdesk-activity-{}", Uuid::new_v4())),
                1024,
            ),
            api_token: "test-token".to_string(),
        });
        let resp = app
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/activity")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    struct TempDir(std::path::PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn get_activity(app: &Router, uri: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header("authorization", "Bearer test-token")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn lists_newest_first_with_paging_and_previous_snapshots(pool: PgPool) {
        let pool = Tables::from(pool);
        let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-activity-{}", Uuid::new_v4())));
        let blobs = crate::BlobStore::new(&dir.0, 1024);
        blobs.init().await.unwrap();
        let app = crate::build_router(AppState {
            pool: pool.clone(),
            blobs,
            api_token: "test-token".to_string(),
        });

        let node_id = Uuid::new_v4();
        let old_parent = Uuid::new_v4();
        let (t1, t2, t3) = (time(1_700_000_000), time(1_700_000_100), time(1_700_000_200));
        sqlx::query(
            r#"
            INSERT INTO nodes (id, parent_id, is_dir, encrypted_meta, version, updated_at, deleted_at)
            VALUES ($1, NULL, FALSE, $2, 2, $3, $4)
            "#,
        )
        .bind(node_id)
        .bind(b"newer".to_vec())
        .bind(t3)
        .bind(t3)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO node_versions
                (node_id, version, parent_id, encrypted_meta, created_at, replaced_at)
            VALUES ($1, 1, $2, $3, $4, $5)
            "#,
        )
        .bind(node_id)
        .bind(old_parent)
        .bind(b"older".to_vec())
        .bind(t1)
        .bind(t2)
        .execute(&pool)
        .await
        .unwrap();
        for (seq, action, at) in [(1, "UPSERT", t1), (2, "UPSERT", t2), (3, "DELETE", t3)] {
            sqlx::query(
                "INSERT INTO sync_events (seq_id, node_id, action, created_at) VALUES ($1, $2, $3, $4)",
            )
            .bind(seq)
            .bind(node_id)
            .bind(action)
            .bind(at)
            .execute(&pool)
            .await
            .unwrap();
        }

        let (status, first) = get_activity(&app, "/api/v1/activity?limit=2").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(first["has_more"], json!(true));
        assert_eq!(first["next_before_seq"], json!(2));
        let events = first["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["seq_id"], json!(3));
        assert_eq!(events[0]["action"], json!("DELETE"));
        assert_eq!(events[0]["snapshot"]["encrypted_meta_b64"], json!(B64_STANDARD.encode(b"newer")));
        assert_eq!(events[0]["previous_action"], json!("UPSERT"));
        assert_eq!(events[1]["seq_id"], json!(2));
        assert_eq!(events[1]["snapshot"]["version"], json!(2));
        assert_eq!(events[1]["previous_snapshot"]["version"], json!(1));
        assert_eq!(events[1]["previous_snapshot"]["parent_id"], json!(old_parent));
        assert_eq!(events[1]["previous_snapshot"]["encrypted_meta_b64"], json!(B64_STANDARD.encode(b"older")));

        let (status, second) = get_activity(&app, "/api/v1/activity?limit=2&before_seq=2").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(second["has_more"], json!(false));
        assert_eq!(second["next_before_seq"], Value::Null);
        let events = second["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["seq_id"], json!(1));
        assert_eq!(events[0]["snapshot"]["version"], json!(1));
        assert_eq!(events[0]["snapshot"]["parent_id"], json!(old_parent));
        assert_eq!(events[0]["snapshot"]["encrypted_meta_b64"], json!(B64_STANDARD.encode(b"older")));
        assert_eq!(events[0]["previous_action"], Value::Null);
        assert_eq!(events[0]["previous_snapshot"], Value::Null);

        let (status, _) = get_activity(&app, "/api/v1/activity?before_seq=0").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn purged_nodes_have_no_snapshot(pool: PgPool) {
        let pool = Tables::from(pool);
        let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-activity-{}", Uuid::new_v4())));
        let blobs = crate::BlobStore::new(&dir.0, 1024);
        blobs.init().await.unwrap();
        let app = crate::build_router(AppState {
            pool: pool.clone(),
            blobs,
            api_token: "test-token".to_string(),
        });

        let node_id = Uuid::new_v4();
        let at = time(1_700_000_000);
        sqlx::query(
            r#"
            INSERT INTO nodes (id, parent_id, is_dir, encrypted_meta, version, updated_at, deleted_at, purged_at)
            VALUES ($1, NULL, FALSE, ''::bytea, 1, $2, $2, $2)
            "#,
        )
        .bind(node_id)
        .bind(at)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sync_events (seq_id, node_id, action, created_at) VALUES (1, $1, 'DELETE', $2)",
        )
        .bind(node_id)
        .bind(at)
        .execute(&pool)
        .await
        .unwrap();

        let (status, body) = get_activity(&app, "/api/v1/activity").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["events"][0]["snapshot"], Value::Null);
        assert_eq!(body["events"][0]["previous_snapshot"], Value::Null);
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn a_page_does_not_read_the_whole_history(pool: PgPool) {
        let pool = Tables::from(pool);
        for sql in [
            "INSERT INTO nodes (id, is_dir, encrypted_meta) \
             SELECT gen_random_uuid(), TRUE, 'x' FROM generate_series(1, 300)",
            "INSERT INTO sync_events (node_id, action) \
             SELECT n.id, CASE WHEN g % 3 = 0 THEN 'DELETE' ELSE 'UPSERT' END \
             FROM generate_series(1, 100) g CROSS JOIN nodes n",
            "ANALYZE",
        ] {
            sqlx::raw_sql(sql).execute(&pool).await.unwrap();
        }
        type Row = (i64, Option<String>);
        let expected: Vec<Row> = sqlx::query_as(
            "SELECT seq_id, previous FROM (SELECT seq_id, LAG(action) OVER \
             (PARTITION BY node_id ORDER BY seq_id) AS previous FROM sync_events) AS e \
             WHERE seq_id < 20000 ORDER BY seq_id DESC LIMIT 50",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let page: Vec<EventRow> =
            sqlx::query_as(PAGE_SQL).bind(20000_i64).bind(50_i64).fetch_all(&pool).await.unwrap();
        let page: Vec<Row> =
            page.into_iter().map(|row| (row.seq_id, row.previous_action)).collect();
        assert_eq!(page, expected);

        let explain = format!("EXPLAIN {}", PAGE_SQL.replace("$1", "20000").replace("$2", "50"));
        let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(explain))
            .fetch_all(&pool)
            .await
            .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains("idx_sync_events_node_seq"), "{plan}");
        assert!(!plan.contains("Seq Scan"), "{plan}");
    }
}
