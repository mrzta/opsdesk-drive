//! The account, its devices and its space. For the admin of the server also the people on it.

use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::Rc,
    sync::Arc,
};

use adw::prelude::*;
use drive_desktop::{
    account::{TwoStepSetup, TwoStepStatus},
    session::Session,
    sign_in::password_problem,
    words::{in_lines, plain},
    DeviceSummary, DriveClient, DriveError, RetentionSettings, UsageSummary,
};
use gtk::glib::{self, clone};

use crate::{
    device_link, dialogs,
    form::{choice, chosen, copy_button, leads_on, page_of, refill, to_keep, Form},
    pictures::to_scan,
    server_pages::ServerPages,
    sync_folder::SyncPage,
    when, work,
    window::Ui,
};

pub enum Wish {
    /// The way in is another one now.
    Renewed(Session),
    /// The account is gone.
    Left(&'static str),
    /// Something that the drive on screen shows.
    Changed,
}

pub struct Preferences {
    pub dialog: adw::PreferencesDialog,
    drive: RefCell<Arc<DriveClient>>,
    session: RefCell<Session>,
    wish: OnceCell<Box<dyn Fn(Wish)>>,
    /// The server is changing the way in, so the one before may not work any more.
    renewing: Cell<bool>,
    /// Whether files are on their way, which a new password would stop.
    is_transferring: Box<dyn Fn() -> bool>,

