use std::{env, net::SocketAddr};

use drive_server::{build_router, run_migrations, AppState, BlobStore};
use sqlx::postgres::PgPoolOptions;
use tokio::{net::TcpListener, signal};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

const DEFAULT_MAX_BLOB_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "drive_server=info,tower_http=info,info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let database_url = env::var("DATABASE_URL").map_err(|_| {
        "DATABASE_URL environment variable must be set (e.g. postgres://drive:drive@127.0.0.1:5432/opsdesk_drive)"
    })?;
    let data_dir = env::var("DATA_DIR").unwrap_or_else(|_| "./data".to_string());
    let bind_addr: SocketAddr = env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8080".to_string())
        .parse()?;
    let api_token = env::var("API_TOKEN").ok().filter(|t| !t.is_empty());
    let max_blob_bytes: u64 = env::var("MAX_BLOB_BYTES")
        .ok()
        .map(|v| v.parse())
        .transpose()?
        .unwrap_or(DEFAULT_MAX_BLOB_BYTES);

    tracing::info!("connecting to PostgreSQL");
    let pool = PgPoolOptions::new()
        .max_connections(16)
        .connect(&database_url)
        .await?;

    tracing::info!("running PostgreSQL migrations");
    run_migrations(&pool).await?;

    let blobs = BlobStore::new(&data_dir, max_blob_bytes);
    blobs.init().await?;

    let state = AppState {
        pool,
        blobs,
        api_token: api_token.clone(),
    };
    let app = build_router(state);

    let listener = TcpListener::bind(bind_addr).await?;
    tracing::info!(
        addr = %bind_addr,
        data_dir = %data_dir,
        max_blob_bytes,
        auth_enabled = api_token.is_some(),
        "drive-server listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    tracing::info!("drive-server shut down cleanly");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = signal::ctrl_c().await {
            tracing::error!(error = %err, "failed to install Ctrl+C signal handler");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match signal::unix::signal(signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => tracing::info!("received SIGINT, starting graceful shutdown"),
        _ = terminate => tracing::info!("received SIGTERM, starting graceful shutdown"),
    }
}
