//! A page with fields, one button, and what went wrong. Signing in is made of these, and so is
//! everything else that asks for something.

use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
};

use adw::prelude::*;
use gtk::glib::{self, clone};

use crate::{work, APP_ID};

pub struct Form {
    pub page: adw::NavigationPage,
    pub button: gtk::Button,
    pub detail: gtk::Label,
    column: gtk::Box,
    busy: gtk::Stack,
    problem: gtk::Label,
    hint: gtk::Revealer,
    waiting: Cell<bool>,
    busy_changed: OnceCell<Box<dyn Fn(bool)>>,
}

impl Form {
    /// For the way in: with the app's icon, in the middle of the window.
    pub fn welcome(tag: &str, title: &str, detail: &str, button: &str, fields: &[&gtk::Widget]) -> Self {
        let form = Self::build(title, detail, button, fields);
        form.page.set_tag(Some(tag));
        let picture = gtk::Image::builder().icon_name(APP_ID).pixel_size(112).build();
        // The title says it already.
        picture.set_accessible_role(gtk::AccessibleRole::Presentation);
        let heading = gtk::Label::builder().label(title).wrap(true).justify(gtk::Justification::Center).build();
        heading.add_css_class("title-1");
        form.column.prepend(&heading);
        form.column.prepend(&picture);
        form.column.set_valign(gtk::Align::Center);
        form.column.set_margin_bottom(24);
        form.show_in(&adw::HeaderBar::builder().show_title(false).build());
        form
    }

    /// For a dialog, which shows the title above it. Enter goes from field to field and then on.
    pub fn new(title: &str, detail: &str, button: &str, fields: &[&gtk::Widget]) -> Rc<Self> {
        let form = Rc::new(Self::build(title, detail, button, fields));
        form.show_in(&adw::HeaderBar::new());
        let entries: Vec<adw::EntryRow> =
            fields.iter().filter_map(|field| field.downcast_ref::<adw::EntryRow>().cloned()).collect();
        for (at, entry) in entries.iter().enumerate() {
            let next = entries.get(at + 1).cloned();
            entry.connect_entry_activated(clone!(
                #[weak(rename_to = button)]
                form.button,
                move |_| match &next {
                    Some(next) => _ = next.grab_focus(),
                    None => button.emit_clicked(),
                }
            ));
        }
        form
    }

    fn build(title: &str, detail: &str, button: &str, fields: &[&gtk::Widget]) -> Self {
        let detail = gtk::Label::builder()
            .label(detail)
            .wrap(true)
            .justify(gtk::Justification::Center)
            .visible(!detail.is_empty())
            .build();
        let list = boxed_list();
        for field in fields {
            list.append(*field);
        }
        let problem = gtk::Label::builder().wrap(true).xalign(0.0).build();
        problem.add_css_class("error");
        let hint = gtk::Revealer::builder().child(&problem).build();

        let busy = gtk::Stack::new();
        busy.add_named(&gtk::Label::new(Some(button)), Some("text"));
        busy.add_named(&gtk::Spinner::builder().spinning(true).build(), Some("busy"));
        let button = gtk::Button::builder().child(&busy).halign(gtk::Align::Center).margin_top(6).build();
        button.add_css_class("pill");
        button.add_css_class("suggested-action");

        let column = gtk::Box::new(gtk::Orientation::Vertical, 12);
        column.append(&detail);
        if !fields.is_empty() {
            list.set_margin_top(12);
            column.append(&list);
        }
        column.append(&hint);
        column.append(&button);
        let page = adw::NavigationPage::builder().title(title).build();
        Self { page, button, detail, column, busy, problem, hint, waiting: Cell::new(false), busy_changed: OnceCell::new() }
    }

    fn show_in(&self, header: &adw::HeaderBar) {
        self.page.set_child(Some(&page_of(header, &self.column)));
    }

    /// Puts a widget below the button.
    pub fn add_below(&self, widget: &impl IsA<gtk::Widget>) {
        self.column.append(widget);
    }

    /// Puts a widget below what the page is about.
    pub fn add_above(&self, widget: &impl IsA<gtk::Widget>) {
        self.column.insert_child_after(widget, Some(&self.detail));
    }

    pub fn show_problem(&self, problem: Option<&str>) {
        if let Some(text) = problem {
            self.problem.set_text(text);
            self.problem.announce(text, gtk::AccessibleAnnouncementPriority::High);
        }
        self.hint.set_reveal_child(problem.is_some());
    }

    /// The button stays as it is: a grey one loses the focus, and then not even Escape does anything.
    pub fn set_busy(&self, busy: bool) {
        self.busy.set_visible_child_name(if busy { "busy" } else { "text" });
        self.page.set_can_pop(!busy);
        if let Some(changed) = self.busy_changed.get() {
            changed(busy);
        }
    }

