use std::path::Path;

use axum::serve::ListenerExt;
use drive_server::{
    admin_login, backup, build_server_with, commands, copies, limits::SignInLimiter, live::Live, lost::notice_lost_connections, machine, note_update, run_migrations,
    settle_data_folder, store, tables::PATIENCE, Access, AppState, BlobStore, Config, People, Tables,
};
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

    // Before there are settings, as it helps to decide where the database goes.
    if std::env::args().nth(1).as_deref() == Some("test-machine") {
        return test_machine(std::env::args().nth(2));
    }

    // As a string, because `main` prints errors with `Debug`, which would hide the explanation.
    let cfg = Config::from_env().map_err(|err| err.to_string())?;

    if std::env::args().nth(1).as_deref() == Some("healthy") {
        std::process::exit(i32::from(!commands::is_healthy(cfg.bind_addr).await));
    }

    // The installer tries a bucket with it, before there is a database.
    if std::env::args().nth(1).as_deref() == Some("backup-prepare") {
        let place = backup_place(&cfg)?.ok_or(NO_PLACE)?;
        backup::prepare(&place).await.map_err(|err| err.to_string())?;
        println!("Backups go to {place}.");
        return Ok(());
    }

    tracing::info!("connecting to PostgreSQL");
    let place = copies::connect_options(&cfg.database_url)?;
    tokio::spawn(notice_lost_connections(place.get_port()));
    let pool = PgPoolOptions::new()
        // For the admin's drive and for the server itself. The others share some of their own.
        .max_connections(machine::connections())
        .acquire_timeout(PATIENCE)
        .connect_with(place)
        .await?;
    let pool = Tables::from(pool);

    if let Some(command) = std::env::args().nth(1) {
        return run_command(&command, &pool, &cfg).await;
    }

    tracing::info!("running PostgreSQL migrations");
    run_migrations(&pool).await?;

    let backups = backup_place(&cfg)?;
    let folder = BlobStore::new(&cfg.data_dir, cfg.max_blob_bytes).with_backups(backups.clone());
    let blobs = store::open(&pool, folder, cfg.s3.clone()).await.map_err(|err| err.to_string())?;
    blobs.init().await?;

    // Before anybody can upload something, which would make a new database look like an old one.
    settle_data_folder(&pool, &blobs).await;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    // Starting again is all it takes to use the other place. Without the settings for it, that would not work.
    let moved_away = {
        let (pool, blobs, ready) = (pool.clone(), blobs.clone(), cfg.s3.is_some());
        async move {
            if !ready {
                std::future::pending::<()>().await;
            }
            store::moved_away(pool, &blobs).await;
        }
    };
    let state = AppState {
        pool: pool.clone(),
        blobs: blobs.clone(),
        api_token: cfg.api_token.clone(),
    };
    let live = Live::default();
    let access = Access {
        needs_admin_login: true,
        limiter: SignInLimiter::new(cfg.trust_proxy),
        live: live.clone(),
    };
    let people = People::open(state, access).await?;
    let (duty, duty_handle) = people.seek_duty(copies::LOOK_EVERY, shutdown_rx.clone());
    let backup_handle = backups.map(|place| {
        backup::spawn_backup_worker(
            pool,
            blobs,
            place,
            BACKUP_EVERY,
            cfg.backup_keep_days,
            duty.clone(),
            shutdown_rx.clone(),
        )
    });
    let people_handle = people.spawn_workers(
        cfg.gc_interval_secs,
        cfg.gc_grace_secs,
        cfg.unfinished_upload_hours,
        duty,
        shutdown_rx,
    );
    let app = build_server_with(people.clone(), cfg.web_interface);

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
        "drive-server listening"
    );

    let app = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                () = shutdown_signal() => {}
                () = moved_away => tracing::info!("the files are in another place now, stopping to be started again"),
            }
            live.stop();
            people.stop();
        })
        .await?;

    let _ = shutdown_tx.send(true);
    for handle in [Some(duty_handle), backup_handle, Some(people_handle)].into_iter().flatten() {
        let _ = handle.await;
    }

    tracing::info!("drive-server shut down cleanly");
    Ok(())
}

const NO_PLACE: &str = "Neither BACKUP_DIR nor BACKUP_S3_BUCKET is set.";

/// A folder on another disk, or a bucket somewhere else. None without either.
fn backup_place(cfg: &Config) -> Result<Option<backup::Place>, String> {
    match (&cfg.backup_dir, &cfg.backup_s3) {
        (Some(dir), _) => Ok(Some(dir.into())),
        (None, Some(bucket)) => backup::Place::in_bucket(bucket.clone()).map(Some).map_err(|err| err.to_string()),
        (None, None) => Ok(None),
    }
}

/// A little under a day, so that it does not get later every day.
const BACKUP_EVERY: std::time::Duration = std::time::Duration::from_secs(23 * 60 * 60 + 45 * 60);

