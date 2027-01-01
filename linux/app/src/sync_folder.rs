//! The folder that syncs by itself: turning it on, how it is doing, and what it asks. The syncing is done by
//! a program of its own, which goes on without this window.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};

use adw::prelude::*;
use drive_desktop::{
    service,
    session::Session,
    snap::build,
    sync::{account_of, branches, chosen_bytes, summary, Branch, Check, Choices, Request, State, Status},
    NodeSummary,
};
use gtk::{
    gio,
    glib::{self, clone},
};

use crate::{dialogs, preferences::first_row, window::Ui, work};

pub struct SyncFolder {
    ui: Rc<Ui>,
    session: RefCell<Option<Session>>,
    choices: RefCell<Choices>,
    /// `None` while the program does not answer.
    status: RefCell<Option<Status>>,
    /// Everything that is stored, to choose folders from.
    stored: Box<dyn Fn() -> Vec<NodeSummary>>,
    /// The program has changed something in the drive.
    changed: Box<dyn Fn()>,
    line: gtk::Button,
    picture: gtk::Image,
    text: gtk::Label,
    banner: adw::Banner,
    page: RefCell<Weak<SyncPage>>,
    /// A question is on screen already.
    asking: Cell<bool>,
    /// The round of looking that counts. Signing out ends it.
    round: Cell<u32>,
}

