//! Who is in a shared folder, and how others come into it.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use adw::prelude::*;
use drive_desktop::{
    words::plain, DriveClient, DriveError, FolderMember, FolderRole, OfferedFolder, OpenFolderInvite, SharedFolder,
};
use gtk::glib::{self, clone};

use crate::{
    dialogs,
    form::{choice, chosen, refill},
    share_dialogs::here_it_is,
    when, work,
};

/// What somebody can be let in as, the first unless the owner chooses otherwise.
const ROLES: [(FolderRole, &str); 2] =
    [(FolderRole::Editor, "Can add and change files"), (FolderRole::Viewer, "Can look and download")];

const ABOUT_REMOVING: &str =
    "Whoever you remove gets nothing from the server any more. What they have downloaded before stays with them.";

fn name_of(role: FolderRole) -> &'static str {
    match role {
        FolderRole::Owner => "Owner",
        FolderRole::Editor => "Can change",
        FolderRole::Viewer => "Can look",
    }
}

struct People {
    dialog: adw::Dialog,
    drive: Arc<DriveClient>,
    folder: SharedFolder,
    toasts: adw::ToastOverlay,
    members: adw::PreferencesGroup,
    invites: adw::PreferencesGroup,
    rows: RefCell<Vec<(adw::PreferencesGroup, adw::ActionRow)>>,
    page: adw::PreferencesPage,
    busy: Cell<bool>,
}

/// `drive` is the person's own, which knows the folders that they are in.
pub fn people(parent: &impl IsA<gtk::Widget>, drive: Arc<DriveClient>, folder: SharedFolder) {
    let mine = folder.role == FolderRole::Owner;
    let name = folder.name.clone().unwrap_or_default();
    let page = adw::PreferencesPage::new();
    let role = choice("What they can do", ROLES.map(|role| role.1), 0);
    let make = gtk::Button::builder()
        .label("Make a Link")
        .halign(gtk::Align::Center)
        .margin_top(12)
        .css_classes(["pill", "suggested-action"])
        .build();
    if mine {
        let invite = adw::PreferencesGroup::builder()
            .title("Invite Somebody")
            .description("For somebody who is on this server. Each link lets one person in, once, and works for a week.")
            .build();
        invite.add(&role);
        invite.add(&make);
        page.add(&invite);
    }
    let members = adw::PreferencesGroup::builder().title("In This Folder").build();
    let invites = adw::PreferencesGroup::builder().title("Links Not Used Yet").visible(false).build();
    page.add(&members);
    page.add(&invites);

    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&page));
    let view = adw::ToolbarView::builder().content(&toasts).build();
    view.add_top_bar(&adw::HeaderBar::new());
    let pages = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
    pages.add_child(&view);
    let title = if mine { format!("Share {name}") } else { format!("People in {name}") };
    let dialog = adw::Dialog::builder().title(title).content_width(460).content_height(560).child(&pages).build();
    let this = Rc::new(People {
        dialog: dialog.clone(),
        drive,
        folder,
        toasts,
        members,
        invites,
        rows: RefCell::default(),
        page,
        busy: Cell::new(false),
    });
    make.connect_clicked(clone!(
        #[weak]
        this,
        move |_| {
            let role = ROLES[chosen(&role).min(ROLES.len() - 1)].0;
            glib::spawn_future_local(async move { this.invite(role).await });
        }
    ));
    this.refresh();
    // The dialog keeps it, as nothing else does.
    let kept = RefCell::new(Some(this));
    dialog.connect_closed(move |_| drop(kept.take()));
    dialog.present(Some(parent));
}

