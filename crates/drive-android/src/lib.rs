//! The Android app. The desktop build of it exists for trying out screens and for tests.

mod errors;
mod navigation;
mod platform;
mod session;
mod state;
mod worker;

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{mpsc::Sender, Arc},
    time::Duration,
};

use drive_ffi::DriveClient;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use navigation::Screen;
use session::Remembered;
use state::State;
use worker::{Auth, Change, Job, Reply};

slint::include_modules!();

/// The server the app offers. Set `OPS_DESK_DEFAULT_SERVER_URL` when building to change it.
const DEFAULT_SERVER: &str = match option_env!("OPS_DESK_DEFAULT_SERVER_URL") {
    Some(url) if !url.is_empty() => url,
    _ => "https://us.dev-ops.uk",
};

thread_local! {
    /// Results arrive from other threads, and this is how they find the app on the UI thread.
    static RUNNING: RefCell<Option<Rc<RefCell<Controller>>>> = const { RefCell::new(None) };
}

struct Controller {
    app: slint::Weak<App>,
    state: State,
    drive: Option<Arc<DriveClient>>,
    /// Raised at sign-out, so that late results of the earlier session are ignored.
    epoch: u64,
    quick: Sender<(u64, Job)>,
    transfers: Sender<(u64, Job)>,
}

impl Controller {
    fn new(app: &App) -> Self {
        Self {
            app: app.as_weak(),
            state: State { restoring: true, ..State::default() },
            drive: None,
            epoch: 0,
            quick: worker::lane(deliver),
            transfers: worker::lane(deliver),
        }
    }

    fn send(&mut self, job: Job) {
        let (lane, running) = if job.is_transfer() {
            (&self.transfers, &mut self.state.transfers)
        } else {
            (&self.quick, &mut self.state.busy)
        };
        if lane.send((self.epoch, job)).is_ok() {
            *running += 1;
        }
    }

    fn list(&mut self) {
        if let Some(drive) = self.drive.clone() {
            let with_trash = self.state.navigation.screen == Screen::Trash;
            self.send(Job::List { drive, with_trash });
        }
    }

    fn change(&mut self, change: Change) {
        if let Some(drive) = self.drive.clone() {
            self.state.status.clear();
            self.send(Job::Change { drive, change });
        }
    }

    fn upload(&mut self, path: String) {
        if path.is_empty() {
            self.state.status = "Couldn't read that file.".into();
        } else if let Some(drive) = self.drive.clone() {
            let parent = self.state.navigation.folder().map(Into::into);
            self.state.status = "Uploading…".into();
            self.send(Job::Upload { drive, path: PathBuf::from(path), parent });
        }
    }

    fn submit(&mut self, app: &App) {
        let form = app.get_form();
        let password = app.get_password().to_string();
        let email = app.get_email().trim().to_string();
        let server = app.get_server().trim().to_string();
        self.state.status = if email.is_empty() || password.is_empty() {
            "Enter your email and password.".into()
        } else if form != Form::SignIn && password != app.get_confirm().as_str() {
            "The two passwords are not the same.".into()
        } else {
            String::new()
        };
        if !self.state.status.is_empty() {
            return;
        }
        let auth = match form {
            Form::SignIn => Auth::SignIn,
            Form::Create => Auth::Register,
            Form::Recover => Auth::Recover {
                recovery_key: app.get_given_key().trim().to_string(),
            },
        };
        self.send(Job::Authenticate { auth, server, email, password });
    }

    /// Forget everything about the account, on screen and on disk.
    fn sign_out(&mut self, why: &str) {
        let drive = self.drive.take();
        self.epoch += 1;
        self.state.sign_out(why);
        self.send(Job::SignOut(drive));
    }