impl SyncFolder {
    pub fn new(
        ui: &Rc<Ui>,
        stored: impl Fn() -> Vec<NodeSummary> + 'static,
        changed: impl Fn() + 'static,
    ) -> Rc<Self> {
        let picture = gtk::Image::new();
        picture.set_accessible_role(gtk::AccessibleRole::Presentation);
        let text = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 9);
        content.append(&picture);
        content.append(&text);
        let line = gtk::Button::builder()
            .child(&content)
            .css_classes(["flat"])
            .action_name("win.sync-folder")
            .tooltip_text("All your files in a folder on this computer")
            .margin_start(6)
            .margin_end(6)
            .visible(false)
            .build();
        let this = Rc::new(Self {
            choices: RefCell::new(Choices::load(&ui.places)),
            ui: ui.clone(),
            session: RefCell::default(),
            status: RefCell::default(),
            stored: Box::new(stored),
            changed: Box::new(changed),
            line,
            picture,
            text,
            banner: adw::Banner::builder().button_label("Decide…").use_markup(false).build(),
            page: RefCell::default(),
            asking: Cell::new(false),
            round: Cell::new(0),
        });
        this.banner.connect_button_clicked(clone!(
            #[weak]
            this,
            move |_| this.decide()
        ));
        this
    }

    /// Below the places on the left.
    pub fn line(&self) -> &gtk::Button {
        &self.line
    }

    /// Above the files, while something waits for an answer.
    pub fn banner(&self) -> &adw::Banner {
        &self.banner
    }

    pub fn enter(self: &Rc<Self>, session: &Session) {
        self.session.replace(Some(session.clone()));
        self.choices.replace(Choices::load(&self.ui.places));
        self.status.take();
        self.show();
        let round = self.round.get().wrapping_add(1);
        self.round.set(round);
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            // The program may have stopped, or be one from before an update.
            let Some(places) = this.upgrade().filter(|this| this.is_on()).map(|this| this.ui.places.clone()) else {
                return this.upgrade().map(|this| this.watch(round)).unwrap_or_default();
            };
            let looked_after = work::run(move || service::look_after(&places, &build())).await;
            if let Some(this) = this.upgrade() {
                if let Err(why) = looked_after {
                    this.ui.say(&format!("Your folder is not synced: {why}"));
                }
                this.watch(round);
            }
        });
    }

    /// With another password or other keys.
    pub fn renewed(&self, session: &Session) {
        self.session.replace(Some(session.clone()));
    }

    /// Looks every second how it is going, as long as somebody can see it.
    fn watch(self: &Rc<Self>, round: u32) {
        const UNANSWERED: u32 = 10;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut unanswered = 0;
            loop {
                let Some(now) = this.upgrade().filter(|this| this.round.get() == round) else { return };
                let (is_on, pause) = (now.is_on(), if now.ui.window.is_active() { 1000 } else { 4000 });
                let places = now.ui.places.clone();
                drop(now);
                if is_on {
                    let start = unanswered == UNANSWERED;
                    let status = work::run(move || {
                        if start {
                            let _ = service::look_after(&places, &build());
                        }
                        service::ask(&places, Request::Status)
                    })
                    .await;
                    // Something ended it. It gets a while each time, in case it cannot run at all.
                    unanswered = if status.is_some() || start { 0 } else { unanswered + 1 };
                    let Some(now) = this.upgrade().filter(|this| this.round.get() == round) else { return };
                    let before = now.status.replace(status.clone());
                    if before != status {
                        now.show();
                    }
                    let did = |status: &Option<Status>| status.as_ref().map(|status| status.activity.clone());
                    if before.is_some() && status.is_some() && did(&before) != did(&status) {
                        (now.changed)();
                    }
                }
                glib::timeout_future(Duration::from_millis(pause)).await;
            }
        });
    }

    pub fn is_on(&self) -> bool {
        self.session.borrow().as_ref().is_some_and(|session| self.choices.borrow().is_on(session))
    }

    /// Stops the program for now, whoever it syncs for, so that somebody else can work on the folder.
    /// [`Self::enter`] starts it again.
    pub async fn hold(&self) {
        self.round.set(self.round.get().wrapping_add(1));
        let places = self.ui.places.clone();
        work::run(move || service::hold(&places)).await;
    }

    /// Makes sure that the program runs, if it is on. For when nobody looks after it any more.
    pub async fn go_on(&self) {
        if self.is_on() {
            let places = self.ui.places.clone();
            let _ = work::run(move || service::look_after(&places, &build())).await;
        }
    }

    pub fn leave(&self) {
        self.round.set(self.round.get().wrapping_add(1));
        self.session.take();
        self.status.take();
        self.show();
    }

    fn turn_off(&self) {
        if self.choices.borrow().on_for.is_none() {
            return;
        }
        self.change(|choices| (choices.on_for, choices.paused) = (None, false));
        self.status.take();
        let places = self.ui.places.clone();
        glib::spawn_future_local(work::run(move || service::stop(&places)));
    }

    /// Changes what is remembered. True if that worked.
    fn change(&self, change: impl FnOnce(&mut Choices)) -> bool {
        let mut choices = self.choices.borrow_mut();
        change(&mut choices);
        let stored = choices.store(&self.ui.places);
        if stored.is_err() {
            self.ui.say("Your choice could not be saved on this computer");
        }
        stored.is_ok()
    }

    /// Tells the program something, and shows at once what it says.
    pub fn tell(self: &Rc<Self>, request: Request) {
        if !self.is_on() {
            return;
        }
        let places = self.ui.places.clone();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let status = work::run(move || {
                service::ask(&places, request)?;
                // It needs a moment to take it up.
                std::thread::sleep(Duration::from_millis(150));
                service::ask(&places, Request::Status)
            })
            .await;
            if this.is_on() {
                this.status.replace(status);
                this.show();
            }
        });
    }

    fn show(&self) {
        let is_on = self.is_on();
        self.line.set_visible(self.session.borrow().is_some());
        let status = self.status.borrow();
        let state = status.as_ref().map(|status| status.state);
        self.picture.set_icon_name(Some(match state {
            // The way there, for those who do not know about it.
            _ if !is_on => "folder-symbolic",
            None | Some(State::Starting | State::Locked | State::Busy) => "emblem-synchronizing-symbolic",
            Some(State::InSync) => "emblem-ok-symbolic",
            Some(State::Paused) => "media-playback-pause-symbolic",
            Some(State::Offline) => "network-offline-symbolic",
            Some(_) => "dialog-warning-symbolic",
        }));
        self.text.set_text(&match &*status {
            _ if !is_on => "Sync a Folder…".to_string(),
            None => "Starting".to_string(),
            Some(status) => summary(status),
        });
        let asks = match (state, status.as_ref().and_then(|status| status.question)) {
            (Some(State::Question), Some(question)) if question.elsewhere => {
                format!("{} were deleted on another device", things(question.deleted))
            }
            (Some(State::Question), Some(question)) => {
                format!("{} were deleted in your folder", things(question.deleted))
            }
            (Some(State::OlderCopy), _) => "Your folder waits, as the server shows an older copy".to_string(),
            _ => String::new(),
        };
        self.banner.set_title(&asks);
        self.banner.set_revealed(is_on && !asks.is_empty());
        drop(status);
        if let Some(page) = self.page.borrow().upgrade() {
            page.show();
        }
    }

    /// The question that everything waits for.
    pub fn decide(self: &Rc<Self>) {
        let status = self.status.borrow().clone();
        let Some(status) = status.filter(|_| !self.asking.replace(true)) else { return };
        let this = self.clone();
        glib::spawn_future_local(async move {
            let request = this.answer(&status).await;
            this.asking.set(false);
            if let Some(request) = request {
                this.tell(request);
            }
        });
    }

    async fn answer(&self, status: &Status) -> Option<Request> {
        let ask = |title: &str, text: &str, keep: (&str, Request), go: (&str, Request)| {
            let dialog = adw::AlertDialog::new(Some(title), Some(text));
            dialog.add_responses(&[("later", "Later"), ("keep", keep.0), ("go", go.0)]);
            dialog.set_response_appearance("go", adw::ResponseAppearance::Destructive);
            dialog.set_close_response("later");
            let window = self.ui.window.clone();
            let (keep, go) = (keep.1, go.1);
            async move {
                match dialog.choose_future(Some(&window)).await.as_str() {
                    "keep" => Some(keep),
                    "go" => Some(go),
                    _ => None,
                }
            }
        };
        match (status.state, status.question) {
            (State::Question, Some(question)) if question.elsewhere => {
                ask(
                    &format!("{} Were Deleted on Another Device", things(question.deleted).replace("item", "Item")),
                    "They are still in the folder on this computer, which may have the last copies. If you remove \
                     them here too, they go to the trash of this computer.",
                    ("Keep Them", Request::KeepHere),
                    ("Remove Them Here", Request::RemoveHere),
                )
                .await
            }
            (State::Question, Some(question)) => {
                ask(
                    &format!("{} Were Deleted in Your Folder", things(question.deleted).replace("item", "Item")),
                    "They are still in your drive and on your other devices. If you delete them everywhere, they \
                     go to the trash of your drive.",
                    ("Put Them Back", Request::PutBack),
                    ("Delete Them Everywhere", Request::DeleteEverywhere),
                )
                .await
            }
            (State::OlderCopy, _) => {
                let sure = dialogs::confirm(
                    &self.ui.window,
                    "Go On With the Older Copy?",
                    "The server shows an older copy of your drive than this computer has seen. Only go on if you \
                     know that it was restored from a backup. What is newer in your folder stays, and is stored \
                     again.",
                    "Go On",
                );
                sure.await.then_some(Request::AcceptOlder)
            }
            _ => None,
        }
    }

    fn left_out(&self) -> BTreeSet<String> {
        let session = self.session.borrow();
        session.as_ref().map(|session| self.choices.borrow().left_out(session)).unwrap_or_default()
    }

    /// Asks first, with what it needs. False if it stays off.
    async fn turn_on(self: &Rc<Self>, parent: &gtk::Widget) -> bool {
        let Some(session) = self.session.borrow().clone() else { return false };
        loop {
            let left_out = self.left_out();
            let check = match work::run(move || service::check(&left_out)).await {
                Ok(Check { problem: Some(why), .. }) | Err(why) => {
                    dialogs::tell(parent, "That Is Not Possible Here", &why);
                    return false;
                }
                Ok(check) => check,
            };
            let dialog = adw::AlertDialog::new(None, None);
            dialog.add_responses(&[("cancel", "Cancel"), ("choose", "Choose Folders…")]);
            dialog.set_close_response("cancel");
            let (needed, free) = (glib::format_size(check.needed), glib::format_size(check.free));
            if check.fits() {
                let files = if check.has_files {
                    "\n\nThere are files in this folder already. They are stored in your drive too."
                } else {
                    ""
                };
                dialog.set_heading(Some("Keep a Folder in Sync?"));
                dialog.set_body(&format!(
                    "Your drive will be in the folder {}. For that, {needed} are downloaded, and {free} are free.\n\n\
                     Whatever you change or delete in this folder changes on your other devices too.{files}",
                    shown(&check.folder)
                ));
                dialog.add_response("go", "Turn On");
                dialog.set_response_appearance("go", adw::ResponseAppearance::Suggested);
                dialog.set_default_response(Some("go"));
            } else {
                dialog.set_heading(Some("Not Enough Space"));
                dialog.set_body(&format!(
                    "Your drive needs {needed} on this computer, and {free} are free. Leave out some folders, or \
                     make space first.",
                ));
            }
            match dialog.choose_future(Some(parent)).await.as_str() {
                "go" => break,
                "choose" => {
                    if !self.choose(parent, None).await {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        if let Err(why) = work::run(service::prepare).await {
            dialogs::tell(parent, "The Folder Could Not Be Made", &why);
            return false;
        }
        let account = account_of(&session);
        if !self.change(|choices| (choices.on_for, choices.paused) = (Some(account), false)) {
            return false;
        }
        let places = self.ui.places.clone();
        if let Err(why) = work::run(move || service::start(&places)).await {
            self.turn_off();
            dialogs::tell(parent, "The Folder Could Not Be Turned On", &why);
            return false;
        }
        true
    }

    /// Lets the person choose which folders are on this computer. `free` is what more can be downloaded, if it
    /// is synced already. True if something was chosen.
    async fn choose(self: &Rc<Self>, parent: &gtk::Widget, free: Option<u64>) -> bool {
        let (folders, loose) = branches(&(self.stored)());
        if folders.is_empty() {
            dialogs::tell(parent, "No Folders Yet", "There are no folders in your drive that you could leave out.");
            return false;
        }
        let Some(chosen) = choose_folders(parent, folders, loose, self.left_out(), free).await else { return false };
        let Some(session) = self.session.borrow().clone() else { return false };
        let shared = self.shared_left_out();
        let kept = self.change(|choices| {
            choices.accounts.entry(account_of(&session)).or_default().left_out = chosen.into_iter().chain(shared).collect();
        });
        self.tell(Request::Reload);
        self.show();
        kept
    }

    /// Those that are no folder of the drive, which are chosen elsewhere.
    fn shared_left_out(&self) -> BTreeSet<String> {
        let stored = (self.stored)();
        self.left_out().into_iter().filter(|id| !stored.iter().any(|node| node.node_id == *id)).collect()
    }

    /// Whether a shared folder is to be on this computer. `None` if nothing is synced here.
    pub fn keeps_shared(&self, id: &str) -> Option<bool> {
        self.is_on().then(|| !self.left_out().contains(id))
    }

    pub fn keep_shared(self: &Rc<Self>, id: &str, keep: bool) {
        let Some(session) = self.session.borrow().clone() else { return };
        self.change(|choices| {
            let left_out = &mut choices.accounts.entry(account_of(&session)).or_default().left_out;
            if keep { left_out.remove(id) } else { left_out.insert(id.to_string()) };
        });
        self.tell(Request::Reload);
        self.show();
    }

    /// Where a shared folder is on this computer, once it is.
    pub fn place_of_shared(&self, id: &str) -> Option<PathBuf> {
        let status = self.status.borrow();
        status.as_ref()?.shared.iter().find(|one| one.id == id)?.folder.clone()
    }

    pub fn open_path(&self, path: PathBuf) {
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
        let ui = self.ui.clone();
        glib::spawn_future_local(async move {
            if launcher.launch_future(Some(&ui.window)).await.is_err() {
                ui.say("The folder could not be opened");
            }
        });
    }

    /// The page in the preferences.
    pub fn page(self: &Rc<Self>) -> Rc<SyncPage> {
        let page = SyncPage::new(self);
        self.page.replace(Rc::downgrade(&page));
        page.show();
        page
    }
}

fn things(count: usize) -> String {
    if count == 1 { "1 item".into() } else { format!("{count} items") }
}

/// As people know it, such as `~/OpsDesk Drive`.
fn shown(path: &Path) -> String {
    match path.strip_prefix(glib::home_dir()) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

pub struct SyncPage {
    folder: Weak<SyncFolder>,
    pub page: adw::PreferencesPage,
    on: adw::SwitchRow,
    /// Turning it on or off takes a moment, or the page itself moves the switch.
    turning: Cell<bool>,
    now: adw::ActionRow,
    pause: gtk::Button,
    decide: gtk::Button,
    open: adw::ActionRow,
    choose: adw::ActionRow,
    more: adw::PreferencesGroup,
    problems: adw::PreferencesGroup,
    recent: adw::PreferencesGroup,
    left_out: adw::PreferencesGroup,
    /// What the last three groups show, to not make them anew each second.
    listed: RefCell<[Vec<(String, String)>; 3]>,
}

impl SyncPage {
    fn new(folder: &Rc<SyncFolder>) -> Rc<Self> {
        let pause = gtk::Button::builder().valign(gtk::Align::Center).css_classes(["flat"]).build();
        let decide = gtk::Button::builder()
            .label("Decide…")
            .valign(gtk::Align::Center)
            .css_classes(["suggested-action"])
            .visible(false)
            .build();
        let this = Rc::new(Self {
            folder: Rc::downgrade(folder),
            page: adw::PreferencesPage::builder().title("Folder").icon_name("folder-symbolic").name("folder").build(),
            on: adw::SwitchRow::builder().title("Keep a Folder in Sync").build(),
            turning: Cell::new(false),
            now: adw::ActionRow::builder().use_markup(false).build(),
            pause,
            decide,
            open: adw::ActionRow::builder().title("Open the Folder").activatable(true).use_markup(false).build(),
            choose: adw::ActionRow::builder().title("Folders on This Computer").activatable(true).build(),
            more: adw::PreferencesGroup::new(),
            problems: adw::PreferencesGroup::builder().title("What Did Not Work").build(),
            recent: adw::PreferencesGroup::builder().title("Lately").build(),
            left_out: adw::PreferencesGroup::builder()
                .title("Not Stored")
                .description("These stay on this computer only.")
                .build(),
            listed: RefCell::default(),
        });
        this.lay_out();
        this
    }

    fn lay_out(self: &Rc<Self>) {
        let first = adw::PreferencesGroup::new();
        first.add(&self.on);
        self.page.add(&first);
        self.now.add_suffix(&self.decide);
        self.now.add_suffix(&self.pause);
        self.open.add_suffix(&gtk::Image::from_icon_name("folder-open-symbolic"));
        self.choose.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        for row in [&self.now, &self.open, &self.choose] {
            self.more.add(row);
        }
        for group in [&self.more, &self.problems, &self.recent, &self.left_out] {
            self.page.add(group);
        }

        self.on.connect_active_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.switched()
        ));
        self.pause.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                let Some(folder) = this.folder.upgrade() else { return };
                folder.change(|choices| choices.paused = !choices.paused);
                folder.tell(Request::Reload);
                this.show();
            }
        ));
        self.decide.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if let Some(folder) = this.folder.upgrade() {
                    folder.decide();
                }
            }
        ));
        self.open.connect_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                let Some(folder) = this.folder.upgrade() else { return };
                let Some(path) = folder.status.borrow().as_ref().and_then(|status| status.folder.clone()) else { return };
                folder.open_path(path);
            }
        ));
        self.choose.connect_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                let Some(folder) = this.folder.upgrade() else { return };
                let path = folder.status.borrow().as_ref().and_then(|status| status.folder.clone());
                let parent = this.page.clone().upcast::<gtk::Widget>();
                glib::spawn_future_local(async move {
                    let free = match path {
                        Some(path) => free_space(path).await,
                        None => None,
                    };
                    folder.choose(&parent, free).await;
                });
            }
        ));
    }

    fn switched(self: &Rc<Self>) {
        let Some(folder) = self.folder.upgrade().filter(|_| !self.turning.replace(true)) else { return };
        if !self.on.is_active() {
            folder.turn_off();
            self.turning.set(false);
            folder.show();
            folder.ui.say("Your folder stays as it is, and is no longer synced");
            return;
        }
        self.on.set_sensitive(false);
        self.on.set_subtitle("Looking how much space it needs…");
        let this = self.clone();
        glib::spawn_future_local(async move {
            let done = folder.turn_on(this.page.upcast_ref()).await;
            this.on.set_active(done);
            this.on.set_sensitive(true);
            this.turning.set(false);
            folder.show();
        });
    }

    fn show(&self) {
        let Some(folder) = self.folder.upgrade() else { return };
        let is_on = folder.is_on();
        if !self.turning.replace(true) {
            self.on.set_active(is_on);
            self.turning.set(false);
        }
        if self.on.is_sensitive() {
            self.on.set_subtitle(
                "All files of your drive in a folder on this computer, also without a connection. Works while this \
                 window is closed.",
            );
        }
        self.more.set_visible(is_on);
        let status = folder.status.borrow().clone().unwrap_or_default();
        self.now.set_title(&summary(&status));
        let left = if status.bytes_to_fetch > 0 {
            format!("{} to go", glib::format_size(status.bytes_to_fetch))
        } else {
            String::new()
        };
        self.now.set_subtitle(if status.message.is_empty() { &left } else { &status.message });
        self.decide.set_visible(matches!(status.state, State::Question | State::OlderCopy));
        let paused = folder.choices.borrow().paused;
        self.pause.set_icon_name(if paused { "media-playback-start-symbolic" } else { "media-playback-pause-symbolic" });
        self.pause.set_tooltip_text(Some(if paused { "Go On" } else { "Pause" }));
        self.open.set_subtitle(&status.folder.as_deref().map(shown).unwrap_or_default());
        self.choose.set_subtitle(&match folder.left_out().len() - folder.shared_left_out().len() {
            0 => "All of them".to_string(),
            1 => "All but one".to_string(),
            count => format!("All but {count}"),
        });

        let lines = |lines: &[String]| lines.iter().map(|line| (line.clone(), String::new())).collect::<Vec<_>>();
        let left_out = status.left_out.iter().map(|(path, why)| (path.clone(), why.words().to_string())).collect();
        let shared = status.shared.iter().filter(|one| !one.message.is_empty()).map(|one| (one.name.clone(), one.message.clone()));
        let problems = lines(&status.problems).into_iter().chain(shared).collect();
        let wanted = [problems, lines(&status.activity), left_out];
        for (at, group) in [&self.problems, &self.recent, &self.left_out].into_iter().enumerate() {
            let shown: &[(String, String)] = if is_on { &wanted[at][..wanted[at].len().min(8)] } else { &[] };
            group.set_visible(!shown.is_empty());
            if self.listed.borrow()[at] == shown {
                continue;
            }
            while let Some(row) = first_row(group) {
                group.remove(&row);
            }
            for (title, subtitle) in shown {
                group.add(&adw::ActionRow::builder().use_markup(false).title(title).subtitle(subtitle).build());
            }
            self.listed.borrow_mut()[at] = shown.to_vec();
        }
    }
}

