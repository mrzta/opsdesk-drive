//! The window, and which of its three parts is on screen: opening, signing in, or the drive.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use adw::prelude::*;
use drive_desktop::{copies, keyring, places::Places, session::Session, settings::Settings, sign_in::Invitation};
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

pub struct Main {
    ui: Rc<Ui>,
    parts: gtk::Stack,
    sign_in: Rc<SignInPages>,
    drive: Rc<DrivePage>,
    /// Signed in, and on the way to the drive.
    entering: Cell<bool>,
    /// Asked already whether to stop the uploads.
    closing: Cell<bool>,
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

    let ui = Rc::new(Ui { window, toasts, places, settings: RefCell::new(settings) });
    let sign_in = SignInPages::new(&ui);
    let drive = DrivePage::new(&ui);
    parts.add_named(&opening(), Some("opening"));
    parts.add_named(sign_in.widget(), Some("sign-in"));
    parts.add_named(drive.widget(), Some("drive"));

    let main = Rc::new(Main { ui, parts, sign_in, drive, entering: Cell::new(false), closing: Cell::new(false) });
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
    let spinner = gtk::Spinner::builder().spinning(true).width_request(32).height_request(32).build();
    spinner.set_halign(gtk::Align::Center);
    let view = adw::ToolbarView::builder().content(&spinner).build();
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
            glib::spawn_future_local(async move {
                let text = if main.drive.sync().is_on() {
                    "You need your password to sign in again. Your folder stays on this computer with everything \
                     in it, but is no longer synced."
                } else {
                    "You need your password to sign in again."
                };
                let sure = dialogs::confirm(&main.ui.window, "Sign Out?", text, "Sign Out");
                if sure.await {
                    main.drive.sign_out();
                }
            });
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
        let Some(invitation) = Invitation::read(link) else {
            return self.ui.say("This invitation is not complete. Open the whole link again.");
        };
        glib::spawn_future_local(clone!(
            #[strong(rename_to = main)]
            self,
            async move {
                // The app may just have started, and not know yet whether somebody is signed in.
                while main.part() == "opening" || main.entering.get() || main.sign_in.is_busy() {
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

    fn part(&self) -> glib::GString {
        self.parts.visible_child_name().unwrap_or_default()
    }

    async fn start(self: &Rc<Self>) {
        // Left behind if the app was stopped the hard way.
        let places = self.ui.places.clone();
        let _ = work::run(move || copies::clear(&places)).await;
        match keyring::load().await {
            Ok(Some(session)) => self.enter(session).await,
            Ok(None) | Err(_) => self.show_sign_in(None),
        }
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
        self.enter(session.clone()).await;
        self.entering.set(false);
        self.keep(&session).await;
    }

    async fn keep(&self, session: &Session) {
        if keyring::store(session).await.is_err() {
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

    fn signed_out(self: &Rc<Self>, why: Option<&str>) {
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
        ("win.preferences", &["<Control>comma"]),
        ("win.larger", &["<Control>plus", "<Control>equal", "<Control>KP_Add"]),
        ("win.smaller", &["<Control>minus", "<Control>KP_Subtract"]),
        ("win.shortcuts", &["<Control>question"]),
        ("win.close", &["<Control>w", "<Control>q"]),
    ] {
        app.set_accels_for_action(action, keys);
    }
}
