//! For the admin of a server: the people on it, and how it is doing.

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

use adw::prelude::*;
use drive_desktop::{
    people::{email_problem, limit_from, limit_text, mail_problem, message, name_of, standing, warning, wrong_sign_ins, Standing},
    words::plain,
    Invitation, MailSettings, PersonSummary, ServerStats,
};
use gtk::glib::{self, clone};

use crate::{
    dialogs,
    form::{boxed_list, choice, chosen, copy_button, leads_on, one_line, page_of, refill, Form},
    pictures::to_scan,
    preferences::{fact, first_row, Preferences},
    share_dialogs::or_scan,
    when,
};

pub struct ServerPages {
    preferences: Weak<Preferences>,
    people_page: adw::PreferencesPage,
    server_page: adw::PreferencesPage,
    people: adw::PreferencesGroup,
    worry: adw::PreferencesGroup,
    facts: adw::PreferencesGroup,
    mail: adw::PreferencesGroup,
    /// How the server sends email, if it does.
    sends: RefCell<Option<MailSettings>>,
    mail_ready: Cell<bool>,
    /// Whether the server also sends warnings about itself.
    warns: Cell<bool>,
}

impl ServerPages {
    pub fn new(preferences: &Rc<Preferences>) -> Rc<Self> {
        let invite = gtk::Button::builder().label("Invite…").valign(gtk::Align::Center).build();
        let people = adw::PreferencesGroup::builder()
            .title("People on This Server")
            .description("Each person has a drive of their own. You see how much they store, never what.")
            .header_suffix(&invite)
            .build();
        let people_page = adw::PreferencesPage::builder().title("People").icon_name("system-users-symbolic").build();
        people_page.add(&people);

        let worry = adw::PreferencesGroup::builder().visible(false).build();
        let facts = adw::PreferencesGroup::new();
        let mail = adw::PreferencesGroup::builder()
            .title("Email")
            .description("With this the server can send invitations. You can always send the link yourself.")
            .build();
        let server_page = adw::PreferencesPage::builder().title("Server").icon_name("network-server-symbolic").build();
        for group in [&worry, &facts, &mail] {
            server_page.add(group);
        }
        let this = Rc::new(Self {
            preferences: Rc::downgrade(preferences),
            people_page,
            server_page,
            people,
            worry,
            facts,
            mail,
            sends: RefCell::default(),
            mail_ready: Cell::new(false),
            warns: Cell::new(false),
        });
        invite.connect_clicked(clone!(
            #[weak]
            this,
            move |_| this.person_page(None)
        ));
        this
    }

    pub fn pages(&self) -> [&adw::PreferencesPage; 2] {
        [&self.people_page, &self.server_page]
    }

    /// Runs with the preferences, unless they are closed.
    fn with(self: &Rc<Self>, run: impl FnOnce(&Rc<Preferences>)) {
        if let Some(preferences) = self.preferences.upgrade() {
            run(&preferences);
        }
    }

    pub fn load(self: &Rc<Self>) {
        self.with(|preferences| {
            let this = self.clone();
            preferences.load(|drive, _| drive.list_people(), move |_, people| this.show_people(people));
            let this = self.clone();
            preferences.load(
                |drive, _| Ok((drive.server_stats()?, drive.mail_settings()?)),
                move |_, (stats, mail)| this.show_server(&stats, mail),
            );
        });
    }

    // --- People ---

    fn show_people(self: &Rc<Self>, people: Vec<PersonSummary>) {
        refill(&self.people, || self.list_people(people));
    }