    two_step: adw::ActionRow,
    status: RefCell<Option<TwoStepStatus>>,
    devices: adw::PreferencesGroup,
    device_rows: RefCell<Vec<adw::ActionRow>>,
    space: adw::PreferencesGroup,
    keep_versions: adw::ComboRow,
    keep_trash: adw::ComboRow,
    keeping: Cell<Option<(usize, usize)>>,
    /// The app itself changes the two lines above.
    filling: Cell<bool>,
    saving: Cell<bool>,
    /// The last problem that was shown, as without a connection all of them are the same.
    said: RefCell<String>,
    server: OnceCell<Rc<ServerPages>>,
    folder: Rc<SyncPage>,
    /// Those on screen, which nothing else keeps.
    forms: RefCell<Vec<Rc<Form>>>,
}

/// In days, and `None` is for ever.
const VERSIONS: [(Option<u32>, &str); 4] =
    [(Some(30), "30 days"), (Some(90), "90 days"), (Some(365), "1 year"), (None, "Always")];
const TRASH: [(Option<u32>, &str); 3] = [(Some(30), "30 days"), (Some(90), "90 days"), (None, "Always")];

impl Preferences {
    pub fn open(
        ui: &Rc<Ui>,
        drive: Arc<DriveClient>,
        session: Session,
        usage: Option<&UsageSummary>,
        folder: Rc<SyncPage>,
        is_transferring: impl Fn() -> bool + 'static,
        wish: impl Fn(Wish) + 'static,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            dialog: adw::PreferencesDialog::builder().title("Preferences").search_enabled(false).build(),
            drive: RefCell::new(drive),
            session: RefCell::new(session),
            wish: OnceCell::new(),
            renewing: Cell::new(false),
            is_transferring: Box::new(is_transferring),
            two_step: leads_on("Two-Step Sign-In", ""),
            status: RefCell::default(),
            devices: adw::PreferencesGroup::builder()
                .title("Devices")
                .description("A device that you sign out asks for the password again. Files that are on it stay there.")
                .build(),
            device_rows: RefCell::default(),
            space: adw::PreferencesGroup::new(),
            keep_versions: choice("Earlier versions of files", VERSIONS.map(|one| one.1), 0),
            keep_trash: choice("Files in Trash", TRASH.map(|one| one.1), 0),
            keeping: Cell::new(None),
            filling: Cell::new(false),
            saving: Cell::new(false),
            said: RefCell::default(),
            server: OnceCell::new(),
            folder,
            forms: RefCell::default(),
        });
        let _ = this.wish.set(Box::new(wish));
        this.dialog.add(&this.account_page());
        this.dialog.add(&this.folder.page);
        this.dialog.add(&this.space_page());
        if usage.is_some_and(|usage| usage.is_admin == Some(true)) {
            let server = ServerPages::new(&this);
            for page in server.pages() {
                this.dialog.add(page);
            }
            server.load();
            let _ = this.server.set(server);
        }
        if let Some(usage) = usage {
            this.show_space(usage);
        }
        this.dialog.present(Some(&ui.window));
        this.load_all();
        this
    }

    fn wish(&self, wish: Wish) {
        if let Some(tell) = self.wish.get() {
            tell(wish);
        }
    }

    pub fn session(&self) -> Session {
        self.session.borrow().clone()
    }

    pub fn say(&self, text: &str) {
        self.dialog.add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }

    /// Asks the server and shows what it said, or why not.
    pub fn load<T: Send + 'static>(
        self: &Rc<Self>,
        ask: impl FnOnce(&DriveClient, &Session) -> Result<T, DriveError> + Send + 'static,
        show: impl FnOnce(&Rc<Self>, T) + 'static,
    ) {
        let (drive, session) = (self.drive.borrow().clone(), self.session());
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let found = work::run(move || ask(&drive, &session)).await;
            let Some(this) = this.upgrade() else { return };
            match found {
                Ok(found) => {
                    this.said.take();
                    show(&this, found);
                }
                Err(error) => {
                    let why = plain(&error);
                    if this.said.replace(why.clone()) != why {
                        this.say(&why);
                    }
                }
            }
        });
    }

    /// For a form that changes something on the server.
    pub fn ask<T: Send + 'static>(
        self: &Rc<Self>,
        form: &Rc<Form>,
        ask: impl FnOnce(&DriveClient, &Session) -> Result<T, String> + Send + 'static,
        then: impl FnOnce(&Rc<Self>, T) + 'static,
    ) {
        let (drive, session) = (self.drive.borrow().clone(), self.session());
        let this = Rc::downgrade(self);
        form.ask(
            move || ask(&drive, &session),
            move |found| {
                if let Some(this) = this.upgrade() {
                    then(&this, found);
                }
            },
        );
    }

    fn load_all(self: &Rc<Self>) {
        self.load(|_, session| session.two_step(), Self::show_two_step);
        self.load(|drive, _| drive.list_devices(), Self::show_devices);
        self.load(|drive, _| drive.get_retention(), |this, found| this.show_keeping(&found));
        self.load(|drive, _| drive.get_usage(), |this, usage| this.show_space(&usage));
    }

    pub fn is_renewing(&self) -> bool {
        self.renewing.get()
    }

    /// Goes on with another password or other keys.
    pub fn renewed(self: &Rc<Self>, session: Session, drive: Arc<DriveClient>) {
        self.renewing.set(false);
        self.session.replace(session);
        self.drive.replace(drive);
        self.load_all();
    }

    // --- The account ---

    fn account_page(self: &Rc<Self>) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::builder().title("Account").icon_name("avatar-default-symbolic").build();
        let who = adw::PreferencesGroup::new();
        who.add(&fact("Signed in as", &self.session().username));
        who.add(&fact("Server", &self.session().shown_server()));
        page.add(&who);

        let ways = adw::PreferencesGroup::builder().title("Signing In").build();
        let password = leads_on("Change Password", "");
        self.on(&password, |this| this.password_page(false));
        ways.add(&password);
        self.on(&self.two_step, Self::two_step_page);
        ways.add(&self.two_step);
        let key = leads_on("Recovery Key", "The only way back into your files if you forget your password");
        self.on(&key, Self::key_page);
        ways.add(&key);
        page.add(&ways);

        let add = gtk::Button::builder().label("Add").valign(gtk::Align::Center).tooltip_text("Add a device").build();
        add.add_css_class("flat");
        add.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                let after = Rc::downgrade(&this);
                let drive = this.drive.borrow().clone();
                device_link::let_in(&this.dialog, drive, this.session().username, move |what| {
                    if let Some(this) = after.upgrade() {
                        this.say(what);
                        this.load(|drive, _| drive.list_devices(), Self::show_devices);
                    }
                });
            }
        ));
        self.devices.set_header_suffix(Some(&add));
        page.add(&self.devices);
        let end = adw::PreferencesGroup::new();
        let lost = leads_on("I Lost a Device", "Lock it out, so that it can't open anything new");
        self.on(&lost, |this| this.password_page(true));
        end.add(&lost);
        let delete = leads_on("Delete My Account", "With all files, for good");
        delete.add_css_class("error");
        self.on(&delete, Self::delete_page);
        end.add(&delete);
        page.add(&end);
        page
    }

    pub fn on(self: &Rc<Self>, row: &adw::ActionRow, run: impl Fn(&Rc<Self>) + 'static) {
        row.connect_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| run(&this)
        ));
    }

    /// What the button of a form does.
    pub fn on_go(self: &Rc<Self>, form: &Rc<Form>, run: impl Fn(&Rc<Self>, &Rc<Form>) + 'static) {
        form.button.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            form,
            move |_| run(&this, &form)
        ));
    }

    /// Keeps the form, and the secrets that are typed into it, only as long as its page is there.
    pub fn show_form(self: &Rc<Self>, form: Rc<Form>, first: &impl IsA<gtk::Widget>) {
        let first = first.clone();
        form.page.connect_shown(move |_| {
            first.grab_focus();
        });
        form.page.connect_hidden(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                // Later, as a page that goes for good is taken out only then. One below another stays.
                glib::idle_add_local_once(move || this.forms.borrow_mut().retain(|form| form.page.parent().is_some()));
            }
        ));
        // What the server says may be a new way in or a key that is shown once, so nobody may miss it.
        form.connect_busy(clone!(
            #[weak(rename_to = dialog)]
            self.dialog,
            move |busy| dialog.set_can_close(!busy)
        ));
        self.dialog.push_subpage(&form.page);
        self.forms.borrow_mut().push(form);
    }

    /// Another password. For a lost device also other keys, and then the recovery key is a new one.
    fn password_page(self: &Rc<Self>, lost: bool) {
        let old = adw::PasswordEntryRow::builder().title("Current password").build();
        let new = adw::PasswordEntryRow::builder().title("New password").build();
        let again = adw::PasswordEntryRow::builder().title("New password again").build();
        let fields: [&gtk::Widget; 3] = [old.upcast_ref(), new.upcast_ref(), again.upcast_ref()];
        let form = if lost {
            Form::new(
                "I Lost a Device",
                "This signs out every other device and gives your drive new keys and a new password. The lost \
                 device can't open anything that you add from now on.\n\nFiles that are here already keep their old \
                 keys until they change. You get a new recovery key, and the links of file requests stop working.",
                "Lock It Out",
                &fields,
            )
        } else {
            Form::new(
                "Change Password",
                "Your other devices are signed out and need the new password. Your files and your recovery key \
                 stay as they are.",
                "Change Password",
                &fields,
            )
        };
        for entry in [&new, &again] {
            entry.connect_changed(clone!(
                #[weak]
                form,
                #[weak]
                new,
                #[weak]
                again,
                move |_| form.show_problem(password_problem(&new.text(), &again.text()))
            ));
        }
        self.on_go(&form, clone!(
            #[weak]
            old,
            #[weak]
            new,
            #[weak]
            again,
            move |this, form| {
                let (before, wanted, twice) = (old.text().to_string(), new.text().to_string(), again.text().to_string());
                for (entry, text) in [(&old, &before), (&new, &wanted), (&again, &twice)] {
                    if text.is_empty() {
                        entry.grab_focus();
                        return;
                    }
                }
                if let Some(problem) = password_problem(&wanted, &twice) {
                    return form.show_problem(Some(problem));
                }
                if (this.is_transferring)() {
                    return form.show_problem(Some("Wait until your uploads and downloads are finished."));
                }
                let renew = move |session: &Session| {
                    if !lost {
                        return Ok((session.change_password(&before, &wanted)?, None));
                    }
                    let session = session.lock_lost_device_out(&before, &wanted)?;
                    let key = session.new_recovery_key(&wanted);
                    Ok::<_, String>((session, Some(key)))
                };
                this.renewing.set(true);
                let shown = Rc::downgrade(form);
                this.ask(
                    form,
                    move |_, session| Ok(renew(session)),
                    move |this, renewed| {
                        let (session, key) = match renewed {
                            Ok(renewed) => renewed,
                            Err(why) => {
                                this.renewing.set(false);
                                if let Some(form) = shown.upgrade() {
                                    form.show_problem(Some(&why));
                                }
                                return;
                            }
                        };
                        this.session.replace(session.clone());
                        this.wish(Wish::Renewed(session));
                        this.dialog.pop_subpage();
                        match key {
                            None => this.say("Password changed. Your other devices were signed out."),
                            Some(Ok(key)) => {
                                this.say("The lost device is locked out");
                                this.show_key(&key);
                            }
                            Some(Err(_)) => this.say("The device is locked out. Now make a new recovery key."),
                        }
                    },
                );
            }
        ));
        self.show_form(form, &old);
    }

    fn key_page(self: &Rc<Self>) {
        let password = adw::PasswordEntryRow::builder().title("Your password").build();
        let form = Form::new(
            "Recovery Key",
            "With this key you can choose a new password if you forget yours. Without it nobody can open your \
             files then, not even the admin of the server.\n\nA new key replaces the one that you have.",
            "Make a New Key",
            &[password.upcast_ref()],
        );
        self.on_go(&form, clone!(
            #[weak]
            password,
            move |this, form| {
                let typed = password.text().to_string();
                if typed.is_empty() {
                    password.grab_focus();
                    return;
                }
                this.ask(form, move |_, session| session.new_recovery_key(&typed), |this, key| {
                    this.dialog.pop_subpage();
                    this.show_key(&key);
                });
            }
        ));
        self.show_form(form, &password);
    }

    fn show_key(&self, key: &str) {
        self.show_once(
            "Write Down Your Recovery Key",
            "Keep it on paper, in a safe place. It is shown only now, and an earlier one no longer works.",
            &[key],
            "Copy the Key",
            "I Wrote It Down",
        );
    }

    /// Something secret that is not shown again.
    fn show_once(&self, title: &str, about: &str, lines: &[&str], copy: &'static str, done: &str) {
        let text = lines.join("\n");
        let column = gtk::Box::new(gtk::Orientation::Vertical, 12);
        column.append(&gtk::Label::builder().label(about).wrap(true).justify(gtk::Justification::Center).build());
        column.append(&to_keep(&lines.iter().map(|line| in_lines(line)).collect::<Vec<_>>().join("\n")));
        column.append(&copy_button(copy, move || text.clone()));
        let done = gtk::Button::builder().label(done).halign(gtk::Align::Center).css_classes(["pill", "suggested-action"]).build();
        done.connect_clicked(clone!(
            #[weak(rename_to = dialog)]
            self.dialog,
            move |_| {
                dialog.pop_subpage();
            }
        ));
        column.append(&done);
        let header = adw::HeaderBar::new();
        let page = adw::NavigationPage::builder().title(title).child(&page_of(&header, &column)).can_pop(false).build();
        page.connect_shown(move |_| {
            done.grab_focus();
        });
        self.dialog.push_subpage(&page);
    }

    // --- The code from an authenticator app ---

    fn show_two_step(self: &Rc<Self>, status: TwoStepStatus) {
        let text = match (status.enabled, status.backup_codes_remaining) {
            (false, _) => "Off. Your password is enough to sign in.".to_string(),
            (true, 1) => "On. You have 1 backup code left.".to_string(),
            (true, count) => format!("On. You have {count} backup codes left."),
        };
        self.two_step.set_subtitle(&text);
        self.status.replace(Some(status));
    }

    fn two_step_page(self: &Rc<Self>) {
        // Not known yet, or there was no connection.
        let Some(status) = self.status.borrow().clone() else {
            return self.load(|_, session| session.two_step(), |this, status| {
                this.show_two_step(status);
                this.two_step_page();
            });
        };
        let password = adw::PasswordEntryRow::builder().title("Your password").build();
        if !status.enabled {
            let form = Form::new(
                "Two-Step Sign-In",
                "Signing in then also asks for a code from an authenticator app on your phone, so that a stolen \
                 password alone is not enough.",
                "Set Up",
                &[password.upcast_ref()],
            );
            self.on_go(&form, clone!(
                #[weak]
                password,
                move |this, form| {
                    let typed = password.text().to_string();
                    if typed.is_empty() {
                        password.grab_focus();
                        return;
                    }
                    this.ask(form, move |_, session| session.begin_two_step(&typed), |this, setup| {
                        this.dialog.pop_subpage();
                        this.scan_page(&setup);
                    });
                }
            ));
            return self.show_form(form, &password);
        }
        let code = adw::EntryRow::builder().title("Code from the app, or a backup code").build();
        code.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
        let form = Form::new(
            "Two-Step Sign-In",
            "It is on. Signing in asks for your password and a code from your authenticator app.",
            "Turn Off",
            &[password.upcast_ref(), code.upcast_ref()],
        );
        form.is_dangerous();
        self.on_go(&form, clone!(
            #[weak]
            password,
            #[weak]
            code,
            move |this, form| {
                let (typed, number) = (password.text().to_string(), code.text().to_string());
                if typed.is_empty() || number.trim().is_empty() {
                    if typed.is_empty() { password.grab_focus() } else { code.grab_focus() };
                    return;
                }
                this.ask(form, move |_, session| session.end_two_step(&typed, &number), |this, ()| {
                    this.dialog.pop_subpage();
                    this.say("Two-step sign-in is off");
                    this.load(|_, session| session.two_step(), Self::show_two_step);
                });
            }
        ));
        self.show_form(form, &password);
    }

    fn scan_page(self: &Rc<Self>, setup: &TwoStepSetup) {
        let code = adw::EntryRow::builder().title("Code that the app shows").build();
        code.set_input_purpose(gtk::InputPurpose::Digits);
        let form = Form::new(
            "Scan This Code",
            "Scan it with an authenticator app on your phone, or type the key below into the app.",
            "Turn On",
            &[code.upcast_ref()],
        );
        let key = to_keep(&setup.secret_base32);
        form.add_above(&key);
        if let Some(code) = to_scan(&setup.otpauth_uri, "The code to scan. The key below it says the same.") {
            form.add_above(&code);
        }
        self.on_go(&form, clone!(
            #[weak]
            code,
            move |this, form| {
                let typed = code.text().to_string();
                if typed.trim().is_empty() {
                    code.grab_focus();
                    return;
                }
                this.ask(form, move |_, session| session.finish_two_step(&typed), |this, codes| {
                    this.dialog.pop_subpage();
                    let lines: Vec<&str> = codes.iter().map(String::as_str).collect();
                    this.show_once(
                        "Your Backup Codes",
                        "Two-step sign-in is on. If you lose your phone, each of these codes lets you in once. They are \
                         shown only now.",
                        &lines,
                        "Copy the Codes",
                        "I Saved Them",
                    );
                    this.load(|_, session| session.two_step(), Self::show_two_step);
                });
            }
        ));
        self.show_form(form, &code);
    }

    // --- Devices ---

    fn show_devices(self: &Rc<Self>, devices: Vec<DeviceSummary>) {
        refill(&self.devices, || self.list_devices(devices));
    }

    fn list_devices(self: &Rc<Self>, mut devices: Vec<DeviceSummary>) {
        for row in self.device_rows.take() {
            self.devices.remove(&row);
        }
        let used = |device: &DeviceSummary| device.last_used_at.unwrap_or(device.created_at);
        devices.sort_by_key(|device| (!device.is_current, std::cmp::Reverse(used(device))));
        for device in devices {
            let name = match (&device.name, &device.platform) {
                (Some(name), Some(platform)) => format!("{name} ({platform})"),
                (Some(name), None) => name.clone(),
                (None, Some(platform)) => platform.clone(),
                (None, None) => "A device without a name".to_string(),
            };
            let about = if device.is_current {
                "This computer".to_string()
            } else {
                format!("Last used {}", when::moment(used(&device)))
            };
            let row = adw::ActionRow::builder().title(&name).subtitle(about).use_markup(false).build();
            if !device.is_current {
                let out = gtk::Button::builder()
                    .label("Sign Out")
                    .valign(gtk::Align::Center)
                    .tooltip_text(format!("Sign out {name}"))
                    .css_classes(["flat"])
                    .build();
                out.connect_clicked(clone!(
                    #[weak(rename_to = this)]
                    self,
                    move |button| {
                        // Its line, as a grey button loses the focus.
                        if let Some(row) = button.ancestor(adw::ActionRow::static_type()) {
                            row.grab_focus();
                        }
                        button.set_sensitive(false);
                        let (id, button) = (device.device_id.clone(), button.clone());
                        this.load(
                            // Also what changed meanwhile, if it did not work.
                            move |drive, _| Ok((drive.sign_out_device(id), drive.list_devices().ok())),
                            move |this, (done, devices)| {
                                this.say(&done.map_or_else(|error| plain(&error), |()| "Device signed out".to_string()));
                                match devices {
                                    Some(devices) => this.show_devices(devices),
                                    None => button.set_sensitive(true),
                                }
                            },
                        );
                    }
                ));
                row.add_suffix(&out);
            }
            self.devices.add(&row);
            self.device_rows.borrow_mut().push(row);
        }
    }

    // --- The end ---

    fn delete_page(self: &Rc<Self>) {
        let password = adw::PasswordEntryRow::builder().title("Your password").build();
        let form = Form::new(
            "Delete My Account",
            "Your account and everything in it are deleted from the server: files, photos, earlier versions, Trash \
             and links. Shared folders that are yours go too, for everybody in them. Nobody can bring them back. \
             Save what you want to keep first.\n\nIf the server makes \
             backups, encrypted copies there are deleted as those get too old, usually after 30 days.",
            "Delete Everything…",
            &[password.upcast_ref()],
        );
        form.is_dangerous();
        self.on_go(&form, clone!(
            #[weak]
            password,
            move |this, form| {
                let typed = password.text().to_string();
                if typed.is_empty() {
                    password.grab_focus();
                    return;
                }
                let (this, form) = (this.clone(), form.clone());
                glib::spawn_future_local(async move {
                    let text = "Your account, files and photos are deleted from the server for good.";
                    if dialogs::confirm(&this.dialog, "Delete Everything?", text, "Delete Everything").await {
                        this.ask(&form, move |_, session| session.delete_account(&typed), |this, ()| {
                            this.dialog.force_close();
                            this.wish(Wish::Left("Your account was deleted."));
                        });
                    }
                });
            }
        ));
        self.show_form(form, &password);
    }

    // --- Space ---

    fn space_page(self: &Rc<Self>) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::builder().title("Storage").icon_name("drive-harddisk-symbolic").build();
        page.add(&self.space);
        let keep = adw::PreferencesGroup::builder()
            .title("How Long to Keep")
            .description("After that they are deleted for good.")
            .build();
        for row in [&self.keep_versions, &self.keep_trash] {
            row.set_sensitive(false);
            keep.add(row);
            row.connect_selected_notify(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.keep()
            ));
        }
        page.add(&keep);
        page
    }

    fn show_space(&self, usage: &UsageSummary) {
        // A group has no way to take out all of its lines at once.
        while let Some(row) = first_row(&self.space) {
            self.space.remove(&row);
        }
        // What the server tells the one who manages it.
        for text in &usage.warnings {
            let row = adw::ActionRow::builder().title(text).use_markup(false).build();
            row.add_prefix(&gtk::Image::builder().icon_name("dialog-warning-symbolic").css_classes(["warning"]).build());
            self.space.add(&row);
        }
        let count = |count: u64, one: &str, many: &str| if count == 1 { format!("1 {one}") } else { format!("{count} {many}") };
        let files = format!("{} in {}", count(usage.file_count, "file", "files"), count(usage.folder_count, "folder", "folders"));
        self.space.add(&fact("Used", &format!("{} · {files}", glib::format_size(usage.used_bytes))));
        self.space.add(&fact("Earlier versions and Trash", &glib::format_size(usage.reclaimable_bytes)));
        if let Some(limit) = usage.limit_bytes {
            self.space.add(&fact("Your limit", &glib::format_size(limit)));
        } else if usage.free_bytes > 0 {
            self.space.add(&fact("Free on the server", &glib::format_size(usage.free_bytes)));
        }
        let backups = match (usage.backups_on, usage.last_backup_at) {
            (Some(true), Some(at)) => format!("On. The last one was made {}.", when::moment(at / 1000)),
            (Some(true), None) => "On, but none was made yet".to_string(),
            (Some(false), _) => "Off".to_string(),
            (None, _) => return,
        };
        self.space.add(&fact("Backups of the server", &backups));
    }

    fn show_keeping(&self, found: &RetentionSettings) {
        let at = |days: Option<u32>, all: &[(Option<u32>, &str)]| all.iter().position(|one| one.0 == days).unwrap_or(0);
        self.show_kept((at(found.versions_days, &VERSIONS), at(found.trash_days, &TRASH)));
    }

    fn show_kept(&self, now: (usize, usize)) {
        self.keeping.set(Some(now));
        self.filling.set(true);
        for (row, at) in [(&self.keep_versions, now.0), (&self.keep_trash, now.1)] {
            row.set_selected(u32::try_from(at).unwrap_or(0));
            row.set_sensitive(true);
        }
        self.filling.set(false);
    }

    fn keep(self: &Rc<Self>) {
        let wanted = (chosen(&self.keep_versions), chosen(&self.keep_trash));
        let Some(before) = self.keeping.get().filter(|before| *before != wanted) else { return };
        if self.filling.get() || self.saving.replace(true) {
            return;
        }
        self.load(
            move |drive, _| {
                let saved = drive.set_retention(VERSIONS[wanted.0].0, TRASH[wanted.1].0);
                Ok((saved.is_ok(), saved.or_else(|_| drive.get_retention()).ok()))
            },
            move |this, (saved, now)| {
                this.saving.set(false);
                let latest = (chosen(&this.keep_versions), chosen(&this.keep_trash));
                if saved && latest != wanted {
                    // Something else was chosen meanwhile.
                    this.keeping.set(Some(wanted));
                    return this.keep();
                }
                match now {
                    Some(now) => this.show_keeping(&now),
                    None => this.show_kept(before),
                }
                this.say(if saved { "Saved" } else { "That could not be saved" });
                this.wish(Wish::Changed);
            },
        );
    }
}

/// A line that only says something.
pub fn fact(title: &str, text: &str) -> adw::ActionRow {
    adw::ActionRow::builder()
        .title(title)
        .subtitle(text)
        .subtitle_selectable(true)
        .css_classes(["property"])
        .use_markup(false)
        .build()
}

/// The first line in a group.
pub fn first_row(group: &adw::PreferencesGroup) -> Option<gtk::Widget> {
    fn find(widget: &gtk::Widget) -> Option<gtk::Widget> {
        if widget.is::<adw::PreferencesRow>() {
            return Some(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(now) = child {
            if let Some(found) = find(&now) {
                return Some(found);
            }
            child = now.next_sibling();
        }
        None
    }
    find(group.upcast_ref())
}
