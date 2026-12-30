//! What is shared with people who have no account, and what they sent.

use std::{
    cell::{OnceCell, RefCell},
    collections::HashSet,
    rc::Rc,
};

use adw::prelude::*;
use drive_desktop::{
    links::{files, Link, Request, Shared},
    NodeSummary,
};
use gtk::glib::{self, clone};

use crate::{files_page::icon_of, form::refill, when};

pub enum Wish {
    /// In its folder.
    Show(NodeSummary),
    TurnOff(Link),
    CopyShare(Link),
    /// Puts what arrived into the folder.
    Collect(Request),
    CopyLink(Request),
    Stop(Request),
}

pub struct SharedPage {
    pages: gtk::Stack,
    problem: adw::StatusPage,
    links: adw::PreferencesGroup,
    requests: adw::PreferencesGroup,
    rows: RefCell<Vec<(adw::PreferencesGroup, gtk::Widget)>>,
    shown: RefCell<Shared>,
    /// Requests whose files are on their way.
    busy: RefCell<HashSet<String>>,
    wish: OnceCell<Box<dyn Fn(Wish)>>,
}

impl SharedPage {
    pub fn new() -> Rc<Self> {
        let links = adw::PreferencesGroup::builder()
            .title("Links")
            .description("Whoever has one of these can open what it leads to.")
            .build();
        let requests = adw::PreferencesGroup::builder()
            .title("File Requests")
            .description("Whoever has one of these can send you files.")
            .build();
        let page = adw::PreferencesPage::new();
        // What waits for the person comes first.
        page.add(&requests);
        page.add(&links);
        let empty = adw::StatusPage::builder()
            .icon_name("emblem-shared-symbolic")
            .title("Nothing Is Shared")
            .description(
                "Right-click a file or folder and choose Share a Link. To let others send you files, right-click \
                 a folder and choose Ask for Files.",
            )
            .build();
        let problem = adw::StatusPage::builder().icon_name("network-offline-symbolic").title("Can't Show This").build();
        let spinner = gtk::Spinner::builder().spinning(true).width_request(32).height_request(32).build();
        spinner.set_halign(gtk::Align::Center);
        let pages = gtk::Stack::new();
        pages.add_named(&spinner, Some("loading"));
        pages.add_named(&empty, Some("empty"));
        pages.add_named(&problem, Some("problem"));
        pages.add_named(&page, Some("list"));
        Rc::new(Self {
            pages,
            problem,
            links,
            requests,
            rows: RefCell::default(),
            shown: RefCell::default(),
            busy: RefCell::default(),
            wish: OnceCell::new(),
        })
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.pages
    }

    pub fn connect_wish(&self, wish: impl Fn(Wish) + 'static) {
        let _ = self.wish.set(Box::new(wish));
    }

    pub fn forget(self: &Rc<Self>) {
        self.busy.take();
        self.shown.take();
        self.draw();
        self.pages.set_visible_child_name("loading");
    }

    pub fn show(self: &Rc<Self>, shared: Shared) {
        self.pages.set_visible_child_name(if shared.is_empty() { "empty" } else { "list" });
        // Drawn again, the button under somebody's finger would be another one.
        if *self.shown.borrow() != shared {
            self.shown.replace(shared);
            self.draw();
        }
    }

    /// Better an old list than none.
    pub fn show_problem(&self, problem: &str) {
        if self.shown.borrow().is_empty() {
            self.problem.set_description(Some(&glib::markup_escape_text(problem)));
            self.pages.set_visible_child_name("problem");
        }
    }

    pub fn set_busy(self: &Rc<Self>, id: &str, busy: bool) {
        if busy {
            self.busy.borrow_mut().insert(id.to_string());
        } else {
            self.busy.borrow_mut().remove(id);
        }
        self.draw();
    }

    fn draw(self: &Rc<Self>) {
        refill(&self.pages, || self.list());
    }

    fn list(self: &Rc<Self>) {
        for (group, row) in self.rows.take() {
            group.remove(&row);
        }
        let shown = self.shown.borrow().clone();
        self.links.set_visible(!shown.links.is_empty());
        self.requests.set_visible(!shown.requests.is_empty());
        for link in shown.links {
            let row = self.link_row(link);
            self.add(&self.links, &row);
        }
        for request in shown.requests {
            let row = self.request_row(request);
            self.add(&self.requests, &row);
        }
    }