    fn receive(&mut self, epoch: u64, transfer: bool, reply: Reply) {
        if epoch != self.epoch {
            return;
        }
        let running = if transfer { &mut self.state.transfers } else { &mut self.state.busy };
        *running = running.saturating_sub(1);
        match reply {
            Reply::Restored(drive) => {
                self.state.restoring = false;
                self.state.signed_in = drive.is_some();
                self.drive = drive;
                self.list();
            }
            Reply::SignedIn { drive, recovery_key, note } => {
                self.state.signed_in = true;
                self.state.recovery_key = recovery_key;
                self.state.status = note;
                self.drive = Some(drive);
                if let Some(app) = self.app.upgrade() {
                    for clear in [App::set_password, App::set_confirm, App::set_given_key] {
                        clear(&app, "".into());
                    }
                    app.set_form(Form::SignIn);
                }
                self.list();
            }
            Reply::SignedOut => {}
            Reply::Listed { nodes, trash } => self.state.listed(nodes, trash),
            Reply::Changed(done) => {
                self.state.status = done.into();
                self.list();
            }
            Reply::Shared(url) => self.show(platform::share_link(&url)),
            Reply::Uploaded => {
                self.state.status = "Uploaded.".into();
                self.list();
            }
            Reply::Downloaded(path) => self.show(platform::open_file(&path)),
            Reply::Failed(why) => self.state.status = why,
            Reply::Expired => self.sign_out("Please sign in again."),
        }
    }

    fn show(&mut self, result: Result<String, String>) {
        self.state.status = result.unwrap_or_else(|why| why);
    }

    fn open(&mut self, id: &str) {
        self.state.status.clear();
        if let (Some(node), Some(drive)) = (self.state.activate(id), self.drive.clone()) {
            self.state.status = format!("Opening {}…", node.name);
            self.send(Job::Download { drive, node });
        }
    }

    /// Carry out what the question on screen asked.
    fn answer(&mut self, app: &App) {
        let ask = app.get_ask();
        let text = app.get_ask_text().trim().to_string();
        let naming = matches!(ask, Ask::NewFolder | Ask::Rename);
        if naming && text.is_empty() {
            return;
        }
        app.set_ask(Ask::Nothing);
        let chosen = self.state.selected.take();
        match (ask, chosen) {
            (Ask::NewFolder, _) => {
                let parent = self.state.navigation.folder().map(Into::into);
                self.change(Change::CreateFolder { name: text, parent });
            }
            (Ask::Rename, Some(id)) => {
                let node = self.state.nodes.iter().find(|n| n.node_id == id);
                if let Some(parent) = node.map(|n| n.parent_id.clone()) {
                    self.change(Change::Rename { id, name: text, parent });
                }
            }
            (Ask::DeleteForever, Some(id)) => self.change(Change::DeleteForever { id }),
            (Ask::SignOut, _) => self.sign_out(""),
            _ => {}
        }
    }

    fn back(&mut self, app: &App) -> bool {
        // The recovery key must be dealt with first.
        if !self.state.recovery_key.is_empty() {
            return true;
        }
        if app.get_ask() != Ask::Nothing {
            app.set_ask(Ask::Nothing);
            return true;
        }
        if !self.state.signed_in && app.get_form() != Form::SignIn {
            app.set_form(Form::SignIn);
            return true;
        }
        self.state.status.clear();
        self.state.back()
    }

    fn render(&self, app: &App) {
        let state = &self.state;
        let changed_view = app.get_signed_in() != state.signed_in
            || app.get_menu_open() != state.selected.is_some();
        app.set_restoring(state.restoring);
        app.set_signed_in(state.signed_in);
        app.set_busy(state.busy > 0);
        app.set_transfers(state.transfers as i32);
        app.set_status(state.status.as_str().into());
        app.set_recovery_key(state.recovery_key.as_str().into());
        app.set_page(match state.navigation.screen {
            Screen::Drive => Page::Files,
            Screen::Trash => Page::Trash,
            Screen::Settings => Page::Settings,
        });
        let folder = state.navigation.folder();
        let name = folder.and_then(|id| state.nodes.iter().find(|n| n.node_id == id));
        app.set_place(name.map_or("Drive", |n| n.name.as_str()).into());
        app.set_at_top(folder.is_none() || state.navigation.screen != Screen::Drive);
        let entries: Vec<Entry> = state
            .entries()
            .into_iter()
            .map(|e| Entry {
                id: e.id.into(),
                title: e.title.into(),
                detail: e.detail.into(),
                is_dir: e.is_dir,
            })
            .collect();
        if let Some(chosen) = entries.iter().find(|e| Some(e.id.as_str()) == state.selected.as_deref()) {
            app.set_chosen(chosen.clone());
        }
        app.set_menu_open(state.selected.is_some());
        // Setting an equal list would lose the scroll position.
        if !slint::Model::iter(&app.get_entries()).eq(entries.iter().cloned()) {
            app.set_entries(ModelRc::new(VecModel::from(entries)));
        }
        if changed_view {
            // So that the back button keeps reaching the app.
            app.invoke_focus_root();
        }
    }

