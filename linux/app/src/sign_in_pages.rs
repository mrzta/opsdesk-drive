//! Signing in: the first page, the code of an authenticator app, and for somebody new their own password
//! and the recovery key.

use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::Rc,
};

use adw::prelude::*;
use drive_desktop::{
    account::{recover, Recovery},
    session::{shown, Session},
    sign_in::{self, Challenge, CodeStep, Details, Invitation, Step, Welcome},
    words::in_lines,
};
use drive_ffi::trust::UnknownCertificate;
use gtk::glib::{self, clone};

use crate::{
    device_link,
    form::{copy_button, to_keep, Form},
    window::Ui,
    work, WEBSITE,
};

pub struct SignInPages {
    ui: Rc<Ui>,
    pages: adw::NavigationView,
    busy: Cell<bool>,
    done: OnceCell<Box<dyn Fn(Session)>>,

    server: adw::EntryRow,
    username: adw::EntryRow,
    password: adw::PasswordEntryRow,
    first: Form,

    code: adw::EntryRow,
    second: Form,
    challenge: RefCell<Option<Rc<Challenge>>>,

    own: adw::PasswordEntryRow,
    again: adw::PasswordEntryRow,
    choosing: Form,
    invited: RefCell<Option<Details>>,

    /// For somebody who opened an invitation: a username too, all on one page.
    name: adw::EntryRow,
    mine: adw::PasswordEntryRow,
    mine_again: adw::PasswordEntryRow,
    joining: Form,
    link: RefCell<Option<Invitation>>,

    /// For a forgotten password.
    who: adw::EntryRow,
    known_key: adw::EntryRow,
    fresh: adw::PasswordEntryRow,
    fresh_again: adw::PasswordEntryRow,
    recovering: Form,

    key: gtk::Label,
    /// Waits until the recovery key is written down.
    waiting: RefCell<Option<Session>>,
}

