//! Share links and file requests: creating, copying, collecting and turning them off.

use std::{
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use drive_ffi::{
    DriveClient, DriveError, FileRequestSummary, NodeSummary, ShareSummary,
};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{
    errors::plain,
    platform, App, FileRequestRow, ShareLinkRow, Sharing,
};

type Client = Arc<Mutex<Option<Arc<DriveClient>>>>;
type Nodes = Arc<Mutex<Vec<NodeSummary>>>;

const SECS_PER_DAY: i64 = 86_400;
const MB: u64 = 1024 * 1024;
const MAX_REQUEST_MB: u64 = 1_048_576;
const MAX_REQUEST_FILES: u32 = 10_000;

static CTX: OnceLock<Arc<Ctx>> = OnceLock::new();

#[derive(Default)]
struct Inner {
    target: Option<NodeSummary>,
    urls: HashMap<String, String>,
    shares: Vec<ShareSummary>,
    requests: Vec<FileRequestSummary>,
    /// Requests turned off in this run that still have files waiting to be collected.
    retired: Vec<FileRequestSummary>,
}

struct Ctx {
    app: slint::Weak<App>,
    client: Client,
    nodes: Nodes,
    inner: Mutex<Inner>,
    jobs: Mutex<mpsc::Sender<(u64, Job)>>,
    busy: AtomicBool,
    epoch: AtomicU64,
}

#[derive(Clone, Copy)]
enum LinkKind {
    Share,
    Request,
}

struct CreatedLink {
    kind: LinkKind,
    id: String,
    url: String,
}

enum Job {
    Refresh {
        drive: Arc<DriveClient>,
    },
    CreateShare {
        drive: Arc<DriveClient>,
        node_id: String,
        is_dir: bool,
        password: Option<String>,
        expires_at: Option<i64>,
    },
    CreateRequest {
        drive: Arc<DriveClient>,
        folder_id: String,
        max_file_bytes: u64,
        max_files: u32,
        expires_at: Option<i64>,
    },
    RevokeShare {
        drive: Arc<DriveClient>,
        share_id: String,
    },
    DisableRequest {
        drive: Arc<DriveClient>,
        request_id: String,
    },
    CollectRequest {
        drive: Arc<DriveClient>,
        request_id: String,
    },
}

#[derive(Default)]
struct Reply {
    shares: Option<Vec<ShareSummary>>,
    requests: Option<Vec<FileRequestSummary>>,
    message: String,
    created: Option<CreatedLink>,
    disabled: Option<String>,
    collected: Option<String>,
    refresh_drive: bool,
    expired: bool,
}

pub(crate) fn install(app: &App, client: Client, nodes: Nodes) {
    let (jobs, queue) = mpsc::channel::<(u64, Job)>();
    let ctx = Arc::new(Ctx {
        app: app.as_weak(),
        client,
        nodes,
        inner: Mutex::new(Inner::default()),
        jobs: Mutex::new(jobs),
        busy: AtomicBool::new(false),
        epoch: AtomicU64::new(0),
    });
    let _ = CTX.set(ctx.clone());

    let worker = ctx.clone();
    std::thread::spawn(move || {
        for (epoch, job) in queue {
            let reply = catch_unwind(AssertUnwindSafe(|| run_job(job))).unwrap_or_else(|_| Reply {
                message: "Something went wrong. Please try again.".into(),
                ..Reply::default()
            });
            let context = worker.clone();
            let _ = worker.app.upgrade_in_event_loop(move |app| {
                if context.epoch.load(Ordering::SeqCst) != epoch {
                    return;
                }
                context.busy.store(false, Ordering::SeqCst);
                apply_reply(&context, &app, reply);
            });
        }
    });

    let ui = app.global::<Sharing>();

    let c = ctx.clone();
    ui.on_opened(move || {
        if let Some(app) = c.app.upgrade() {
            open_settings(&c, &app);
        }
    });

    let c = ctx.clone();
    ui.on_refresh(move || {
        if let Some(app) = c.app.upgrade() {
            start_refresh(&c, &app);
        }
    });

    let c = ctx.clone();
    ui.on_close(move || {
        if let Some(app) = c.app.upgrade() {
            close_panel(&c, &app);
        }
    });

    let c = ctx.clone();
    ui.on_create_share(move || {
        if let Some(app) = c.app.upgrade() {
            create_share(&c, &app);
        }
    });

    let c = ctx.clone();
    ui.on_create_request(move || {
        if let Some(app) = c.app.upgrade() {
            create_request(&c, &app);
        }
    });

    let c = ctx.clone();
    ui.on_turn_off_share(move |share_id| {
        let Some(app) = c.app.upgrade() else { return };
        let Some(drive) = current_drive(&c) else {
            app.global::<Sharing>().set_message("Please sign in again.".into());
            return;
        };
        begin(
            &c,
            &app,
            Job::RevokeShare { drive, share_id: share_id.to_string() },
            "Turning off share link…",
        );
    });

    let c = ctx.clone();
    ui.on_turn_off_request(move |request_id| {
        let Some(app) = c.app.upgrade() else { return };
        let Some(drive) = current_drive(&c) else {
            app.global::<Sharing>().set_message("Please sign in again.".into());
            return;
        };
        begin(
            &c,
            &app,
            Job::DisableRequest { drive, request_id: request_id.to_string() },
            "Turning off file request…",
        );
    });

    let c = ctx.clone();
    ui.on_collect_request(move |request_id| {
        let Some(app) = c.app.upgrade() else { return };
        let Some(drive) = current_drive(&c) else {
            app.global::<Sharing>().set_message("Please sign in again.".into());
            return;
        };
        begin(
            &c,
            &app,
            Job::CollectRequest { drive, request_id: request_id.to_string() },
            "Collecting files…",
        );
    });

    let weak = app.as_weak();
    ui.on_copy_link(move |link| {
        if link.is_empty() {
            return;
        }
        let link = link.to_string();
        let weak = weak.clone();
        std::thread::spawn(move || {
            let result = match platform::call("copyText", &link) {
                Ok(answer) if answer.is_empty() => Ok(()),
                _ => Err(()),
            };
            let _ = weak.upgrade_in_event_loop(move |app| {
                let ui = app.global::<Sharing>();
                match result {
                    Ok(()) => ui.set_message("Link copied.".into()),
                    Err(()) => ui.set_message("Couldn't copy the link.".into()),
                }
            });
        });
    });

    let weak = app.as_weak();
    ui.on_share_link(move |link| {
        if link.is_empty() {
            return;
        }
        let link = link.to_string();
        let weak = weak.clone();
        std::thread::spawn(move || {
            let result = platform::share_link(&link);
            if let Err(problem) = result {
                let _ = weak.upgrade_in_event_loop(move |app| {
                    app.global::<Sharing>().set_message(problem.into());
                });
            }
        });
    });
}

pub(crate) fn open_for(app: &App, id: &str) {
    let Some(ctx) = CTX.get().cloned() else { return };
    let node = ctx.nodes.lock().unwrap().iter().find(|n| n.node_id == id).cloned();
    let Some(node) = node else {
        ctx.inner.lock().unwrap().target = None;
        let ui = app.global::<Sharing>();
        ui.set_visible(true);
        ui.set_has_target(false);
        ui.set_target_name("".into());
        ui.set_target_is_folder(false);
        ui.set_share_password("".into());
        ui.set_share_expiry("".into());
        ui.set_request_expiry("".into());
        ui.set_link_label("".into());
        ui.set_link_url("".into());
        ui.set_message("That item is no longer there. Refresh Files and try again.".into());
        return;
    };
    ctx.inner.lock().unwrap().target = Some(node.clone());
    let is_dir = node.is_dir;
    let ui = app.global::<Sharing>();
    ui.set_visible(true);
    ui.set_has_target(true);
    ui.set_target_name(node.name.into());
    ui.set_target_is_folder(is_dir);
    ui.set_share_password("".into());
    ui.set_share_expiry("".into());
    ui.set_request_size_mb("100".into());
    ui.set_request_max_files("10".into());
    ui.set_request_expiry("".into());
    ui.set_link_label("".into());
    ui.set_link_url("".into());
    ui.set_message("".into());
    let Some(drive) = current_drive(&ctx) else {
        ui.set_message("Please sign in again.".into());
        return;
    };
    begin(&ctx, app, Job::Refresh { drive }, "Loading links…");
}

pub(crate) fn close(app: &App) {
    let Some(ctx) = CTX.get() else {
        app.global::<Sharing>().set_visible(false);
        return;
    };
    close_panel(ctx, app);
}

fn close_panel(ctx: &Ctx, app: &App) {
    let ui = app.global::<Sharing>();
    if ctx.busy.load(Ordering::SeqCst) {
        ui.set_message("Please wait for this to finish.".into());
        return;
    }
    ctx.inner.lock().unwrap().target = None;
    ui.set_visible(false);
    ui.set_has_target(false);
    ui.set_target_name("".into());
    ui.set_target_is_folder(false);
    ui.set_share_password("".into());
    ui.set_share_expiry("".into());
    ui.set_request_size_mb("100".into());
    ui.set_request_max_files("10".into());
    ui.set_request_expiry("".into());
    ui.set_link_label("".into());
    ui.set_link_url("".into());
    ui.set_busy(false);
    ui.set_message("".into());
    ui.set_links(ModelRc::new(VecModel::from(Vec::<ShareLinkRow>::new())));
    ui.set_requests(ModelRc::new(VecModel::from(Vec::<FileRequestRow>::new())));
}

/// Clear everything held for the signed-out account, including cached link URLs.
pub(crate) fn sign_out(app: &App) {
    let ui = app.global::<Sharing>();
    if let Some(ctx) = CTX.get() {
        ctx.epoch.fetch_add(1, Ordering::SeqCst);
        ctx.busy.store(false, Ordering::SeqCst);
        *ctx.inner.lock().unwrap() = Inner::default();
    }
    ui.set_visible(false);
    ui.set_has_target(false);
    ui.set_target_name("".into());
    ui.set_target_is_folder(false);
    ui.set_share_password("".into());
    ui.set_share_expiry("".into());
    ui.set_request_size_mb("100".into());
    ui.set_request_max_files("10".into());
    ui.set_request_expiry("".into());
    ui.set_link_label("".into());
    ui.set_link_url("".into());
    ui.set_busy(false);
    ui.set_message("".into());
    ui.set_links(ModelRc::new(VecModel::from(Vec::<ShareLinkRow>::new())));
    ui.set_requests(ModelRc::new(VecModel::from(Vec::<FileRequestRow>::new())));
}

fn open_settings(ctx: &Ctx, app: &App) {
    ctx.inner.lock().unwrap().target = None;
    let ui = app.global::<Sharing>();
    ui.set_visible(true);
    ui.set_has_target(false);
    ui.set_target_name("".into());
    ui.set_target_is_folder(false);
    ui.set_share_password("".into());
    ui.set_share_expiry("".into());
    ui.set_request_size_mb("100".into());
    ui.set_request_max_files("10".into());
    ui.set_request_expiry("".into());
    ui.set_link_label("".into());
    ui.set_link_url("".into());
    ui.set_message("".into());
    let Some(drive) = current_drive(ctx) else {
        ui.set_message("Please sign in again.".into());
        return;
    };
    begin(ctx, app, Job::Refresh { drive }, "Loading links…");
}

fn start_refresh(ctx: &Ctx, app: &App) {
    let Some(drive) = current_drive(ctx) else {
        app.global::<Sharing>().set_message("Please sign in again.".into());
        return;
    };
    begin(ctx, app, Job::Refresh { drive }, "Loading links…");
}

fn create_share(ctx: &Ctx, app: &App) {
    let ui = app.global::<Sharing>();
    let target = ctx.inner.lock().unwrap().target.clone();
    let Some(target) = target else {
        ui.set_message("Open Files and choose Share on a file or folder first.".into());
        return;
    };
    let expires_at = match parse_end_date(ui.get_share_expiry().as_ref(), unix_now()) {
        Ok(value) => value,
        Err(problem) => {
            ui.set_message(problem.into());
            return;
        }
    };
    let password = ui.get_share_password().to_string();
    let password = if password.is_empty() { None } else { Some(password) };
    let Some(drive) = current_drive(ctx) else {
        ui.set_message("Please sign in again.".into());
        return;
    };
    begin(
        ctx,
        app,
        Job::CreateShare {
            drive,
            node_id: target.node_id,
            is_dir: target.is_dir,
            password,
            expires_at,
        },
        "Creating share link…",
    );
}

fn create_request(ctx: &Ctx, app: &App) {
    let ui = app.global::<Sharing>();
    let target = ctx.inner.lock().unwrap().target.clone();
    let Some(target) = target else {
        ui.set_message("Open Files and choose Share on a folder first.".into());
        return;
    };
    if !target.is_dir {
        ui.set_message("File requests can only be sent to a folder.".into());
        return;
    }
    let max_file_bytes = match parse_max_file_bytes(ui.get_request_size_mb().as_ref()) {
        Ok(value) => value,
        Err(problem) => {
            ui.set_message(problem.into());
            return;
        }
    };
    let max_files = match parse_max_files(ui.get_request_max_files().as_ref()) {
        Ok(value) => value,
        Err(problem) => {
            ui.set_message(problem.into());
            return;
        }
    };
    let expires_at = match parse_end_date(ui.get_request_expiry().as_ref(), unix_now()) {
        Ok(value) => value,
        Err(problem) => {
            ui.set_message(problem.into());
            return;
        }
    };
    let Some(drive) = current_drive(ctx) else {
        ui.set_message("Please sign in again.".into());
        return;
    };
    begin(
        ctx,
        app,
        Job::CreateRequest {
            drive,
            folder_id: target.node_id,
            max_file_bytes,
            max_files,
            expires_at,
        },
        "Creating file request…",
    );
}

fn current_drive(ctx: &Ctx) -> Option<Arc<DriveClient>> {
    let guard = ctx.client.lock().ok()?;
    guard.clone()
}

fn begin(ctx: &Ctx, app: &App, job: Job, loading: &str) {
    if ctx
        .busy
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let ui = app.global::<Sharing>();
    ui.set_busy(true);
    ui.set_message(loading.into());
    let epoch = ctx.epoch.load(Ordering::SeqCst);
    let sent = match ctx.jobs.lock() {
        Ok(sender) => sender.send((epoch, job)).is_ok(),
        Err(_) => false,
    };
    if !sent {
        ctx.busy.store(false, Ordering::SeqCst);
        ui.set_busy(false);
        ui.set_message("Couldn't start that. Please try again.".into());
    }
}

fn apply_reply(ctx: &Ctx, app: &App, reply: Reply) {
    let Reply {
        shares,
        requests,
        message,
        created,
        disabled,
        collected,
        refresh_drive,
        expired,
    } = reply;
    let ui = app.global::<Sharing>();
    if expired {
        ui.set_busy(false);
        crate::update(|controller, _| controller.sign_out("Please sign in again."));
        return;
    }
    ui.set_busy(false);
    if let Some(created) = created {
        ctx.inner
            .lock()
            .unwrap()
            .urls
            .insert(created.id.clone(), created.url.clone());
        match created.kind {
            LinkKind::Share => {
                ui.set_share_password("".into());
                ui.set_share_expiry("".into());
                ui.set_link_label("Share link".into());
            }
            LinkKind::Request => {
                ui.set_request_expiry("".into());
                ui.set_link_label("File request link".into());
            }
        }
        ui.set_link_url(created.url.into());
    }
    if let Some(id) = disabled {
        let mut inner = ctx.inner.lock().unwrap();
        if let Some(index) = inner.requests.iter().position(|r| r.request_id == id) {
            let request = inner.requests.remove(index);
            if request.uploads_pending > 0 {
                inner.retired.retain(|r| r.request_id != request.request_id);
                inner.retired.push(request);
            }
        }
    }
    if let Some(id) = collected {
        ctx.inner
            .lock()
            .unwrap()
            .retired
            .retain(|r| r.request_id != id);
    }
    {
        let mut inner = ctx.inner.lock().unwrap();
        if let Some(shares) = shares {
            inner.shares = shares;
        }
        if let Some(requests) = requests {
            inner.requests = requests;
        }
    }
    ui.set_message(message.into());

    let (shares, requests, retired, urls) = {
        let inner = ctx.inner.lock().unwrap();
        (
            inner.shares.clone(),
            inner.requests.clone(),
            inner.retired.clone(),
            inner.urls.clone(),
        )
    };
    let nodes = ctx.nodes.lock().unwrap().clone();
    let link_rows: Vec<ShareLinkRow> = shares
        .iter()
        .map(|share| ShareLinkRow {
            share_id: share.share_id.clone().into(),
            title: node_title(&nodes, &share.node_id).into(),
            detail: share_detail(share).into(),
            link: urls.get(&share.share_id).cloned().unwrap_or_default().into(),
        })
        .collect();
    let mut request_rows: Vec<FileRequestRow> = requests
        .iter()
        .map(|request| FileRequestRow {
            request_id: request.request_id.clone().into(),
            title: node_title(&nodes, &request.folder_id).into(),
            detail: request_detail(request, true).into(),
            link: urls.get(&request.request_id).cloned().unwrap_or_default().into(),
            active: true,
            can_collect: true,
        })
        .collect();
    request_rows.extend(retired.iter().map(|request| FileRequestRow {
        request_id: request.request_id.clone().into(),
        title: node_title(&nodes, &request.folder_id).into(),
        detail: request_detail(request, false).into(),
        link: urls.get(&request.request_id).cloned().unwrap_or_default().into(),
        active: false,
        can_collect: request.uploads_pending > 0,
    }));
    ui.set_links(ModelRc::new(VecModel::from(link_rows)));
    ui.set_requests(ModelRc::new(VecModel::from(request_rows)));
    if refresh_drive {
        app.invoke_refresh();
    }
}

fn run_job(job: Job) -> Reply {
    match job {
        Job::Refresh { drive } => finish_lists(&drive, Reply::default()),
        Job::CreateShare { drive, node_id, is_dir, password, expires_at } => {
            let created = if is_dir {
                drive.share_folder_with_password(node_id, expires_at, password)
            } else {
                drive.share_file_with_password(node_id, expires_at, password)
            };
            match created {
                Ok(share) => finish_lists(
                    &drive,
                    Reply {
                        created: Some(CreatedLink {
                            kind: LinkKind::Share,
                            id: share.share_id,
                            url: share.url,
                        }),
                        message: "Share link created.".into(),
                        ..Reply::default()
                    },
                ),
                Err(error) => failed(error, "Couldn't create the link"),
            }
        }
        Job::CreateRequest { drive, folder_id, max_file_bytes, max_files, expires_at } => {
            match drive.create_file_request(folder_id, max_file_bytes, max_files, expires_at) {
                Ok(request) => finish_lists(
                    &drive,
                    Reply {
                        created: Some(CreatedLink {
                            kind: LinkKind::Request,
                            id: request.request_id,
                            url: request.url,
                        }),
                        message: "File request created.".into(),
                        ..Reply::default()
                    },
                ),
                Err(error) => failed(error, "Couldn't create the file request"),
            }
        }
        Job::RevokeShare { drive, share_id } => match drive.revoke_share(share_id) {
            Ok(()) => finish_lists(
                &drive,
                Reply {
                    message: "Share link turned off.".into(),
                    ..Reply::default()
                },
            ),
            Err(error) => failed(error, "Couldn't turn off the share link"),
        },
        Job::DisableRequest { drive, request_id } => {
            match drive.disable_file_request(request_id.clone()) {
                Ok(()) => finish_lists(
                    &drive,
                    Reply {
                        message: "File request turned off. Files already sent can still be collected.".into(),
                        disabled: Some(request_id),
                        ..Reply::default()
                    },
                ),
                Err(error) => failed(error, "Couldn't turn off the file request"),
            }
        }
        Job::CollectRequest { drive, request_id } => {
            match drive.fetch_file_request_uploads(request_id.clone()) {
                Ok(files) => {
                    let count = files.len();
                    let message = if count == 0 {
                        "No new files to collect.".to_string()
                    } else if count == 1 {
                        "Collected 1 file into its folder.".to_string()
                    } else {
                        format!("Collected {count} files into their folder.")
                    };
                    finish_lists(
                        &drive,
                        Reply {
                            message,
                            collected: Some(request_id),
                            refresh_drive: true,
                            ..Reply::default()
                        },
                    )
                }
                Err(error) => failed(error, "Couldn't collect the files"),
            }
        }
    }
}

fn finish_lists(drive: &DriveClient, mut reply: Reply) -> Reply {
    match drive.list_shares() {
        Ok(shares) => reply.shares = Some(shares),
        Err(error) => {
            if let DriveError::Unauthorized { .. } = &error {
                return Reply { expired: true, ..Reply::default() };
            }
            append_problem(&mut reply, "Couldn't load the share links", &error);
        }
    }
    match drive.list_file_requests() {
        Ok(requests) => reply.requests = Some(requests),
        Err(error) => {
            if let DriveError::Unauthorized { .. } = &error {
                return Reply { expired: true, ..Reply::default() };
            }
            append_problem(&mut reply, "Couldn't load the file requests", &error);
        }
    }
    reply
}

fn failed(error: DriveError, what: &str) -> Reply {
    if let DriveError::Unauthorized { .. } = &error {
        return Reply { expired: true, ..Reply::default() };
    }
    Reply {
        message: format!("{what}. {}", plain(&error)),
        ..Reply::default()
    }
}

fn append_problem(reply: &mut Reply, what: &str, error: &DriveError) {
    let extra = format!("{what}. {}", plain(error));
    if reply.message.is_empty() {
        reply.message = extra;
    } else {
        reply.message.push(' ');
        reply.message.push_str(&extra);
    }
}

fn node_title(nodes: &[NodeSummary], id: &str) -> String {
    nodes
        .iter()
        .find(|node| node.node_id == id)
        .map(|node| {
            if node.is_dir {
                format!("{} (folder)", node.name)
            } else {
                node.name.clone()
            }
        })
        .unwrap_or_else(|| "Item no longer in Drive".to_string())
}

fn share_detail(share: &ShareSummary) -> String {
    match share.expires {
        Some(at) => format!("Share link · ends {}", format_date(at)),
        None => "Share link · no end date".to_string(),
    }
}

fn request_detail(request: &FileRequestSummary, active: bool) -> String {
    let status = if active {
        "File request"
    } else {
        "File request (turned off)"
    };
    let waiting = match request.uploads_pending {
        0 => "none waiting".to_string(),
        1 => "1 waiting".to_string(),
        count => format!("{count} waiting"),
    };
    let expiry = match request.expires_at {
        Some(at) => format!("ends {}", format_date(at)),
        None => "no end date".to_string(),
    };
    format!(
        "{status} · {} of {} files · {} · up to {} each · {}",
        request.uploads_received,
        request.max_files,
        waiting,
        size_label(request.max_file_bytes),
        expiry,
    )
}

fn size_label(bytes: u64) -> String {
    let gb = MB * 1024;
    if bytes >= gb && bytes.is_multiple_of(gb) {
        format!("{} GB", bytes / gb)
    } else if bytes >= MB && bytes.is_multiple_of(MB) {
        format!("{} MB", bytes / MB)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else {
        format!("{bytes} bytes")
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn parse_end_date(text: &str, now: i64) -> Result<Option<i64>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let mut parts = text.split('-');
    let year = parts.next().and_then(|part| part.parse::<i64>().ok());
    let month = parts.next().and_then(|part| part.parse::<i64>().ok());
    let day = parts.next().and_then(|part| part.parse::<i64>().ok());
    let extra = parts.next();
    let (Some(year), Some(month), Some(day), None) = (year, month, day, extra) else {
        return Err("Enter the end date as YYYY-MM-DD, or leave it empty.".into());
    };
    if !(1970..=9999).contains(&year) {
        return Err("Enter a year between 1970 and 9999.".into());
    }
    let days = days_from_civil(year, month, day)
        .ok_or_else(|| "Enter a real date as YYYY-MM-DD, or leave it empty.".to_string())?;
    let expires = days
        .checked_mul(SECS_PER_DAY)
        .and_then(|value| value.checked_add(SECS_PER_DAY - 1))
        .ok_or_else(|| "That date is not supported.".to_string())?;
    if expires <= now {
        return Err("Choose an end date in the future.".into());
    }
    Ok(Some(expires))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let lengths: [i64; 12] = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if day < 1 || day > lengths[(month - 1) as usize] {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    (year, month, day)
}

fn format_date(seconds: i64) -> String {
    let (year, month, day) = civil_from_days(seconds.div_euclid(SECS_PER_DAY));
    format!("{year:04}-{month:02}-{day:02}")
}

fn parse_max_file_bytes(text: &str) -> Result<u64, String> {
    let mb = text
        .trim()
        .parse::<u64>()
        .map_err(|_| "Enter the largest file size in MB as a whole number.".to_string())?;
    if mb == 0 || mb > MAX_REQUEST_MB {
        return Err("Enter a largest file size between 1 and 1048576 MB.".into());
    }
    mb.checked_mul(MB)
        .ok_or_else(|| "That file size is too large.".to_string())
}

fn parse_max_files(text: &str) -> Result<u32, String> {
    let count = text
        .trim()
        .parse::<u32>()
        .map_err(|_| "Enter the most files as a whole number.".to_string())?;
    if count == 0 || count > MAX_REQUEST_FILES {
        return Err("Enter between 1 and 10000 files.".into());
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_strict_and_round_trip() {
        assert_eq!(parse_end_date("1970-01-01", 0).unwrap(), Some(86_399));
        let leap = parse_end_date("2024-02-29", 0).unwrap().unwrap();
        assert_eq!(format_date(leap), "2024-02-29");
        assert!(parse_end_date("2023-02-29", 0).is_err());
        assert!(parse_end_date("2024-13-01", 0).is_err());
        assert!(parse_end_date("not a date", 0).is_err());
        assert!(parse_end_date("2024-01-01-extra", 0).is_err());
        assert!(parse_end_date("1969-12-31", 0).is_err());
    }

    #[test]
    fn end_date_must_be_after_now() {
        assert_eq!(parse_end_date("", 100).unwrap(), None);
        assert_eq!(parse_end_date("   ", 100).unwrap(), None);
        // The end date covers the whole day, so 1970-01-01 ends at second 86_399.
        assert!(parse_end_date("1970-01-01", 86_399).is_err());
        assert!(parse_end_date("1970-01-01", 86_398).is_ok());
        assert!(parse_end_date("1970-01-02", 86_400).is_ok());
    }

    #[test]
    fn request_limits_are_validated() {
        assert_eq!(parse_max_file_bytes("1").unwrap(), MB);
        assert_eq!(parse_max_file_bytes("1048576").unwrap(), 1u64 << 40);
        assert!(parse_max_file_bytes("0").is_err());
        assert!(parse_max_file_bytes("1048577").is_err());
        assert!(parse_max_file_bytes("abc").is_err());
        assert_eq!(parse_max_files("10").unwrap(), 10);
        assert!(parse_max_files("0").is_err());
        assert!(parse_max_files("10001").is_err());
        assert!(parse_max_files("x").is_err());
    }

    #[test]
    fn details_show_expiry_and_waiting_files() {
        let share = ShareSummary {
            share_id: "s".into(),
            node_id: "n".into(),
            created: 0,
            expires: Some(86_399),
        };
        assert_eq!(share_detail(&share), "Share link · ends 1970-01-01");
        let request = FileRequestSummary {
            request_id: "r".into(),
            folder_id: "f".into(),
            max_file_bytes: 2 * MB,
            max_files: 5,
            expires_at: None,
            created: 0,
            uploads_received: 2,
            uploads_pending: 1,
        };
        assert!(request_detail(&request, true).contains("2 of 5 files"));
        assert!(request_detail(&request, true).contains("1 waiting"));
        assert!(request_detail(&request, false).contains("turned off"));
    }
}
