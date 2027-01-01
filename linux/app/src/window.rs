//! The window, and which of its three parts is on screen: opening, signing in, or the drive.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    pin::pin,
    rc::Rc,
    time::Duration,
};

use adw::prelude::*;
use drive_desktop::{
    copies, keyring,
    leave::{self, Removed},
    places::Places,
    service,
    session::Session,
    settings::Settings,
    sign_in::{FolderLink, Invitation},
    snap::Snap,
    sync::{account_of, known_folders, Choices},
};
use futures_channel::oneshot;
use futures_util::future::{select, Either};
use gtk::{
    gio,
    glib::{self, clone},
};

use crate::{
    dialogs, drive_page::DrivePage, paths, sign_in_pages::SignInPages, work, APP_NAME,
};

/// What all pages need.
pub struct Ui {
    pub window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    /// The last message with a button.
    offer: RefCell<Option<adw::Toast>>,
    pub places: Places,
    pub settings: RefCell<Settings>,
}

impl Ui {
    pub fn say(&self, text: &str) {
        self.toasts.add_toast(toast(text));
    }

    /// With a button.
    pub fn say_with(&self, text: &str, button: &str, clicked: impl Fn() + 'static) {
        let toast = toast(text);
        toast.set_button_label(Some(button));
        toast.connect_button_clicked(move |_| clicked());
        // What was done before that is no longer what the person thinks of.
        if let Some(before) = self.offer.replace(Some(toast.clone())) {
            before.dismiss();
        }
        self.toasts.add_toast(toast);
    }

    /// Losing these costs little, so a full disk is no reason to bother anybody.
    pub fn store_settings(&self) {
        let _ = self.settings.borrow().store(&self.places.settings());
    }
}

fn toast(text: &str) -> adw::Toast {
    // Names can hold signs that would otherwise count as formatting.
    adw::Toast::builder().title(text).use_markup(false).build()
}

/// The person decided not to sign out.
struct Stays;

/// The desktop's list of recent files names what was opened from the drive.
fn forget_recent(folders: &[PathBuf]) {
    let recent = gtk::RecentManager::default();
    for uri in recent.items().iter().map(gtk::RecentInfo::uri) {
        let path = gio::File::for_uri(&uri).path();
        if path.is_some_and(|path| folders.iter().any(|folder| path.starts_with(folder))) {
            let _ = recent.remove_item(&uri);
        }
    }
}

pub struct Main {
    ui: Rc<Ui>,
    parts: gtk::Stack,
    sign_in: Rc<SignInPages>,
    drive: Rc<DrivePage>,
    /// Signed in, and on the way to the drive.
    entering: Cell<bool>,
    /// Asked already whether to stop the uploads.
    closing: Cell<bool>,
    /// The drive is being taken off this computer, and the page that says so.
    leaving: Cell<bool>,
    leaving_page: adw::StatusPage,
    /// Ends the question whether to go on with that, if there is one.
    asking: RefCell<Option<oneshot::Sender<()>>>,
    /// The sign-in is in the keyring, as far as the app knows.
    in_keyring: Cell<bool>,
}

pub fn open(app: &adw::Application) -> Rc<Main> {
    let places = paths::places();
    let settings = Settings::load(&places.settings());
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(APP_NAME)
        .icon_name(crate::APP_ID)
        .default_width(settings.width)
        .default_height(settings.height)
        .maximized(settings.maximized)
        .width_request(360)
        .height_request(300)
        .build();
    let parts = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&parts));
    window.set_content(Some(&toasts));

    let ui = Rc::new(Ui { window, toasts, offer: RefCell::default(), places, settings: RefCell::new(settings) });
    let sign_in = SignInPages::new(&ui);
    let drive = DrivePage::new(&ui);
    parts.add_named(&opening(), Some("opening"));
    parts.add_named(sign_in.widget(), Some("sign-in"));
    parts.add_named(drive.widget(), Some("drive"));
    let leaving_page = adw::StatusPage::builder().title("Signing Out").child(&spinner()).build();
    parts.add_named(&waiting(&leaving_page), Some("leaving"));

    let no = || Cell::new(false);
    let main = Rc::new(Main {
        ui,
        parts,
        sign_in,
        drive,
        entering: no(),
        closing: no(),
        leaving: no(),
        leaving_page,
        asking: RefCell::default(),
        in_keyring: no(),
    });
    main.connect();
    main.ui.window.present();
    glib::spawn_future_local(clone!(
        #[strong]
        main,
        async move { main.start().await }
    ));
    main
}