    fn list_people(self: &Rc<Self>, mut people: Vec<PersonSummary>) {
        while let Some(row) = first_row(&self.people) {
            self.people.remove(&row);
        }
        people.sort_by_cached_key(|person| name_of(person).to_lowercase());
        if people.is_empty() {
            let row = fact("Nobody else is here yet", "Invite someone, and they get a drive of their own.");
            row.remove_css_class("property");
            self.people.add(&row);
        }
        for person in people {
            let row = leads_on(name_of(&person), &about(&person));
            row.add_prefix(&adw::Avatar::new(36, person.name.as_deref(), true));
            row.connect_activated(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.person_page(Some(&person))
            ));
            self.people.add(&row);
        }
    }

    /// Who somebody is and how much they may store. Without a person it is for a new one.
    fn person_page(self: &Rc<Self>, person: Option<&PersonSummary>) {
        let name = adw::EntryRow::builder().title("Name").build();
        let email = adw::EntryRow::builder().title("Email address (optional)").build();
        email.set_input_purpose(gtk::InputPurpose::Email);
        let limit = adw::EntryRow::builder().title("Space limit in GB (optional)").build();
        limit.set_input_purpose(gtk::InputPurpose::Number);
        let fields: [&gtk::Widget; 3] = [name.upcast_ref(), email.upcast_ref(), limit.upcast_ref()];
        let form = match person {
            None => Form::new(
                "Invite Someone",
                "They get a drive of their own. Their name and address are encrypted with your key, so the server \
                 can't read them.",
                "Make the Invitation",
                &fields,
            ),
            Some(person) => {
                name.set_text(person.name.as_deref().unwrap_or_default());
                email.set_text(person.email.as_deref().unwrap_or_default());
                limit.set_text(&limit_text(person.limit_bytes));
                let form = Form::new(name_of(person), &about(person), "Save", &fields);
                form.add_below(&self.person_actions(person));
                form
            }
        };
        let person = person.cloned();
        self.with(|preferences| {
            preferences.on_go(&form, clone!(
                #[weak(rename_to = pages)]
                self,
                #[weak]
                name,
                #[weak]
                email,
                #[weak]
                limit,
                move |preferences, form| {
                    let (who, address) = (name.text().trim().to_string(), email.text().trim().to_string());
                    if who.is_empty() {
                        name.grab_focus();
                        return form.show_problem(Some("Type a name first."));
                    }
                    if let Some(problem) = email_problem(&address) {
                        return form.show_problem(Some(problem));
                    }
                    let typed = limit.text();
                    let bytes = match limit_from(&typed) {
                        Ok(bytes) => bytes,
                        Err(problem) => return form.show_problem(Some(problem)),
                    };
                    let mail = (!address.is_empty()).then_some(address);
                    match person.clone() {
                        None => {
                            let (called, to) = (who.clone(), mail.clone());
                            preferences.ask(
                                form,
                                move |drive, _| drive.invite_person(called, to, bytes).map_err(|error| plain(&error)),
                                move |preferences, invitation| {
                                    preferences.dialog.pop_subpage();
                                    pages.invitation_page(&who, mail.as_deref(), invitation);
                                    pages.load();
                                },
                            );
                        }
                        Some(person) => {
                            // Rounded for the field, it would change by itself.
                            let same = limit_text(person.limit_bytes) == typed.trim();
                            let bytes = if same { person.limit_bytes } else { bytes };
                            preferences.ask(
                                form,
                                move |drive, _| {
                                    drive
                                        .change_person(person.person_id, who, mail, bytes, person.paused)
                                        .map_err(|error| plain(&error))
                                },
                                move |preferences, ()| {
                                    preferences.dialog.pop_subpage();
                                    preferences.say("Saved");
                                    pages.load();
                                },
                            );
                        }
                    }
                }
            ));
            preferences.show_form(form, &name);
        });
    }

    fn person_actions(self: &Rc<Self>, person: &PersonSummary) -> gtk::ListBox {
        let list = boxed_list();
        list.set_margin_top(24);
        let action = |row: adw::ActionRow, run: fn(&Rc<Self>, PersonSummary)| {
            row.connect_activated(clone!(
                #[weak(rename_to = this)]
                self,
                #[strong]
                person,
                move |_| run(&this, person.clone())
            ));
            list.append(&row);
        };
        // Without an arrow, as it happens at once.
        let at_once = |title: &str, about: &str| {
            adw::ActionRow::builder().title(title).subtitle(about).activatable(true).build()
        };
        if person.joined_at.is_none() {
            action(leads_on("New Invitation", "The one before stops working"), Self::invite_again);
        } else if person.paused {
            action(at_once("Let In Again", "They can use their drive again"), |this, person| this.pause(person, false));
        } else {
            let row = at_once("Pause", "Keeps them out until you let them in again. Nothing is deleted.");
            action(row, |this, person| this.pause(person, true));
        }
        let remove = leads_on("Remove", "Takes them off the server, with all their files");
        remove.add_css_class("error");
        action(remove, Self::remove_page);
        list
    }

    fn pause(self: &Rc<Self>, person: PersonSummary, paused: bool) {
        let this = self.clone();
        self.with(|preferences| {
            let name = name_of(&person).to_string();
            preferences.load(
                move |drive, _| {
                    let called = name_of(&person).to_string();
                    drive.change_person(person.person_id, called, person.email, person.limit_bytes, paused)
                },
                move |preferences, ()| {
                    preferences.dialog.pop_subpage();
                    preferences.say(&if paused { format!("{name} is paused") } else { format!("{name} can use their drive again") });
                    this.load();
                },
            );
        });
    }

    fn invite_again(self: &Rc<Self>, person: PersonSummary) {
        let this = self.clone();
        self.with(|preferences| {
            let id = person.person_id.clone();
            preferences.load(move |drive, _| drive.invite_again(id), move |preferences, invitation| {
                preferences.dialog.pop_subpage();
                this.invitation_page(name_of(&person), person.email.as_deref(), invitation);
                this.load();
            });
        });
    }

    fn remove_page(self: &Rc<Self>, person: PersonSummary) {
        let name = name_of(&person).to_string();
        let password = adw::PasswordEntryRow::builder().title("Your own password").build();
        let form = Form::new(
            &format!("Remove {name}"),
            &format!(
                "{name} and everything they stored are deleted from the server for good. Folders that they share go \
                 too, for everybody in them. To only keep them out for a while, choose Pause instead."
            ),
            "Remove and Delete",
            &[password.upcast_ref()],
        );
        form.is_dangerous();
        self.with(|preferences| {
            preferences.on_go(&form, clone!(
                #[weak(rename_to = pages)]
                self,
                #[weak]
                password,
                move |preferences, form| {
                    let typed = password.text().to_string();
                    if typed.is_empty() {
                        password.grab_focus();
                        return;
                    }
                    let (id, name) = (person.person_id.clone(), name.clone());
                    preferences.ask(form, move |_, session| session.remove_person(&typed, &id), move |preferences, ()| {
                        // This page, and the one about the person.
                        preferences.dialog.pop_subpage();
                        preferences.dialog.pop_subpage();
                        preferences.say(&format!("{name} was removed"));
                        pages.load();
                    });
                }
            ));
            preferences.show_form(form, &password);
        });
    }

    /// To pass on to the person. The server does not keep it, so it is only here now.
    fn invitation_page(self: &Rc<Self>, name: &str, email: Option<&str>, invitation: Invitation) {
        let until = when::day(invitation.expires_at / 1000);
        let text = format!(
            "Send this link to {name}. It opens the app, or shows where to get it. It works once, until {until}, for \
             whoever opens it first, so send it privately."
        );
        let column = gtk::Box::new(gtk::Orientation::Vertical, 12);
        column.append(&gtk::Label::builder().label(text).wrap(true).justify(gtk::Justification::Center).build());
        column.append(&one_line(&invitation.link));
        let copy = copy_button("Copy a Message With It", {
            let text = message(&invitation, &until);
            move || text.clone()
        });
        copy.add_css_class("suggested-action");
        column.append(&copy);
        column.append(&copy_button("Copy Only the Link", {
            let link = invitation.link.clone();
            move || link.clone()
        }));
        if let Some(code) = to_scan(&invitation.link, "QR code of the invitation") {
            column.append(&or_scan());
            column.append(&code);
        }
        let by_hand = gtk::Label::builder()
            .label(format!("Starting password, if they type it themselves: {}", invitation.starting_password))
            .wrap(true)
            .selectable(true)
            .justify(gtk::Justification::Center)
            .css_classes(["caption", "dim-label"])
            .build();
        column.append(&by_hand);
        if self.mail_ready.get() {
            column.append(&self.send_row(email, invitation));
        }
        let page = adw::NavigationPage::builder()
            .title(format!("Invitation for {name}"))
            .child(&page_of(&adw::HeaderBar::new(), &column))
            .build();
        page.connect_shown(move |_| {
            copy.grab_focus();
        });
        self.with(|preferences| preferences.dialog.push_subpage(&page));
    }

    fn send_row(self: &Rc<Self>, email: Option<&str>, invitation: Invitation) -> gtk::ListBox {
        let to = adw::EntryRow::builder().title("Or let the server send it to").text(email.unwrap_or_default()).build();
        to.set_input_purpose(gtk::InputPurpose::Email);
        self.send_with(&to, move |drive, address| drive.email_invitation(invitation.clone(), address));
        let list = boxed_list();
        list.append(&to);
        list
    }

    /// Gives a line for an address a button that sends something there.
    fn send_with(
        self: &Rc<Self>,
        to: &adw::EntryRow,
        send: impl Fn(&drive_desktop::DriveClient, String) -> Result<(), drive_desktop::DriveError> + Clone + Send + 'static,
    ) {
        let go = gtk::Button::builder().label("Send").valign(gtk::Align::Center).css_classes(["flat"]).build();
        to.add_suffix(&go);
        to.connect_entry_activated(clone!(
            #[weak]
            go,
            move |_| go.emit_clicked()
        ));
        go.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            to,
            move |go| {
                let address = to.text().trim().to_string();
                this.with(|preferences| {
                    if address.is_empty() || email_problem(&address).is_some() {
                        return preferences.say("Type an email address first");
                    }
                    // A grey button loses the focus.
                    to.grab_focus();
                    go.set_sensitive(false);
                    let (go, send) = (go.clone(), send.clone());
                    preferences.load(
                        move |drive, _| Ok((send(drive, address.clone()), address)),
                        move |preferences, (sent, address)| {
                            go.set_sensitive(true);
                            match sent {
                                Ok(()) => preferences.say(&format!("Sent to {address}")),
                                // What the mail server said is often long.
                                Err(error) => dialogs::tell(&preferences.dialog, "Not Sent", &plain(&error)),
                            }
                        },
                    );
                });
            }
        ));
    }

    // --- The server ---

    fn show_server(self: &Rc<Self>, stats: &ServerStats, mail: Option<MailSettings>) {
        refill(&self.mail, || self.list_server(stats, mail));
    }

    fn list_server(self: &Rc<Self>, stats: &ServerStats, mail: Option<MailSettings>) {
        for group in [&self.worry, &self.facts, &self.mail] {
            while let Some(row) = first_row(group) {
                group.remove(&row);
            }
        }
        let worry = warning(stats, when::now() * 1000);
        self.worry.set_visible(worry.is_some());
        if let Some(text) = worry {
            let row = adw::ActionRow::builder().title(text).use_markup(false).build();
            row.add_prefix(&gtk::Image::builder().icon_name("dialog-warning-symbolic").css_classes(["warning"]).build());
            self.worry.add(&row);
        }

        let size = glib::format_size;
        self.facts.add(&fact("Version", stats.server_version.as_deref().unwrap_or("Not known")));
        self.facts.add(&fact("Running for", &running_for(stats.uptime_seconds)));
        self.facts.add(&fact("Stored by everybody", &format!("{} · {} of it is yours", size(stats.used_bytes), size(stats.admin_used_bytes))));
        if stats.disk_total_bytes > 0 {
            self.facts.add(&fact("Disk", &format!("{} of {} free", size(stats.disk_free_bytes), size(stats.disk_total_bytes))));
        }
        let backups = match stats.last_backup_at {
            _ if !stats.backups_on => "Off. Run the setup line of the server with --backup-to to turn them on.".to_string(),
            Some(at) => format!("The last one was made {}", when::moment(at / 1000)),
            None => "None was made yet".to_string(),
        };
        self.facts.add(&fact("Backups", &backups));
        self.facts.add(&fact("Wrong sign-ins today", &wrong_sign_ins(stats).to_string()));

        let row = match &mail {
            Some(mail) => leads_on(&format!("Sends as {}", mail.sender), &format!("Through {}", mail.host)),
            None => leads_on("Set Up Email", "Needs the details of your email provider"),
        };
        row.connect_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.mail_page()
        ));
        self.mail.add(&row);
        if mail.is_some() {
            let to = adw::EntryRow::builder().title("Send a test to").build();
            to.set_input_purpose(gtk::InputPurpose::Email);
            self.send_with(&to, |drive, address| drive.send_test_mail(address));
            self.mail.add(&to);
        }
        self.mail_ready.set(mail.is_some());
        self.warns.set(stats.warns);
        self.sends.replace(mail);
    }

    fn mail_page(self: &Rc<Self>) {
        let now = self.sends.borrow().clone();
        let entry = |title: &str, text: Option<&str>| {
            let entry = adw::EntryRow::builder().title(title).text(text.unwrap_or_default()).use_markup(false).build();
            entry.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
            entry
        };
        let host = entry("Mail server, such as smtp.example.com", now.as_ref().map(|mail| mail.host.as_str()));
        let starttls = now.as_ref().is_some_and(|mail| mail.security == "starttls");
        let security = choice("Encryption", ["TLS", "STARTTLS"], usize::from(starttls));
        let port = adw::SpinRow::with_range(1.0, 65_535.0, 1.0);
        port.set_title("Port");
        port.set_value(now.as_ref().map_or(465.0, |mail| mail.port.into()));
        // The usual ones belong together.
        security.connect_selected_notify(clone!(
            #[weak]
            port,
            move |security| {
                let (from, to) = if chosen(security) == 1 { (465.0, 587.0) } else { (587.0, 465.0) };
                #[allow(clippy::float_cmp)]
                if port.value() == from {
                    port.set_value(to);
                }
            }
        ));
        let username = entry("Username", now.as_ref().map(|mail| mail.username.as_str()));
        let keeps = now.as_ref().is_some_and(|mail| mail.has_password);
        let title = if keeps { "Password (empty keeps the one it has)" } else { "Password" };
        let password = adw::PasswordEntryRow::builder().title(title).build();
        let sender = entry("Sender, such as Drive <drive@example.com>", now.as_ref().map(|mail| mail.sender.as_str()));
        let warn_to = entry("Send warnings to (empty means the sender)", now.as_ref().and_then(|mail| mail.warn_to.as_deref()));
        warn_to.set_input_purpose(gtk::InputPurpose::Email);
        warn_to.set_visible(self.warns.get());
        let sends = if self.warns.get() {
            "invitations, tests, and a warning when a backup did not work, the disk is nearly full or somebody has \
             reached their limit"
        } else {
            "invitations and tests"
        };
        let form = Form::new(
            "Email",
            &format!(
                "Your email provider has these on its help page about SMTP. Many want an app password instead of \
                 your usual one. The server keeps it encrypted, and sends only {sends}."
            ),
            "Save",
            &[
                host.upcast_ref(),
                security.upcast_ref(),
                port.upcast_ref(),
                username.upcast_ref(),
                password.upcast_ref(),
                sender.upcast_ref(),
                warn_to.upcast_ref(),
            ],
        );
        if now.is_some() {
            let off = gtk::Button::builder().label("Turn Off Email").halign(gtk::Align::Center).css_classes(["flat", "error"]).build();
            off.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| {
                    glib::spawn_future_local(async move { this.turn_mail_off().await });
                }
            ));
            form.add_below(&off);
        }
        self.with(|preferences| {
            preferences.on_go(&form, clone!(
                #[weak(rename_to = pages)]
                self,
                #[weak]
                host,
                #[weak]
                security,
                #[weak]
                port,
                #[weak]
                username,
                #[weak]
                password,
                #[weak]
                sender,
                #[weak]
                warn_to,
                move |preferences, form| {
                    port.update();
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let settings = MailSettings {
                        host: host.text().trim().to_string(),
                        port: port.value() as u16,
                        security: if chosen(&security) == 1 { "starttls" } else { "tls" }.to_string(),
                        username: username.text().trim().to_string(),
                        sender: sender.text().trim().to_string(),
                        has_password: false,
                        warn_to: Some(warn_to.text().trim().to_string()).filter(|to| !to.is_empty()),
                    };
                    if let Some(problem) = mail_problem(&settings) {
                        return form.show_problem(Some(problem));
                    }
                    let secret = password.text().to_string();
                    let secret = (!secret.is_empty()).then_some(secret);
                    preferences.ask(
                        form,
                        move |drive, _| drive.save_mail_settings(settings, secret).map_err(|error| plain(&error)),
                        move |preferences, ()| {
                            preferences.dialog.pop_subpage();
                            preferences.say("Saved. Send a test to see if it works.");
                            pages.load();
                        },
                    );
                }
            ));
            preferences.show_form(form, &host);
        });
    }

    async fn turn_mail_off(self: Rc<Self>) {
        let Some(preferences) = self.preferences.upgrade() else { return };
        let text = "The server forgets the details of your email provider. You can still send invitations yourself.";
        if dialogs::confirm(&preferences.dialog, "Turn Off Email?", text, "Turn Off").await {
            preferences.load(|drive, _| drive.forget_mail_settings(), move |preferences, ()| {
                preferences.dialog.pop_subpage();
                self.load();
            });
        }
    }
}

/// Such as "Active yesterday at 14:32 · 1.2 GB of 50 GB".
fn about(person: &PersonSummary) -> String {
    let state = match standing(person, when::now() * 1000) {
        Standing::Invited(1) => return "Invited, 1 day left to join".to_string(),
        Standing::Invited(days) => return format!("Invited, {days} days left to join"),
        Standing::InvitationRanOut => return "The invitation ran out".to_string(),
        Standing::Paused => "Paused".to_string(),
        Standing::Joined(Some(at)) => format!("Active {}", when::moment(at / 1000)),
        Standing::Joined(None) => "Not active yet".to_string(),
    };
    let used = glib::format_size(person.used_bytes);
    match person.limit_bytes {
        Some(limit) => format!("{state} · {used} of {}", glib::format_size(limit)),
        None => format!("{state} · {used}"),
    }
}

fn running_for(seconds: u64) -> String {
    let (number, one) = match seconds {
        0..3_600 => (seconds / 60, "minute"),
        3_600..86_400 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    if number == 1 { format!("1 {one}") } else { format!("{number} {one}s") }
}
