use std::{env, net::SocketAddr};

use drive_server::{build_router, run_migrations, AppState, BlobStore};
use sqlx::postgres::PgPoolOptions;
use tokio::net::TcpListener;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| "drive_server=info,info".into()))
        .with(tracing_subscriber::fmt::layer())
        .init();

    let database_url = env::var("DATABASE_URL")
        .map_err(|_| "DATABASE_URL environment variable must be set (e.g. postgres://drive:drive@localhost:5432/opsdesk_drive)")?;
    let data_dir = env::var("DATA_DIR").unwrap_or_else(|_| "./data".to_string());
    let bind_addr: SocketAddr = env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8080".to_string())
        .parse()?;

    tracing::info!("connecting to PostgreSQL");
    let pool = PgPoolOptions::new()
        .max_connections(16)
        .connect(&database_url)
        .await?;

    tracing::info!("running database migrations");
    run_migrations(&pool).await?;

    let blobs = BlobStore::new(&data_dir);
    blobs.init().await?;

    let state = AppState { pool, blobs };
    let app = build_router(state);

    let listener = TcpListener::bind(bind_addr).await?;
    tracing::info!(addr = %bind_addr, data_dir = %data_dir, "drive-server listening");

    axum::serve(listener, app).await?;
    Ok(())
}