    pub fn connect_busy(&self, changed: impl Fn(bool) + 'static) {
        let _ = self.busy_changed.set(Box::new(changed));
    }

    /// For something that cannot be taken back.
    pub fn is_dangerous(&self) {
        self.button.remove_css_class("suggested-action");
        self.button.add_css_class("destructive-action");
    }

    /// Asks the server without holding up the window, and only once at a time.
    pub fn ask<T: Send + 'static>(
        self: &Rc<Self>,
        ask: impl FnOnce() -> Result<T, String> + Send + 'static,
        then: impl FnOnce(T) + 'static,
    ) {
        if self.waiting.replace(true) {
            return;
        }
        self.show_problem(None);
        self.set_busy(true);
        let this = self.clone();
        glib::spawn_future_local(async move {
            let answer = work::run(ask).await;
            this.waiting.set(false);
            this.set_busy(false);
            match answer {
                Ok(found) => then(found),
                Err(why) => this.show_problem(Some(&why)),
            }
        });
    }
}

/// One column in the middle, which scrolls if it has to.
pub fn page_of(header: &adw::HeaderBar, column: &gtk::Box) -> adw::ToolbarView {
    let clamp = adw::Clamp::builder().maximum_size(420).child(column).build();
    clamp.set_margin_top(12);
    clamp.set_margin_bottom(24);
    clamp.set_margin_start(18);
    clamp.set_margin_end(18);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .propagate_natural_width(true)
        .child(&clamp)
        .build();
    let view = adw::ToolbarView::builder().content(&scroll).build();
    view.add_top_bar(header);
    view
}

pub fn boxed_list() -> gtk::ListBox {
    gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build()
}

/// A line to choose one of a few things in.
pub fn choice<'a>(title: &str, names: impl IntoIterator<Item = &'a str>, chosen: usize) -> adw::ComboRow {
    let names: Vec<&str> = names.into_iter().collect();
    adw::ComboRow::builder()
        .title(title)
        .model(&gtk::StringList::new(&names))
        .selected(u32::try_from(chosen).unwrap_or(0))
        .build()
}

pub fn chosen(row: &adw::ComboRow) -> usize {
    usize::try_from(row.selected()).unwrap_or(0)
}

/// The question or dialog over the window, if there is one. In libadwaita 1.5 one that was answered is
/// still called visible, but it is not on screen.
pub fn open_dialog(window: &adw::ApplicationWindow) -> Option<adw::Dialog> {
    window.visible_dialog().filter(|dialog| dialog.is_mapped())
}

/// Fills a list anew. If the person was at one of its lines, they are in it again afterwards: without a
/// focus, no key would do anything any more.
pub fn refill(list: &impl IsA<gtk::Widget>, fill: impl FnOnce()) {
    let root = list.root();
    let was_inside = match root.as_ref().and_then(|root| root.focus()) {
        Some(focus) => focus.is_ancestor(list),
        // Lost with a button that is gone or grey now. A dialog that just opens has none yet either.
        None => root.and_downcast::<adw::ApplicationWindow>().is_some_and(|window| {
            open_dialog(&window).is_none_or(|dialog| list.is_ancestor(&dialog))
        }),
    };
    fill();
    if was_inside && list.is_mapped() {
        list.child_focus(gtk::DirectionType::TabForward);
    }
}

/// A line that leads to another page.
pub fn leads_on(title: &str, about: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(title).subtitle(about).activatable(true).use_markup(false).build();
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    row
}

/// Something to write down, scan or pass on.
pub fn to_keep(text: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .justify(gtk::Justification::Center)
        .css_classes(["monospace", "to-keep", "card"])
        .build();
    // As the first thing to go to, all of it would be marked.
    label.connect_map(|label| {
        glib::idle_add_local_once(clone!(
            #[weak]
            label,
            move || label.select_region(0, 0)
        ));
    });
    label
}

/// A link, for the eye only: nobody reads it to the end, and a button copies it.
pub fn one_line(link: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(link)
        .tooltip_text(link)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .max_width_chars(36)
        .css_classes(["link-line", "card"])
        .build()
}

/// Copies and says so where the person is looking, as a dialog covers what the window says.
pub fn copy_button(label: &'static str, text: impl Fn() -> String + 'static) -> gtk::Button {
    let button = gtk::Button::builder().label(label).halign(gtk::Align::Center).css_classes(["pill"]).build();
    button.connect_clicked(move |button| {
        button.clipboard().set_text(&text());
        button.set_label("Copied");
        button.announce("Copied", gtk::AccessibleAnnouncementPriority::Medium);
        glib::timeout_add_seconds_local_once(3, clone!(
            #[weak]
            button,
            move || button.set_label(label)
        ));
    });
    button
}