/// `drive-server new-admin-login`, which prints a starting password for the first sign-in,
/// `drive-server in-use`, which says whether anybody uses this server,
/// `drive-server move-to-s3`, which moves the files out of the data folder,
/// `drive-server has-photo-model`, which says whether the files for the photo search are there,
/// `drive-server add-photo-model DIR`, which puts them into S3 storage,
/// `drive-server get-photo-model`, which downloads them for that first,
/// `drive-server update-failed WHY | update-worked`, for the owner to be told, or
/// `drive-server backup-prepare | backup | backup-check [NAME] | restore [NAME]`
async fn run_command(
    command: &str,
    pool: &Tables,
    cfg: &Config,
) -> Result<(), Box<dyn std::error::Error>> {
    if command == "new-admin-login" {
        run_migrations(pool).await?;
        // On the last line, for install.sh.
        match admin_login::make(pool).await? {
            Some(password) => println!("{password}"),
            None => println!("This server has its account already."),
        }
        return Ok(());
    }
    if command == "in-use" {
        // Also before the first start, which makes the tables.
        run_migrations(pool).await?;
        println!("{}", if backup::in_use(&mut *pool.acquire().await?).await? { "yes" } else { "no" });
        return Ok(());
    }
    let name = std::env::args().nth(2);
    if command == "update-failed" || command == "update-worked" {
        let failure = name.as_deref().unwrap_or_default();
        return Ok(note_update(pool, (command == "update-failed").then_some(failure)).await?);
    }
    let folder = BlobStore::new(&cfg.data_dir, cfg.max_blob_bytes);
    if command == "move-to-s3" {
        return move_to_s3(pool, &folder, cfg).await;
    }
    let store = async || {
        // A backup is also put back before the first start, which makes the tables.
        run_migrations(pool).await.map_err(|err| err.to_string())?;
        store::open(pool, folder.clone(), cfg.s3.clone()).await.map_err(|err| err.to_string())
    };
    if command == "has-photo-model" {
        println!("{}", if store::has_photo_model(&store().await?).await? { "yes" } else { "no" });
        return Ok(());
    }
    if command == "add-photo-model" {
        let from = name.ok_or("Which folder are the files in?")?;
        store::add_photo_model(&store().await?, from.as_ref()).await.map_err(|err| err.to_string())?;
        println!("The apps can find photos by what they show.");
        return Ok(());
    }
    if command == "get-photo-model" {
        let new = commands::get_photo_model(&store().await?).await.map_err(|err| err.to_string())?;
        println!("{}", if new { "The apps can find photos by what they show." } else { "The files are there already." });
        return Ok(());
    }
    let place = backup_place(cfg)?.ok_or(NO_PLACE)?;
    let checked = match command {
        "backup" => {
            let made = backup::make_all(pool, &store().await?, &place, cfg.backup_keep_days)
                .await
                .map_err(|err| err.to_string())?;
            println!("Backup {} made: {} new file pieces.", made.name, made.copied);
            backup::check_all(pool, &place).await
        }
        "backup-check" if name.is_none() => backup::check_all(pool, &place).await,
        "backup-check" => backup::check(&place, name.as_deref()).await,
        "restore" => backup::restore_all(pool, &store().await?, &place, name.as_deref()).await,
        _ => return Err(format!("Unknown command {command}.").into()),
    }
    .map_err(|err| err.to_string())?;
    println!(
        "Backup {}: {} rows and {} file pieces.",
        checked.name, checked.rows, checked.blobs
    );
    if checked.missing > 0 {
        println!("{} file pieces were already missing on the server.", checked.missing);
    }
    if checked.damaged > 0 {
        return Err(format!("{} file pieces are missing in the backup.", checked.damaged).into());
    }
    println!("{}", if command == "restore" { "Everything is back." } else { "It is complete." });
    Ok(())
}

/// `drive-server test-machine [DIR]`: what this machine, and the disk that `DIR` is on, are good at.
fn test_machine(dir: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    let tested = machine::try_out_this_one(dir.as_deref().map(Path::new));
    println!("{}", serde_json::to_string(&tested)?);
    Ok(())
}

async fn move_to_s3(pool: &Tables, folder: &BlobStore, cfg: &Config) -> Result<(), Box<dyn std::error::Error>> {
    let settings = cfg.s3.clone().ok_or("S3_BUCKET is not set.")?;
    // The server that is running has to know that the files may go away.
    let ready: bool =
        sqlx::query_scalar("SELECT to_regclass('public.piece_store') IS NOT NULL").fetch_one(pool).await?;
    if !ready {
        return Err("Start this version of the server once before moving the files.".into());
    }
    let moved = store::move_to_s3(pool, folder, settings, |text| println!("{text}"))
        .await
        .map_err(|err| err.to_string())?;
    println!("{} file pieces were copied, read back and compared.", moved.pieces);
    if moved.missing > 0 {
        println!("{} file pieces were already missing in the folder.", moved.missing);
    }
    println!("The server uses S3 storage from now on. The folder is as it was, and not used any more.");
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