impl People {
    /// Asks the server for something, one at a time, and says here what went wrong.
    async fn ask<T: Send + 'static>(
        &self,
        ask: impl FnOnce(&DriveClient, String) -> Result<T, DriveError> + Send + 'static,
    ) -> Option<T> {
        if self.busy.replace(true) {
            return None;
        }
        self.page.set_sensitive(false);
        let (drive, id) = (self.drive.clone(), self.folder.folder_id.clone());
        let answer = work::run(move || ask(&drive, id)).await;
        self.page.set_sensitive(true);
        self.busy.set(false);
        answer.map_err(|error| self.toasts.add_toast(adw::Toast::new(&plain(&error)))).ok()
    }

    fn refresh(self: &Rc<Self>) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            let mine = this.folder.role == FolderRole::Owner;
            let found = this.ask(move |drive, id| {
                if !mine {
                    return Ok((drive.list_folder_members(id)?, Vec::new(), None));
                }
                // First, as this makes a new key if somebody left.
                let folder = drive.list_shared_folders()?.into_iter().find(|one| one.folder_id == id);
                let problem = folder.and_then(|folder| folder.problem);
                Ok((drive.list_folder_members(id.clone())?, drive.list_folder_invites(id)?, problem))
            });
            if let Some((members, invites, problem)) = found.await {
                if mine {
                    this.members.set_description(Some(problem.as_deref().unwrap_or(ABOUT_REMOVING)));
                }
                refill(&this.page, || this.show(members, invites));
            }
        });
    }

    fn show(self: &Rc<Self>, members: Vec<FolderMember>, invites: Vec<OpenFolderInvite>) {
        for (group, row) in self.rows.take() {
            group.remove(&row);
        }
        self.invites.set_visible(!invites.is_empty());
        let add = |group: &adw::PreferencesGroup, row: adw::ActionRow| {
            group.add(&row);
            self.rows.borrow_mut().push((group.clone(), row));
        };
        for member in members {
            add(&self.members, self.member_row(member));
        }
        for invite in invites {
            let until = format!("Works until {}", when::day(invite.expires_at / 1000));
            let row = adw::ActionRow::builder().title(name_of(invite.role)).subtitle(until).build();
            let take_back = gtk::Button::builder().label("Take Back").valign(gtk::Align::Center).build();
            take_back.connect_clicked(self.does(move |drive, id| drive.take_back_folder_invite(id, invite.invite_id.clone())));
            row.add_suffix(&take_back);
            add(&self.invites, row);
        }
    }

    fn member_row(self: &Rc<Self>, member: FolderMember) -> adw::ActionRow {
        let name = member.name.clone().unwrap_or_else(|| "Somebody".to_string());
        let title = if member.is_me { format!("{name} (you)") } else { name.clone() };
        let about = member.problem.as_deref().unwrap_or(name_of(member.role));
        let row = adw::ActionRow::builder().title(title).subtitle(about).use_markup(false).build();
        if self.folder.role != FolderRole::Owner || member.is_me || member.member_id.is_empty() {
            return row;
        }
        let (other, label) = match member.role {
            FolderRole::Editor => (FolderRole::Viewer, "Only Look"),
            _ => (FolderRole::Editor, "Let Change"),
        };
        let change = gtk::Button::builder().label(label).valign(gtk::Align::Center).css_classes(["flat"]).build();
        let id = member.member_id.clone();
        change.connect_clicked(self.does(move |drive, folder| drive.change_folder_member(folder, id.clone(), other)));
        row.add_suffix(&change);
        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(format!("Remove {name}"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        remove.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                let (name, id) = (name.clone(), member.member_id.clone());
                glib::spawn_future_local(async move {
                    let text = format!("{name} gets nothing from this folder any more.");
                    // One of the links may be theirs.
                    let end_links = gtk::CheckButton::builder()
                        .label("End the links not used yet")
                        .active(this.invites.get_visible())
                        .visible(this.invites.get_visible())
                        .build();
                    let title = format!("Remove {name}?");
                    if dialogs::confirm_with(&this.dialog, &title, &text, "Remove", Some(&end_links)).await {
                        let end_links = end_links.is_active();
                        this.ask(move |drive, folder| drive.remove_folder_member(folder, id, end_links)).await;
                        this.refresh();
                    }
                });
            }
        ));
        row.add_suffix(&remove);
        row
    }

    /// Something that does this when it is clicked.
    fn does(
        self: &Rc<Self>,
        run: impl Fn(&DriveClient, String) -> Result<(), DriveError> + Send + Sync + 'static,
    ) -> impl Fn(&gtk::Button) + 'static {
        let (this, run) = (Rc::downgrade(self), Arc::new(run));
        move |_| {
            let (Some(this), run) = (this.upgrade(), run.clone()) else { return };
            glib::spawn_future_local(async move {
                this.ask(move |drive, id| run(drive, id)).await;
                this.refresh();
            });
        }
    }

    async fn invite(self: Rc<Self>, role: FolderRole) {
        if let Some(made) = self.ask(move |drive, id| drive.invite_to_folder(id, role)).await {
            let about = format!(
                "Send this to somebody on this server. It lets one person in, once, until {}. Whoever opens it first \
                 gets in, so send it privately.",
                when::day(made.expires_at / 1000)
            );
            here_it_is(&self.dialog, "An Invitation", &made.link, &about);
        }
    }
}

/// The link of an invitation that somebody got.
pub async fn ask_link(parent: &impl IsA<gtk::Widget>) -> Option<String> {
    let entry = adw::EntryRow::builder().title("Invitation link").activates_default(true).build();
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    list.append(&entry);
    let dialog = adw::AlertDialog::new(Some("Paste Your Invitation Link"), None);
    dialog.set_extra_child(Some(&list));
    dialog.add_responses(&[("cancel", "Cancel"), ("go", "Next")]);
    dialog.set_response_appearance("go", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("go"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("go", false);
    entry.connect_changed(clone!(
        #[weak]
        dialog,
        move |entry| dialog.set_response_enabled("go", !entry.text().trim().is_empty())
    ));
    dialog.set_focus(Some(&entry));
    (dialog.choose_future(Some(parent)).await == "go").then(|| entry.text().trim().to_string())
}

/// Whether the person wants to join, after they see what it is.
pub async fn ask_to_share(parent: &impl IsA<gtk::Widget>, name: &str) -> bool {
    let text = "It moves to Shared Folders with everything in it. There you invite others on this server.\n\n\
        It leaves Files and Photos, and the synced folder on your computers. Links to anything in it stop \
        working.\n\n\
        The old folder goes to the trash with the earlier versions of its files. Until you empty the trash, the files \
        use your space twice.";
    let dialog = adw::AlertDialog::new(Some(&format!("Share \"{name}\" With People?")), Some(text));
    dialog.add_responses(&[("cancel", "Cancel"), ("go", "Share")]);
    dialog.set_response_appearance("go", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("go"));
    dialog.set_close_response("cancel");
    dialog.choose_future(Some(parent)).await == "go"
}

pub async fn ask_to_join(parent: &impl IsA<gtk::Widget>, offered: &OfferedFolder, me: &str) -> bool {
    let can = if offered.role == FolderRole::Viewer {
        "You can look at everything in it and download it."
    } else {
        "You can look at everything in it, and add and change files."
    };
    let text = format!("{can}\n\nOthers in the folder will see you as {me}.");
    let dialog = adw::AlertDialog::new(Some(&format!("Join \"{}\"?", offered.name)), Some(&text));
    dialog.add_responses(&[("cancel", "Not Now"), ("go", "Join")]);
    dialog.set_response_appearance("go", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("go"));
    dialog.set_close_response("cancel");
    dialog.choose_future(Some(parent)).await == "go"
}
