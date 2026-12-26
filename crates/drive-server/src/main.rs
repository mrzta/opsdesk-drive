use axum::serve::ListenerExt;
use drive_server::{limits::SignInLimiter, live::Live, Access, build_router_with, run_migrations, spawn_gc_worker, AppState, BlobStore, Config};
use sqlx::postgres::PgPoolOptions;
use tokio::{net::TcpListener, signal, sync::watch};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "drive_server=info,tower_http=info,info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    // As a string, because `main` prints errors with `Debug`, which would hide the explanation.
    let cfg = Config::from_env().map_err(|err| err.to_string())?;

    tracing::info!("connecting to PostgreSQL");
    let pool = PgPoolOptions::new()
        .max_connections(16)
        .connect(&cfg.database_url)
        .await?;

    tracing::info!("running PostgreSQL migrations");
    run_migrations(&pool).await?;

    let blobs = BlobStore::new(&cfg.data_dir, cfg.max_blob_bytes);
    blobs.init().await?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let gc_handle = spawn_gc_worker(
        pool.clone(),
        cfg.data_dir.clone(),
        cfg.gc_interval_secs,
        cfg.gc_grace_secs,
        shutdown_rx,
    );

    let state = AppState {
        pool,
        blobs,
        api_token: cfg.api_token.clone(),
    };
    let live = Live::default();
    let app = build_router_with(
        state,
        Access {
            registration_closed: cfg.registration_closed,
            registration_mode: cfg.registration_mode,
            signup_mode: cfg.registration_mode,
            storage_limit_bytes: cfg.storage_limit_bytes,
            limiter: SignInLimiter::new(cfg.trust_proxy),
            people_limiter: drive_server::people::PeopleLimiter::new(),
            live: live.clone(),
        },
    );

    // Without TCP_NODELAY, the end of each response can wait ~40 ms for the client's delayed ACK,
    // which adds up to a severe slowdown when downloading a file chunk by chunk.
    let listener = TcpListener::bind(cfg.bind_addr).await?.tap_io(|stream| {
        if let Err(err) = stream.set_nodelay(true) {
            tracing::debug!(error = %err, "failed to set TCP_NODELAY");
        }
    });
    tracing::info!(
        addr = %cfg.bind_addr,
        data_dir = %cfg.data_dir.display(),
        max_blob_bytes = cfg.max_blob_bytes,
        gc_interval_secs = cfg.gc_interval_secs,
        gc_grace_secs = cfg.gc_grace_secs,
        registration_mode = cfg.registration_mode.as_str(),
        storage_limit_bytes = cfg.storage_limit_bytes,
        "drive-server listening"
    );

    let app = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            live.stop();
        })
        .await?;

    let _ = shutdown_tx.send(true);
    if let Some(handle) = gc_handle {
        let _ = handle.await;
    }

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