impl SignInPages {
    pub fn new(ui: &Rc<Ui>) -> Rc<Self> {
        let settings = ui.settings.borrow().clone();
        let server = adw::EntryRow::builder().title("Server address").build();
        server.set_input_purpose(gtk::InputPurpose::Url);
        server.set_text(&shown(&settings.server));
        let username = adw::EntryRow::builder().title("Username or email").text(&settings.username).build();
        for entry in [&server, &username] {
            entry.set_input_hints(gtk::InputHints::NO_SPELLCHECK | gtk::InputHints::LOWERCASE);
        }
        let password = adw::PasswordEntryRow::builder().title("Password").build();
        let first = Form::welcome(
            "sign-in",
            "Welcome to OpsDesk Drive",
            "Your files are encrypted on this computer before they leave it.",
            "Sign In",
            &[server.upcast_ref(), username.upcast_ref(), password.upcast_ref()],
        );
        // Only while there is nothing in it, as it stays above what is typed.
        let example = |server: &adw::EntryRow| {
            let empty = server.text().is_empty();
            server.set_title(if empty { "Server address, such as drive.example.com" } else { "Server address" });
        };
        example(&server);
        server.connect_changed(example);
        let new_here = gtk::Label::builder()
            .label(
                "First time? Open the link of your invitation, or sign in with the starting password from the setup \
                 of your server.",
            )
            .wrap(true)
            .justify(gtk::Justification::Center)
            .margin_top(12)
            .build();
        new_here.add_css_class("dim-label");
        new_here.add_css_class("caption");
        let forgot = gtk::Button::builder().label("Forgot Password?").halign(gtk::Align::Center).build();
        forgot.add_css_class("flat");
        let no_server = gtk::Label::builder()
            .label(format!("No server yet? <a href=\"{WEBSITE}\">See how to set one up</a>"))
            .use_markup(true)
            .wrap(true)
            .css_classes(["caption"])
            .build();
        let with_phone = gtk::Button::builder().label("Sign In With Your Phone").halign(gtk::Align::Center).build();
        with_phone.add_css_class("pill");
        first.add_below(&with_phone);
        first.add_below(&forgot);
        first.add_below(&new_here);
        first.add_below(&no_server);

        let code = adw::EntryRow::builder().title("Code").build();
        code.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
        let second = Form::welcome(
            "code",
            "Enter Your Code",
            "Open your authenticator app and type the code it shows. A backup code works too.",
            "Continue",
            &[code.upcast_ref()],
        );

        let own = adw::PasswordEntryRow::builder().title("Your own password").build();
        let again = adw::PasswordEntryRow::builder().title("The same password again").build();
        let choosing =
            Form::welcome("own-password", "Choose Your Own Password", "", "Use This Password", &[
                own.upcast_ref(),
                again.upcast_ref(),
            ]);

        let name = adw::EntryRow::builder().title("Username").build();
        name.set_input_hints(gtk::InputHints::NO_SPELLCHECK | gtk::InputHints::LOWERCASE);
        let mine = adw::PasswordEntryRow::builder().title("Your own password").build();
        let mine_again = adw::PasswordEntryRow::builder().title("The same password again").build();
        let joining = Form::welcome("invited", "You Are Invited", "", "Join", &[
            name.upcast_ref(),
            mine.upcast_ref(),
            mine_again.upcast_ref(),
        ]);
        joining.detail.set_visible(true);

        let who = adw::EntryRow::builder().title("Username or email").build();
        let known_key = adw::EntryRow::builder().title("Recovery key").build();
        for entry in [&who, &known_key] {
            entry.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
        }
        let fresh = adw::PasswordEntryRow::builder().title("New password").build();
        let fresh_again = adw::PasswordEntryRow::builder().title("New password again").build();
        let recovering = Form::welcome(
            "recover",
            "Forgot Your Password?",
            "The recovery key that you wrote down lets you choose a new password. Your files stay as they are, and \
             your other devices are signed out.",
            "Use This Password",
            &[who.upcast_ref(), known_key.upcast_ref(), fresh.upcast_ref(), fresh_again.upcast_ref()],
        );
        let without = gtk::Label::builder()
            .label("Without the key nobody can open your files, not even the admin of the server.")
            .wrap(true)
            .justify(gtk::Justification::Center)
            .margin_top(12)
            .css_classes(["dim-label", "caption"])
            .build();
        recovering.add_below(&without);

        let key = to_keep("");
        key.set_margin_top(12);

        let pages = adw::NavigationView::new();
        for page in [&first.page, &second.page, &choosing.page, &joining.page, &recovering.page] {
            pages.add(page);
        }
        let this = Rc::new(Self {
            ui: ui.clone(),
            pages,
            busy: Cell::new(false),
            done: OnceCell::new(),
            server,
            username,
            password,
            first,
            code,
            second,
            challenge: RefCell::default(),
            own,
            again,
            choosing,
            invited: RefCell::default(),
            name,
            mine,
            mine_again,
            joining,
            link: RefCell::default(),
            who,
            known_key,
            fresh,
            fresh_again,
            recovering,
            key,
            waiting: RefCell::default(),
        });
        this.pages.add(&this.recovery_page());
        this.connect();
        forgot.connect_clicked(clone!(
            #[weak]
            this,
            move |_| this.forgot()
        ));
        with_phone.connect_clicked(clone!(
            #[weak]
            this,
            move |_| this.sign_in_with_phone()
        ));
        this
    }

    pub fn widget(&self) -> &adw::NavigationView {
        &self.pages
    }

    pub fn connect_done(&self, done: impl Fn(Session) + 'static) {
        let _ = self.done.set(Box::new(done));
    }

    /// Back to the first page, without anything secret in it.
    pub fn reset(&self, why: Option<&str>) {
        for entry in [
            &self.password,
            &self.own,
            &self.again,
            &self.mine,
            &self.mine_again,
            &self.fresh,
            &self.fresh_again,
        ] {
            entry.set_text("");
        }
        self.code.set_text("");
        self.known_key.set_text("");
        self.key.set_text("");
        self.challenge.take();
        self.invited.take();
        self.link.take();
        self.waiting.take();
        self.pages.replace_with_tags(&["sign-in"]);
        self.first.show_problem(why);
    }

    /// For after signing out. The server's address stays.
    pub fn forget_name(&self) {
        self.username.set_text("");
    }

    /// The first field that is still empty.
    pub fn focus(&self) {
        if self.server.text().is_empty() {
            self.server.grab_focus();
        } else if self.username.text().is_empty() {
            self.username.grab_focus();
        } else {
            self.password.grab_focus();
        }
    }