/// Shown while the keyring opens, which can ask for its password.
fn opening() -> gtk::Widget {
    waiting(&spinner())
}

fn spinner() -> gtk::Spinner {
    let spinner = gtk::Spinner::builder().spinning(true).width_request(32).height_request(32).build();
    spinner.set_halign(gtk::Align::Center);
    spinner
}

fn waiting(content: &impl IsA<gtk::Widget>) -> gtk::Widget {
    let view = adw::ToolbarView::builder().content(content).build();
    view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
    view.upcast()
}

impl Main {
    fn connect(self: &Rc<Self>) {
        self.sign_in.connect_done(clone!(
            #[weak(rename_to = main)]
            self,
            move |session| {
                main.entering.set(true);
                glib::spawn_future_local(async move { main.signed_in(session).await });
            }
        ));
        self.drive.connect_left(clone!(
            #[weak(rename_to = main)]
            self,
            move |why| main.signed_out(why)
        ));
        self.drive.connect_renewed(clone!(
            #[weak(rename_to = main)]
            self,
            move |session| {
                glib::spawn_future_local(async move { main.keep(&session).await });
            }
        ));

        let action = |name: &str, run: fn(&Rc<Self>)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(clone!(
                #[weak(rename_to = main)]
                self,
                move |_, _| run(&main)
            ));
            self.ui.window.add_action(&action);
        };
        action("sign-out", |main| {
            let main = main.clone();
            glib::spawn_future_local(async move { main.sign_out().await });
        });
        action("about", |main| dialogs::about(&main.ui.window));
        action("shortcuts", |main| dialogs::shortcuts(&main.ui.window));
        action("close", |main| main.ui.window.close());