async fn free_space(path: PathBuf) -> Option<u64> {
    let about = gio::File::for_path(path)
        .query_filesystem_info_future(gio::FILE_ATTRIBUTE_FILESYSTEM_FREE, glib::Priority::DEFAULT)
        .await
        .ok()?;
    Some(about.attribute_uint64(gio::FILE_ATTRIBUTE_FILESYSTEM_FREE))
}

/// A tree of all stored folders with a check mark for each. `None` if nothing is to change.
async fn choose_folders(
    parent: &gtk::Widget,
    folders: Vec<Branch>,
    loose: u64,
    left_out: BTreeSet<String>,
    free: Option<u64>,
) -> Option<BTreeSet<String>> {
    let folders = Rc::new(folders);
    let before = chosen_bytes(&folders, loose, &left_out);
    let chosen = Rc::new(RefCell::new(left_out));

    let store = |folders: &[Branch]| {
        folders.iter().map(|folder| glib::BoxedAnyObject::new(folder.clone())).collect::<gio::ListStore>()
    };
    let tree = gtk::TreeListModel::new(store(&folders), false, false, move |item| {
        let folder = item.downcast_ref::<glib::BoxedAnyObject>()?.borrow::<Branch>();
        (!folder.inside.is_empty()).then(|| store(&folder.inside).upcast())
    });

    let total = gtk::Label::builder().wrap(true).xalign(0.0).css_classes(["dim-label"]).build();
    let apply = gtk::Button::builder().label("Apply").css_classes(["suggested-action"]).build();
    let count = clone!(
        #[strong]
        folders,
        #[strong]
        chosen,
        #[weak]
        total,
        #[weak]
        apply,
        move || {
            let now = chosen_bytes(&folders, loose, &chosen.borrow());
            let fits = free.is_none_or(|free| now.saturating_sub(before) <= free);
            let all = format!("{} on this computer", glib::format_size(now));
            total.set_text(&if fits { all } else { format!("{all}, which is more than there is space for") });
            apply.set_sensitive(fits);
        }
    );
    count();

    // The lines on screen, as leaving out a folder changes those below it too.
    type Line = (gtk::TreeListRow, gtk::CheckButton);
    let lines: Rc<RefCell<Vec<Line>>> = Rc::default();
    let filling = Rc::new(Cell::new(false));
    let fill = clone!(
        #[strong]
        chosen,
        #[strong]
        filling,
        move |(row, check): &Line| {
            let folder_of = |row: &gtk::TreeListRow| {
                let item = row.item().and_downcast::<glib::BoxedAnyObject>()?;
                let folder = item.borrow::<Branch>().clone();
                Some(folder)
            };
            let Some(folder) = folder_of(row) else { return };
            let mut above = row.parent();
            let mut is_above_out = false;
            while let Some(now) = above {
                is_above_out |= folder_of(&now).is_some_and(|folder| chosen.borrow().contains(&folder.id));
                above = now.parent();
            }
            let is_out = is_above_out || chosen.borrow().contains(&folder.id);
            filling.set(true);
            check.set_active(!is_out);
            check.set_inconsistent(!is_out && has_one_of(&folder.inside, &chosen.borrow()));
            check.set_sensitive(!is_above_out);
            filling.set(false);
        }
    );

    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(clone!(
        #[strong]
        chosen,
        #[strong]
        lines,
        #[strong]
        filling,
        #[strong]
        fill,
        #[strong]
        count,
        move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let check = gtk::CheckButton::builder().hexpand(true).build();
            let size = gtk::Label::builder().css_classes(["dim-label", "numeric"]).build();
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            content.append(&check);
            content.append(&size);
            let expander = gtk::TreeExpander::builder().child(&content).build();
            item.set_child(Some(&expander));
            item.set_activatable(false);
            item.set_focusable(false);
            check.connect_toggled(clone!(
                #[weak]
                item,
                #[strong]
                chosen,
                #[strong]
                lines,
                #[strong]
                filling,
                #[strong]
                fill,
                #[strong]
                count,
                move |check| {
                    let row = item.item().and_downcast::<gtk::TreeListRow>();
                    let folder = row.and_then(|row| row.item()).and_downcast::<glib::BoxedAnyObject>();
                    let Some(folder) = folder.filter(|_| !filling.get()) else { return };
                    let id = folder.borrow::<Branch>().id.clone();
                    if check.is_active() {
                        chosen.borrow_mut().remove(&id);
                    } else {
                        chosen.borrow_mut().insert(id);
                    }
                    lines.borrow().iter().for_each(&fill);
                    count();
                }
            ));
        }
    ));
    let parts = |item: &glib::Object| {
        let item = item.downcast_ref::<gtk::ListItem>()?;
        let row = item.item().and_downcast::<gtk::TreeListRow>()?;
        let expander = item.child().and_downcast::<gtk::TreeExpander>()?;
        let check = expander.child()?.first_child().and_downcast::<gtk::CheckButton>()?;
        let size = check.next_sibling().and_downcast::<gtk::Label>()?;
        Some((row, expander, check, size))
    };
    factory.connect_bind(clone!(
        #[strong]
        lines,
        move |_, item| {
            let Some((row, expander, check, size)) = parts(item) else { return };
            expander.set_list_row(Some(&row));
            if let Some(folder) = row.item().and_downcast::<glib::BoxedAnyObject>() {
                let folder = folder.borrow::<Branch>();
                check.set_label(Some(&folder.name));
                size.set_text(&glib::format_size(folder.bytes));
            }
            let line = (row, check);
            fill(&line);
            lines.borrow_mut().push(line);
        }
    ));
    factory.connect_unbind(move |_, item| {
        if let Some((_, _, check, _)) = parts(item) {
            lines.borrow_mut().retain(|line| line.1 != check);
        }
    });

    let list = gtk::ListView::builder()
        .model(&gtk::NoSelection::new(Some(tree)))
        .factory(&factory)
        .css_classes(["navigation-sidebar"])
        .build();
    list.update_property(&[gtk::accessible::Property::Label("Folders on this computer")]);
    let note = gtk::Label::builder()
        .label("Folders that you leave out are removed from this computer only. They stay in your drive.")
        .wrap(true)
        .xalign(0.0)
        .build();
    let bottom = gtk::Box::new(gtk::Orientation::Vertical, 6);
    for margin in ["margin-top", "margin-bottom", "margin-start", "margin-end"] {
        bottom.set_property(margin, 12);
    }
    bottom.append(&note);
    bottom.append(&total);
    let cancel = gtk::Button::builder().label("Cancel").build();
    let header = adw::HeaderBar::builder().show_end_title_buttons(false).show_start_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&apply);
    let view = adw::ToolbarView::builder()
        .content(&gtk::ScrolledWindow::builder().child(&list).vexpand(true).build())
        .build();
    view.add_top_bar(&header);
    view.add_bottom_bar(&bottom);
    let dialog = adw::Dialog::builder()
        .title("Folders on This Computer")
        .child(&view)
        .content_width(460)
        .content_height(540)
        .build();

    let (told, answer) = futures_channel::oneshot::channel();
    let told = Rc::new(RefCell::new(Some(told)));
    let say = move |applied: bool| {
        if let Some(told) = told.take() {
            let _ = told.send(applied);
        }
    };
    apply.connect_clicked(clone!(
        #[weak]
        dialog,
        #[strong]
        say,
        move |_| {
            say(true);
            dialog.close();
        }
    ));
    cancel.connect_clicked(clone!(
        #[weak]
        dialog,
        move |_| _ = dialog.close()
    ));
    dialog.connect_closed(move |_| say(false));
    dialog.present(Some(parent));
    let applied = answer.await.unwrap_or(false);
    applied.then(|| chosen.borrow().clone())
}

fn has_one_of(folders: &[Branch], left_out: &BTreeSet<String>) -> bool {
    folders.iter().any(|folder| left_out.contains(&folder.id) || has_one_of(&folder.inside, left_out))
}