    fn remember(&self, app: &App) {
        session::save_remembered(&Remembered {
            server: app.get_server().into(),
            email: app.get_email().into(),
            navigation: self.state.navigation.clone(),
        });
    }
}

/// Hands a finished job to the UI thread.
fn deliver(epoch: u64, transfer: bool, reply: Reply) {
    let _ = slint::invoke_from_event_loop(move || {
        update(|controller, _| controller.receive(epoch, transfer, reply));
    });
}

/// Change something, then show the result.
fn update<T>(change: impl FnOnce(&mut Controller, &App) -> T) -> Option<T> {
    let controller = RUNNING.with_borrow(Clone::clone)?;
    let app = controller.borrow().app.upgrade()?;
    let result = change(&mut controller.borrow_mut(), &app);
    controller.borrow().render(&app);
    Some(result)
}

fn connect(app: &App) {
    app.on_submit(|| {
        update(|c, app| {
            c.submit(app);
            c.remember(app);
        });
    });
    app.on_open(|id| {
        update(|c, app| {
            c.open(&id);
            c.remember(app);
        });
    });
    app.on_menu(|id| {
        update(|c, _| c.state.select(&id));
    });
    app.on_close_menu(|| {
        update(|c, _| c.state.selected = None);
    });
    app.on_go(|page| {
        update(|c, app| {
            c.state.status.clear();
            c.state.show(match page {
                Page::Files => Screen::Drive,
                Page::Trash => Screen::Trash,
                Page::Settings => Screen::Settings,
            });
            c.list();
            c.remember(app);
        });
    });
    app.on_back(|| {
        update(|c, app| {
            let handled = c.back(app);
            c.remember(app);
            handled
        })
        .unwrap_or(false)
    });
    app.on_refresh(|| {
        update(|c, _| {
            c.state.status.clear();
            c.list();
        });
    });
    app.on_upload(|| {
        update(|c, _| {
            if let Err(why) = platform::pick_file() {
                c.state.status = why;
            }
        });
    });
    app.on_answer(|| {
        update(Controller::answer);
    });
    app.on_share(|| {
        update(|c, _| {
            if let (Some(id), Some(drive)) = (c.state.selected.take(), c.drive.clone()) {
                c.send(Job::Share { drive, id });
            }
        });
    });
    app.on_trash(|| {
        update(|c, _| {
            if let Some(id) = c.state.selected.take() {
                c.change(Change::Trash { id });
            }
        });
    });
    app.on_restore(|| {
        update(|c, _| {
            if let Some(id) = c.state.selected.take() {
                c.change(Change::Restore { id });
            }
        });
    });
    app.on_copy_key(|| {
        update(|c, _| {
            let key = c.state.recovery_key.clone();
            c.show(platform::share_text(&key));
        });
    });
    app.on_key_saved(|| {
        update(|c, _| c.state.recovery_key.clear());
    });
}

pub fn run() {
    let app = App::new().expect("the screen could not be opened");
    let remembered = session::load_remembered();
    let server = Some(remembered.server).filter(|s| !s.is_empty());
    app.set_server(server.unwrap_or_else(|| DEFAULT_SERVER.into()).into());
    app.set_email(remembered.email.into());
    app.set_version(env!("OPS_DESK_VERSION").into());

    let controller = Rc::new(RefCell::new(Controller::new(&app)));
    controller.borrow_mut().state.navigation = remembered.navigation;
    RUNNING.set(Some(controller));
    connect(&app);
    update(|c, _| c.send(Job::Restore));

    let picked = Timer::default();
    picked.start(TimerMode::Repeated, Duration::from_millis(400), || {
        let paths = platform::take_picked();
        if !paths.is_empty() {
            update(|c, _| paths.into_iter().for_each(|path| c.upload(path)));
        }
    });
    app.invoke_focus_root();
    app.run().expect("the screen stopped working");
    RUNNING.set(None);
}

/// Android loads the library and starts here.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(android: slint::android::AndroidApp) {
    if let Some(files) = android.internal_data_path() {
        session::set_android_files_dir(files);
    }
    slint::android::init(android).expect("start Slint");
    run();
}

#[cfg(test)]
mod screens;