        self.ui.window.connect_close_request(clone!(
            // The window holds the whole app, which goes with it.
            #[strong(rename_to = main)]
            self,
            move |_| main.close()
        ));
    }

    pub fn present(&self) {
        self.ui.window.present();
    }

    /// With the desktop's permission to come to the front, which whoever started the app again was given.
    #[cfg(unix)]
    pub fn present_for(&self, token: Option<&str>) {
        if let Some(token) = token {
            self.ui.window.set_startup_id(token);
        }
        self.present();
    }

    /// The link holds what is needed to join, so it is never written anywhere.
    pub fn open_invitation(self: &Rc<Self>, link: &str) {
        if let Some(link) = FolderLink::read(link) {
            return self.open_folder_link(link);
        }
        let Some(invitation) = Invitation::read(link) else {
            return self.ui.say("This invitation is not complete. Open the whole link again.");
        };
        glib::spawn_future_local(clone!(
            #[strong(rename_to = main)]
            self,
            async move {
                // The app may just have started, and not know yet whether somebody is signed in.
                while ["opening", "leaving"].contains(&main.part().as_str())
                    || main.entering.get()
                    || main.sign_in.is_busy()
                {
                    glib::timeout_future(Duration::from_millis(50)).await;
                }
                if main.part() == "drive" || main.sign_in.has_joined() {
                    main.ui.say("You are signed in already. Sign out first, then open the invitation again.");
                } else {
                    main.sign_in.accept(invitation);
                }
            }
        ));
    }

    /// Asks before it joins, as anybody can put such a link on a page.
    fn open_folder_link(self: &Rc<Self>, link: FolderLink) {
        glib::spawn_future_local(clone!(
            #[strong(rename_to = main)]
            self,
            async move {
                while ["opening", "leaving"].contains(&main.part().as_str()) || main.entering.get() {
                    glib::timeout_future(Duration::from_millis(50)).await;
                }
                if main.part() == "drive" {
                    main.drive.join_folder(link).await;
                } else {
                    main.ui.say("Sign in first. Then open the invitation to the shared folder again.");
                }
            }
        ));
    }

    fn part(&self) -> glib::GString {
        self.parts.visible_child_name().unwrap_or_default()
    }

    async fn start(self: &Rc<Self>) {
        // Left behind if the app was stopped the hard way.
        let places = self.ui.places.clone();
        let _ = work::run(move || copies::clear(&places)).await;
        let begun = leave::begun(&self.ui.places);
        match keyring::load().await {
            Ok(Some(session)) => {
                self.in_keyring.set(true);
                if begun.is_some_and(|account| account == account_of(&session)) {
                    // Stopped in the middle of it.
                    return self.take_off(session).await;
                }
                let _ = leave::end(&self.ui.places);
                self.enter(session).await;
            }
            Ok(None) => {
                let problem = match begun {
                    Some(account) => self.forget(account).await,
                    None => None,
                };
                self.show_sign_in(problem.as_deref());
                // Some that were on their way when somebody signed out can have come after that.
                let places = self.ui.places.clone();
                let _ = work::run(move || copies::clear_previews(&places)).await;
            }
            Err(_) => self.show_sign_in(None),
        }
    }

    async fn sign_out(self: &Rc<Self>) {
        let Some(session) = self.drive.session().filter(|_| !self.leaving.get()) else { return };
        let has_folder = !known_folders(&self.ui.places).is_empty();
        let text = leave::first_question(has_folder, Snap::here().is_none());
        if dialogs::confirm(&self.ui.window, "Sign Out?", &text, "Sign Out").await {
            self.take_off(session).await;
        }
    }

    /// Takes the drive off this computer, and then ends the sign-in, which is needed for the first. Also to go on
    /// with that if it was interrupted: then it starts over, as anything can have happened in the meantime.
    async fn take_off(self: &Rc<Self>, session: Session) {
        if self.leaving.replace(true) {
            return;
        }
        self.drive.set_leaving(true);
        match self.remove_drive(&session).await {
            Ok(removed) => self.leave_for_good(&session, removed).await,
            Err(Stays) => {
                if !self.ui.window.is_visible() {
                    self.drive.sync().go_on().await;
                }
                self.leaving.set(false);
                self.drive.set_leaving(false);
                // Unless the app was opened once more in the meantime.
                if !self.ui.window.is_visible() {
                    return self.ui.window.close();
                }
                match self.drive.session() {
                    Some(session) => {
                        self.parts.set_visible_child_name("drive");
                        // Or the keyboard would lead nowhere.
                        self.drive.widget().child_focus(gtk::DirectionType::TabForward);
                        self.drive.sync().enter(&session);
                    }
                    None => self.enter(session).await,
                }
            }
        }
    }

    async fn leave_for_good(self: &Rc<Self>, session: &Session, removed: Removed) {
        let Removed { problem, mut was_at, .. } = removed;
        was_at.push(self.ui.places.cache.clone());
        forget_recent(&was_at);
        let ending = self.drive.sign_out();
        // On a desktop without a keyring, there is nothing in it.
        let is_kept = keyring::forget().await.is_err() && self.in_keyring.get();
        self.in_keyring.set(is_kept);
        let kept = is_kept.then(|| {
            "Your sign-in could not be removed from the keyring of this computer. Open the app once more, and sign out \
             again if it lets you in."
                .to_string()
        });
        let forgotten = self.forget(account_of(session)).await;
        let problems: Vec<String> = [problem, kept, forgotten].into_iter().flatten().collect();
        self.show_sign_in((!problems.is_empty()).then(|| problems.join(" ")).as_deref());
        self.leaving.set(false);
        self.drive.set_leaving(false);
        if !problems.is_empty() {
            // Also if the window was closed in the meantime.
            self.present();
        } else if self.ui.window.is_visible() {
            self.ui.say("Your drive is removed from this computer");
        }
        // Small pictures that were on their way are stored even now, until the server has heard of it.
        if let Some(ending) = ending {
            let _ = ending.await;
        }
        if self.drive.session().is_none() {
            let places = self.ui.places.clone();
            let _ = work::run(move || copies::clear_previews(&places)).await;
        }
        if !self.ui.window.is_visible() {
            // The list of recent files is only written after a moment.
            glib::timeout_future(Duration::from_millis(500)).await;
            self.ui.window.close();
        }
    }

    /// Returns what came of it, or an error if the person decided to stay.
    async fn remove_drive(self: &Rc<Self>, session: &Session) -> Result<Removed, Stays> {
        let page = &self.leaving_page;
        page.set_description(Some("Checking that everything is in your drive…"));
        self.parts.set_visible_child_name("leaving");
        self.drive.sync().hold().await;
        let asking = session.clone();
        // Without an answer, there is no pass either, and the folder stays, which comes next.
        let mut risk = work::run(move || service::look_before_leaving(&asking)).await.unwrap_or_default();
        loop {
            if let Some((title, text)) = risk.question()
                && !self.ask(&title, &text, "Delete and Sign Out").await
            {
                let (places, asking) = (self.ui.places.clone(), session.clone());
                work::run(move || {
                    service::stay(&asking);
                    let _ = leave::end(&places);
                })
                .await;
                return Err(Stays);
            }
            page.set_description(Some("Removing your drive from this computer…"));
            self.drive.stop_transfers();
            // If this does not work, there is only nothing to go on from after a power cut.
            let _ = leave::begin(&self.ui.places, &account_of(session));
            let asking = session.clone();
            let pass = risk.pass.take();
            match work::run(move || service::remove(&asking, pass.as_deref())).await {
                Ok(Removed { ask: Some(ask), .. }) => risk = ask,
                Ok(removed) => return Ok(removed),
                Err(why) => {
                    let sorry = "Files of your drive may be left on this computer, in the folder OpsDesk Drive.";
                    return Ok(Removed { problem: Some(format!("{sorry} {why}")), ..Removed::default() });
                }
            }
        }
    }

    /// Like [`dialogs::confirm`], but closing the window is a no.
    async fn ask(&self, title: &str, text: &str, go: &str) -> bool {
        self.present();
        let (close, closed) = oneshot::channel::<()>();
        self.asking.replace(Some(close));
        let confirm = pin!(dialogs::confirm(&self.ui.window, title, text, go));
        let is_sure = matches!(select(confirm, closed).await, Either::Left((true, _)));
        self.asking.take();
        is_sure
    }

    /// Removes the rest, which works without the sign-in too. Returns what went wrong.
    async fn forget(&self, account: String) -> Option<String> {
        let places = self.ui.places.clone();
        let forgotten = work::run(move || {
            let forgotten = leave::forget(&places, &account);
            if Choices::load(&places).on_for.is_none() {
                service::stop(&places);
            }
            forgotten
        });
        let problem = forgotten.await.err().map(|error| {
            let cache = self.ui.places.cache.display();
            format!("Small pictures or opened files could not be removed from {cache}: {error}.")
        });
        self.ui.settings.borrow_mut().username.clear();
        self.ui.store_settings();
        self.sign_in.forget_name();
        let _ = leave::end(&self.ui.places);
        problem
    }

    fn show_sign_in(&self, why: Option<&str>) {
        self.sign_in.reset(why);
        self.parts.set_visible_child_name("sign-in");
        self.sign_in.focus();
    }

    async fn signed_in(self: &Rc<Self>, session: Session) {
        {
            let mut settings = self.ui.settings.borrow_mut();
            settings.server = session.server.clone();
            settings.username = session.username.clone();
        }
        self.ui.store_settings();
        // Whoever signs in wants their drive here, whatever was left of signing out.
        let _ = leave::end(&self.ui.places);
        self.enter(session.clone()).await;
        self.entering.set(false);
        self.keep(&session).await;
    }

    async fn keep(&self, session: &Session) {
        let is_kept = keyring::store(session).await.is_ok();
        self.in_keyring.set(is_kept);
        if !is_kept {
            self.ui.say("This desktop has no keyring, so you have to sign in at each start");
        }
    }

    async fn enter(self: &Rc<Self>, session: Session) {
        match self.drive.enter(session).await {
            Ok(()) => {
                self.sign_in.reset(None);
                self.parts.set_visible_child_name("drive");
            }
            Err(why) => self.show_sign_in(Some(&why)),
        }
    }

    /// Also if the server has ended the sign-in. That is no reason to remove the folder: after the server was
    /// put back from a backup, it may have the newest files.
    fn signed_out(self: &Rc<Self>, why: Option<&str>) {
        if self.leaving.get() {
            // That looks after everything.
            return;
        }
        self.show_sign_in(why);
        let places = self.ui.places.clone();
        glib::spawn_future_local(async move {
            let _ = keyring::forget().await;
            work::run(move || {
                let _ = copies::clear(&places);
                let _ = copies::clear_previews(&places);
            })
            .await;
        });
    }

    fn close(self: &Rc<Self>) -> glib::Propagation {
        if self.leaving.get() {
            // It goes on without the window, and ends the app when it is done.
            self.ui.window.set_visible(false);
            if let Some(asking) = self.asking.take() {
                let _ = asking.send(());
            }
            return glib::Propagation::Stop;
        }
        if self.drive.is_transferring() && !self.closing.get() {
            let main = self.clone();
            glib::spawn_future_local(async move {
                let sure = dialogs::confirm(
                    &main.ui.window,
                    "Stop and Close?",
                    "Files are still on their way. What is not finished will be missing.",
                    "Stop and Close",
                );
                if sure.await {
                    main.closing.set(true);
                    main.ui.window.close();
                }
            });
            return glib::Propagation::Stop;
        }
        self.drive.stop_transfers();
        {
            let window = &self.ui.window;
            let mut settings = self.ui.settings.borrow_mut();
            settings.maximized = window.is_maximized();
            if !settings.maximized {
                (settings.width, settings.height) = window.default_size();
            }
        }
        self.ui.store_settings();
        let _ = copies::clear(&self.ui.places);
        glib::Propagation::Proceed
    }
}

pub fn set_shortcuts(app: &adw::Application) {
    for (action, keys) in [
        ("win.upload-files", &["<Control>u"][..]),
        ("win.new-folder", &["<Shift><Control>n"]),
        ("win.search", &["<Control>f"]),
        ("win.refresh", &["F5", "<Control>r"]),
        ("win.up", &["<Alt>Up"]),
        ("win.back", &["<Alt>Left"]),
        ("win.show('files')", &["<Alt>1"]),
        ("win.show('photos')", &["<Alt>2"]),
        ("win.show('starred')", &["<Alt>3"]),
        ("win.show('shared')", &["<Alt>4"]),
        ("win.show('trash')", &["<Alt>5"]),
        ("win.show('folders')", &["<Alt>6"]),
        ("win.preferences", &["<Control>comma"]),
        ("win.larger", &["<Control>plus", "<Control>equal", "<Control>KP_Add"]),
        ("win.smaller", &["<Control>minus", "<Control>KP_Subtract"]),
        ("win.shortcuts", &["<Control>question"]),
        ("win.close", &["<Control>w", "<Control>q"]),
    ] {
        app.set_accels_for_action(action, keys);
    }
}
