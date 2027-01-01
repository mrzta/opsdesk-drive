//! The folders that several people share, as a list. What is in one of them is on the page for files.

use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
};

use adw::prelude::*;
use drive_desktop::{FolderRole, SharedFolder};
use gtk::glib::{self, clone};

use crate::form::{leads_on, refill};

pub struct FoldersPage {
    pages: gtk::Stack,
    problem: adw::StatusPage,
    list: adw::PreferencesGroup,
    rows: RefCell<Vec<adw::ActionRow>>,
    shown: RefCell<Vec<SharedFolder>>,
    open: OnceCell<Box<dyn Fn(SharedFolder)>>,
}

impl FoldersPage {
    pub fn new() -> Rc<Self> {
        let list = adw::PreferencesGroup::builder()
            .description(
                "For files that several people on this server use together. Everybody in a folder sees what is in \
                 it, and nobody else does, not even the server.",
            )
            .build();
        let actions = adw::PreferencesGroup::new();
        actions.add(&buttons());
        let page = adw::PreferencesPage::new();
        page.add(&list);
        page.add(&actions);
        let empty = adw::StatusPage::builder()
            .icon_name("system-users-symbolic")
            .title("No Shared Folders Yet")
            .description("Make one, then invite others on this server to it with a link.")
            .child(&buttons())
            .build();
        let problem = adw::StatusPage::builder().icon_name("network-offline-symbolic").title("Can't Show This").build();
        let spinner = gtk::Spinner::builder().spinning(true).width_request(32).height_request(32).build();
        spinner.set_halign(gtk::Align::Center);
        let pages = gtk::Stack::new();
        pages.add_named(&spinner, Some("loading"));
        pages.add_named(&empty, Some("empty"));
        pages.add_named(&problem, Some("problem"));
        pages.add_named(&page, Some("list"));
        Rc::new(Self { pages, problem, list, rows: RefCell::default(), shown: RefCell::default(), open: OnceCell::new() })
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.pages
    }

    pub fn connect_open(&self, open: impl Fn(SharedFolder) + 'static) {
        let _ = self.open.set(Box::new(open));
    }

    pub fn forget(self: &Rc<Self>) {
        self.show(Vec::new());
        self.pages.set_visible_child_name("loading");
    }

    pub fn show(self: &Rc<Self>, mut folders: Vec<SharedFolder>) {
        folders.sort_by_cached_key(|folder| folder.name.as_deref().map(str::to_lowercase));
        self.pages.set_visible_child_name(if folders.is_empty() { "empty" } else { "list" });
        // Drawn again, the line under somebody's finger would be another one.
        if *self.shown.borrow() == folders {
            return;
        }
        self.shown.replace(folders);
        refill(&self.pages, || {
            for row in self.rows.take() {
                self.list.remove(&row);
            }
            for folder in self.shown.borrow().iter() {
                let row = self.row(folder.clone());
                self.list.add(&row);
                self.rows.borrow_mut().push(row);
            }
        });
    }

    /// Better an old list than none.
    pub fn show_problem(&self, problem: &str) {
        if self.shown.borrow().is_empty() {
            self.problem.set_description(Some(&glib::markup_escape_text(problem)));
            self.pages.set_visible_child_name("problem");
        }
    }

    fn row(self: &Rc<Self>, folder: SharedFolder) -> adw::ActionRow {
        let row = leads_on(folder.name.as_deref().unwrap_or("A folder that cannot be opened"), &about(&folder));
        row.set_title_lines(1);
        row.add_prefix(&gtk::Image::builder().icon_name("system-users-symbolic").pixel_size(24).build());
        row.set_sensitive(folder.name.is_some());
        row.connect_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if let Some(open) = this.open.get() {
                    open(folder.clone());
                }
            }
        ));
        row
    }
}

fn buttons() -> gtk::Box {
    let row = gtk::Box::builder().spacing(12).halign(gtk::Align::Center).build();
    for (label, action, look) in [
        ("New Shared Folder…", "win.new-shared-folder", "suggested-action"),
        ("I Have an Invitation…", "win.join-folder", "flat"),
    ] {
        row.append(&gtk::Button::builder().label(label).action_name(action).css_classes(["pill", look]).build());
    }
    row
}

fn about(folder: &SharedFolder) -> String {
    let role = match folder.role {
        FolderRole::Owner => "Yours",
        FolderRole::Editor => "You can add and change files",
        FolderRole::Viewer => "You can look and download",
    };
    let people = if folder.members == 1 { "only you".to_string() } else { format!("{} people", folder.members) };
    format!("{role} · {people} · {}", glib::format_size(folder.used_bytes))
}