    fn add(&self, group: &adw::PreferencesGroup, row: &adw::ActionRow) {
        group.add(row);
        self.rows.borrow_mut().push((group.clone(), row.clone().upcast()));
    }

    fn row(self: &Rc<Self>, node: Option<&NodeSummary>, about: &str) -> adw::ActionRow {
        let name = node.map_or("No longer in the drive", |node| node.name.as_str());
        let row = adw::ActionRow::builder()
            .title(name)
            .subtitle(about)
            .title_lines(1)
            .activatable(node.is_some())
            .use_markup(false)
            .build();
        let icon = gtk::Image::from_gicon(&icon_of(name, node.is_some_and(|node| node.is_dir)));
        icon.set_pixel_size(32);
        row.add_prefix(&icon);
        if let Some(node) = node.cloned() {
            row.connect_activated(self.wishes(move || Wish::Show(node.clone())));
        }
        row
    }

    /// Something that wishes for this when it is clicked.
    fn wishes<W: IsA<glib::Object>>(self: &Rc<Self>, make: impl Fn() -> Wish + 'static) -> impl Fn(&W) + 'static {
        let this = Rc::downgrade(self);
        move |_| {
            if let Some(this) = this.upgrade()
                && let Some(wish) = this.wish.get()
            {
                wish(make());
            }
        }
    }

    fn link_row(self: &Rc<Self>, link: Link) -> adw::ActionRow {
        let until = link.until.map_or("until you turn it off".to_string(), |until| format!("until {}", when::day(until)));
        let until = if link.has_password { format!("{until} · with a password") } else { until };
        let about = if link.place.is_empty() { until } else { format!("{} · {until}", link.place) };
        let row = self.row(link.node.as_ref(), &about);
        if link.url.is_some() {
            let copy = small_button("edit-copy-symbolic", "Copy the Link");
            copy.connect_clicked(self.wishes(clone!(
                #[strong]
                link,
                move || Wish::CopyShare(link.clone())
            )));
            row.add_suffix(&copy);
        }
        let off = turn_off("Turn off this link");
        off.connect_clicked(self.wishes(move || Wish::TurnOff(link.clone())));
        row.add_suffix(&off);
        row
    }

    fn request_row(self: &Rc<Self>, request: Request) -> adw::ActionRow {
        let until = match request.until {
            _ if request.ended => " · turned off or over".to_string(),
            Some(until) => format!(" · until {}", when::day(until)),
            None => String::new(),
        };
        let row = self.row(request.folder.as_ref(), &format!("{}{until}", request.state()));
        if self.busy.borrow().contains(&request.id) {
            row.add_suffix(&gtk::Spinner::builder().spinning(true).build());
            return row;
        }
        if request.waiting > 0 {
            let count = usize::try_from(request.waiting).unwrap_or(usize::MAX);
            let collect = gtk::Button::builder()
                .label(format!("Collect {count}"))
                .tooltip_text(format!("Put {} into the folder", files(count)))
                .valign(gtk::Align::Center)
                .css_classes(["suggested-action"])
                .build();
            collect.connect_clicked(self.wishes(clone!(
                #[strong]
                request,
                move || Wish::Collect(request.clone())
            )));
            row.add_suffix(&collect);
        }
        if request.ended {
            return row;
        }
        let copy = small_button("edit-copy-symbolic", "Copy the Link");
        copy.connect_clicked(self.wishes(clone!(
            #[strong]
            request,
            move || Wish::CopyLink(request.clone())
        )));
        row.add_suffix(&copy);
        let off = turn_off("Turn off this request");
        off.connect_clicked(self.wishes(move || Wish::Stop(request.clone())));
        row.add_suffix(&off);
        row
    }
}

fn small_button(icon: &str, tip: &str) -> gtk::Button {
    gtk::Button::builder().icon_name(icon).tooltip_text(tip).valign(gtk::Align::Center).css_classes(["flat"]).build()
}

/// In words, as a bin would look as if the file itself was to go.
fn turn_off(tip: &str) -> gtk::Button {
    gtk::Button::builder().label("Turn Off").tooltip_text(tip).valign(gtk::Align::Center).css_classes(["flat"]).build()
}