    fn recovery_page(self: &Rc<Self>) -> adw::NavigationPage {
        let form = Form::welcome(
            "recovery-key",
            "Write Down Your Recovery Key",
            "It is the only way back into your files if you forget your password. It is shown only this once.",
            "I Wrote It Down",
            &[],
        );
        form.add_above(&self.key);
        let key = self.key.downgrade();
        form.add_below(&copy_button("Copy the Key", move || key.upgrade().map(|key| key.text().replace('\n', "")).unwrap_or_default()));
        form.button.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if let Some(session) = this.waiting.take() {
                    this.finish(session);
                }
            }
        ));
        // Nobody should lose it by going back.
        form.page.set_can_pop(false);
        form.page
    }

    fn connect(self: &Rc<Self>) {
        macro_rules! on {
            ($run:ident: $($signal:ident($widget:expr)),+) => {$(
                $widget.$signal(clone!(
                    #[weak(rename_to = this)]
                    self,
                    move |_| this.$run()
                ));
            )+};
        }
        on!(sign_in: connect_clicked(self.first.button), connect_entry_activated(self.server),
            connect_entry_activated(self.username), connect_entry_activated(self.password));
        on!(enter_code: connect_clicked(self.second.button), connect_entry_activated(self.code));
        on!(choose_password: connect_clicked(self.choosing.button), connect_entry_activated(self.again));
        on!(check_own: connect_changed(self.own), connect_changed(self.again));
        on!(type_again: connect_entry_activated(self.own));
        on!(join: connect_clicked(self.joining.button), connect_entry_activated(self.name),
            connect_entry_activated(self.mine), connect_entry_activated(self.mine_again));
        on!(check_mine: connect_changed(self.mine), connect_changed(self.mine_again));
        on!(recover: connect_clicked(self.recovering.button), connect_entry_activated(self.who),
            connect_entry_activated(self.known_key), connect_entry_activated(self.fresh),
            connect_entry_activated(self.fresh_again));
        on!(check_fresh: connect_changed(self.fresh), connect_changed(self.fresh_again));
    }

    /// The address with the certificate that the person trusted, as long as it is the same server.
    fn typed_server(&self) -> String {
        let typed = self.server.text().trim().to_string();
        let known = self.ui.settings.borrow().server.clone();
        if !typed.is_empty() && typed == shown(&known) { known } else { typed }
    }

    fn sign_in(self: &Rc<Self>) {
        let details = Details {
            server: self.typed_server(),
            username: self.username.text().to_string(),
            password: self.password.text().to_string(),
        };
        // Who was invited and has only the starting password chooses the username with their own.
        let nameless = details.username.trim().is_empty()
            && !sign_in::has_only_a_starting_password(&details.username, &details.password);
        if details.server.is_empty() || nameless || details.password.is_empty() {
            return self.focus();
        }
        self.link.take();
        self.wait_for(
            |this| &this.first,
            move || sign_in::sign_in(details),
            |this, step| this.go_on(step, Self::sign_in),
        );
    }

    /// Without the password: a code to scan, and a yes on the phone.
    fn sign_in_with_phone(self: &Rc<Self>) {
        let server = self.typed_server();
        if server.is_empty() {
            self.first.show_problem(Some("Type the address of your server first."));
            self.server.grab_focus();
            return;
        }
        self.link.take();
        let asked = server.clone();
        self.wait_for(
            |this| &this.first,
            move || sign_in::ask_with_code(&asked),
            move |this, step| match step {
                CodeStep::Certificate(found) => this.compare(found, Self::sign_in_with_phone),
                CodeStep::Waiting(waiting) => {
                    let after = Rc::downgrade(this);
                    device_link::wait(&this.pages, server, waiting, move |session| {
                        if let Some(this) = after.upgrade() {
                            this.finish(session);
                        }
                    });
                }
            },
        );
    }

    /// `again` asks the server once more, when the person trusts its certificate.
    fn go_on(self: &Rc<Self>, step: Step, again: fn(&Rc<Self>)) {
        match step {
            Step::SignedIn(session) => self.finish(session),
            Step::Code(challenge) => {
                self.challenge.replace(Some(Rc::new(challenge)));
                self.code.set_text("");
                self.second.show_problem(None);
                self.pages.push_by_tag("code");
                self.code.grab_focus();
            }
            Step::OwnPassword(details) if details.username.trim().is_empty() || self.link.borrow().is_some() => {
                self.joining.detail.set_text(&format!(
                    "You get a drive of your own on {}. Choose a password that only you know. Nobody else ever \
                     learns it, not even the server.",
                    shown(&details.server),
                ));
                self.name.set_text(&details.username);
                self.invited.replace(Some(details));
                self.mine.set_text("");
                self.mine_again.set_text("");
                self.joining.show_problem(None);
                self.pages.push_by_tag("invited");
                if self.name.text().is_empty() { self.name.grab_focus() } else { self.mine.grab_focus() };
            }
            Step::OwnPassword(details) => {
                self.choosing.detail.set_text(&format!(
                    "Only this password opens your files. Nobody else ever learns it, not even the server. The \
                     starting password stops working.\n\nYou sign in as {}",
                    details.username.to_lowercase(),
                ));
                self.invited.replace(Some(details));
                self.own.set_text("");
                self.again.set_text("");
                self.pages.push_by_tag("own-password");
                self.own.grab_focus();
            }
            Step::Certificate(found) => self.compare(found, again),
        }
    }

    // --- An invitation ---

    pub fn is_busy(&self) -> bool {
        self.busy.get()
    }

    /// Whether somebody joined just now, and only has to write down the recovery key.
    pub fn has_joined(&self) -> bool {
        self.waiting.borrow().is_some()
    }

    /// With the link of an invitation straight to the choice of a password.
    pub fn accept(self: &Rc<Self>, invitation: Invitation) {
        let on_screen = self.pages.visible_page().and_then(|page| page.tag());
        let is_open = on_screen.is_some_and(|tag| tag == "invited") && *self.link.borrow() == Some(invitation.clone());
        // Clicked twice, what is typed already stays.
        if is_open {
            return;
        }
        self.reset(None);
        self.server.set_text(&invitation.server);
        self.username.set_text(invitation.name.as_deref().unwrap_or_default());
        self.link.replace(Some(invitation));
        self.ask_about_invitation();
    }

    fn ask_about_invitation(self: &Rc<Self>) {
        let Some(invitation) = self.link.borrow().clone() else { return };
        let (server, username) = (self.typed_server(), self.username.text().to_string());
        self.wait_for(
            |this| &this.first,
            move || sign_in::accept(&server, &username, &invitation),
            |this, step| this.go_on(step, Self::ask_about_invitation),
        );
    }

    fn check_mine(&self) {
        self.joining.show_problem(sign_in::password_problem(&self.mine.text(), &self.mine_again.text()));
    }

    fn join(self: &Rc<Self>) {
        let username = self.name.text().trim().to_string();
        if username.is_empty() {
            self.name.grab_focus();
            return self.joining.show_problem(Some("Type a username that you like."));
        }
        let (own, again) = (self.mine.text().to_string(), self.mine_again.text().to_string());
        for (entry, text) in [(&self.mine, &own), (&self.mine_again, &again)] {
            if text.is_empty() {
                entry.grab_focus();
                return;
            }
        }
        if let Some(problem) = sign_in::password_problem(&own, &again) {
            return self.joining.show_problem(Some(problem));
        }
        let Some(invited) = self.invited.borrow().clone() else { return };
        let invited = Details { username, ..invited };
        self.wait_for(
            |this| &this.joining,
            move || sign_in::choose_password(&invited, &own),
            |this, welcome| this.welcome(welcome),
        );
    }

    /// The server made its own certificate. Only the person can tell whether it is the right one.
    fn compare(self: &Rc<Self>, found: UnknownCertificate, go_on: fn(&Rc<Self>)) {
        let title = if found.changed { "The Server's Certificate Changed" } else { "Is This Your Server?" };
        let text = if self.link.borrow().is_some() {
            "This server made its own certificate. Ask the person who invited you, and go on only if they see the \
             same fingerprint."
        } else {
            "This server made its own certificate. Go on only if this fingerprint is the same as the one its \
             installer showed."
        };
        let dialog = adw::AlertDialog::new(Some(title), Some(text));
        let label = gtk::Label::builder()
            .label(&found.fingerprint)
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        label.add_css_class("monospace");
        dialog.set_extra_child(Some(&label));
        dialog.add_responses(&[("cancel", "Cancel"), ("same", "It Is the Same")]);
        dialog.set_close_response("cancel");
        self.busy.set(true);
        glib::spawn_future_local(clone!(
            #[strong(rename_to = this)]
            self,
            async move {
                let answer = dialog.choose_future(Some(&this.ui.window)).await;
                this.busy.set(false);
                if answer == "same" {
                    this.server.set_text(&shown(&found.trusted_address));
                    this.ui.settings.borrow_mut().server = found.trusted_address;
                    go_on(&this);
                }
            }
        ));
    }

    fn enter_code(self: &Rc<Self>) {
        let code = self.code.text().to_string();
        let Some(challenge) = self.challenge.borrow().clone().filter(|_| !code.trim().is_empty()) else {
            return;
        };
        let challenge = Challenge::clone(&challenge);
        self.wait_for(
            |this| &this.second,
            move || sign_in::enter_code(&challenge, &code),
            |this, session| this.finish(session),
        );
    }

    fn type_again(&self) {
        self.again.grab_focus();
    }

    fn check_own(&self) {
        self.choosing.show_problem(sign_in::password_problem(&self.own.text(), &self.again.text()));
    }

    fn choose_password(self: &Rc<Self>) {
        let (own, again) = (self.own.text().to_string(), self.again.text().to_string());
        if own.is_empty() || again.is_empty() || sign_in::password_problem(&own, &again).is_some() {
            return;
        }
        let Some(invited) = self.invited.borrow().clone() else { return };
        self.wait_for(
            |this| &this.choosing,
            move || sign_in::choose_password(&invited, &own),
            |this, welcome| this.welcome(welcome),
        );
    }

    fn welcome(self: &Rc<Self>, welcome: Welcome) {
        match welcome.recovery_key {
            Ok(key) => {
                self.key.set_text(&in_lines(&key));
                self.waiting.replace(Some(welcome.session));
                self.pages.push_by_tag("recovery-key");
                // As the first thing to go to, all of it would be marked.
                glib::idle_add_local_once(clone!(
                    #[weak(rename_to = this)]
                    self,
                    move || this.key.select_region(0, 0)
                ));
            }
            Err(why) => {
                self.finish(welcome.session);
                self.ui.say(&format!("You are signed in, but have no recovery key yet. {why}"));
            }
        }
    }

    // --- A forgotten password ---

    fn forgot(&self) {
        if self.server.text().trim().is_empty() {
            self.first.show_problem(Some("Type the address of your server first."));
            self.server.grab_focus();
            return;
        }
        self.first.show_problem(None);
        self.who.set_text(&self.username.text());
        self.recovering.show_problem(None);
        self.pages.push_by_tag("recover");
        if self.who.text().is_empty() { self.who.grab_focus() } else { self.known_key.grab_focus() };
    }

    fn check_fresh(&self) {
        self.recovering.show_problem(sign_in::password_problem(&self.fresh.text(), &self.fresh_again.text()));
    }

    fn recover(self: &Rc<Self>) {
        let fields: [&gtk::Editable; 4] =
            [self.who.upcast_ref(), self.known_key.upcast_ref(), self.fresh.upcast_ref(), self.fresh_again.upcast_ref()];
        if let Some(empty) = fields.iter().find(|field| field.text().trim().is_empty()) {
            empty.grab_focus();
            return;
        }
        let [who, key, fresh, again] = fields.map(|field| field.text().to_string());
        if let Some(problem) = sign_in::password_problem(&fresh, &again) {
            return self.recovering.show_problem(Some(problem));
        }
        let server = self.typed_server();
        self.wait_for(
            |this| &this.recovering,
            move || recover(&server, &who, &key, &fresh),
            |this, recovery| match recovery {
                Recovery::Certificate(found) => this.compare(found, Self::recover),
                Recovery::Done(session, changed) => {
                    this.finish(session);
                    this.ui.say(&changed);
                }
            },
        );
    }

    fn finish(&self, session: Session) {
        if let Some(done) = self.done.get() {
            done(session);
        }
    }

    /// Asks the server without holding up the window. Only one question at a time.
    fn wait_for<T: Send + 'static>(
        self: &Rc<Self>,
        form: fn(&Self) -> &Form,
        ask: impl FnOnce() -> Result<T, String> + Send + 'static,
        then: impl FnOnce(&Rc<Self>, T) + 'static,
    ) {
        if self.busy.replace(true) {
            return;
        }
        form(self).show_problem(None);
        form(self).set_busy(true);
        let this = self.clone();
        glib::spawn_future_local(async move {
            let answer = work::run(ask).await;
            this.busy.set(false);
            form(&this).set_busy(false);
            match answer {
                Ok(found) => then(&this, found),
                Err(why) => form(&this).show_problem(Some(&why)),
            }
        });
    }
}
