//! What was deleted, until it is gone for good.

use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
};

use adw::prelude::*;
use drive_desktop::{library::time_left, TrashItem};
use gtk::{
    gio,
    glib::{self, clone, BoxedAnyObject},
};

use crate::files_page::icon_of;

pub enum Wish {
    Restore(TrashItem),
    Delete(TrashItem),
    Empty,
}

pub struct TrashPage {
    pages: gtk::Stack,
    items: gio::ListStore,
    about: gtk::Label,
    empty: gtk::Button,
    busy: gtk::Spinner,
    /// For somebody who may not delete for good, as in a folder that is another person's.
    only_restores: Cell<bool>,
    wish: OnceCell<Box<dyn Fn(Wish)>>,
}

impl TrashPage {
    pub fn new() -> Rc<Self> {
        let empty = adw::StatusPage::builder()
            .icon_name("user-trash-symbolic")
            .title("Trash Is Empty")
            .description("Deleted files wait here before they are gone for good.")
            .build();
        let items = gio::ListStore::new::<BoxedAnyObject>();
        let list = gtk::ListView::builder()
            .model(&gtk::NoSelection::new(Some(items.clone())))
            .css_classes(["trash"])
            .build();
        list.update_property(&[gtk::accessible::Property::Label("Trash")]);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .vexpand(true)
            .build();
        let pages = gtk::Stack::new();
        let about = gtk::Label::builder().xalign(0.0).wrap(true).hexpand(true).css_classes(["dim-label"]).build();
        let busy = gtk::Spinner::builder().spinning(true).build();
        let top = gtk::Box::builder().spacing(12).css_classes(["trash-top"]).build();
        let button = gtk::Button::builder().label("Empty Trash…").valign(gtk::Align::Center).build();
        top.append(&about);
        top.append(&busy);
        top.append(&button);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.append(&top);
        column.append(&scroll);
        pages.add_named(&empty, Some("empty"));
        pages.add_named(&column, Some("list"));

        let this = Rc::new(Self { pages, items, about, empty: button, busy, only_restores: Cell::new(false), wish: OnceCell::new() });
        this.set_busy(false);
        this.empty.connect_clicked(clone!(
            #[weak]
            this,
            move |_| {
                if let Some(wish) = this.wish.get() {
                    wish(Wish::Empty);
                }
            }
        ));
        list.set_factory(Some(&this.rows()));
        this
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.pages
    }

    pub fn connect_wish(&self, wish: impl Fn(Wish) + 'static) {
        let _ = self.wish.set(Box::new(wish));
    }

    /// While everything is being deleted, which takes a while for many files.
    pub fn set_busy(&self, busy: bool) {
        self.about.set_text(if busy { "Emptying the trash…" } else { "Everything in here still takes up space." });
        self.empty.set_visible(!busy && !self.only_restores.get());
        self.busy.set_visible(busy);
    }

    pub fn show(&self, trash: &[TrashItem], only_restores: bool) {
        if self.only_restores.replace(only_restores) != only_restores {
            self.empty.set_visible(!only_restores);
        }
        let new: Vec<BoxedAnyObject> = trash.iter().cloned().map(BoxedAnyObject::new).collect();
        self.items.splice(0, self.items.n_items(), &new);
        self.pages.set_visible_child_name(if trash.is_empty() { "empty" } else { "list" });
    }

    fn rows(self: &Rc<Self>) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().expect("a list row");
                item.set_activatable(false);
                let icon = gtk::Image::builder().pixel_size(32).build();
                let name = gtk::Label::builder()
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .build();
                let about = gtk::Label::builder()
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(["caption", "dim-label"])
                    .build();
                let lines = gtk::Box::new(gtk::Orientation::Vertical, 3);
                lines.set_hexpand(true);
                lines.set_valign(gtk::Align::Center);
                lines.append(&name);
                lines.append(&about);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                row.append(&icon);
                row.append(&lines);
                for (icon, tip, make) in [
                    ("edit-undo-symbolic", "Restore", Wish::Restore as fn(TrashItem) -> Wish),
                    ("edit-delete-symbolic", "Delete Forever", Wish::Delete),
                ] {
                    let button = gtk::Button::from_icon_name(icon);
                    button.set_tooltip_text(Some(tip));
                    button.set_valign(gtk::Align::Center);
                    button.add_css_class("flat");
                    button.connect_clicked(clone!(
                        #[weak]
                        item,
                        #[weak]
                        this,
                        move |_| {
                            if let (Some(trash), Some(wish)) = (trash_in(&item), this.wish.get()) {
                                wish(make(trash));
                            }
                        }
                    ));
                    row.append(&button);
                }
                item.set_child(Some(&row));
            }
        ));
        factory.connect_bind(clone!(#[weak(rename_to = this)] self, move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("a list row");
            let (Some(trash), Some(row)) = (trash_in(item), item.child()) else { return };
            if let Some(delete) = row.last_child() {
                delete.set_visible(!this.only_restores.get());
            }
            let Some(icon) = row.first_child().and_downcast::<gtk::Image>() else { return };
            icon.set_from_gicon(&icon_of(&trash.name, trash.is_dir));
            let Some(lines) = icon.next_sibling() else { return };
            let now = glib::DateTime::now_utc().map_or(0, |now| now.to_unix());
            let left = time_left(trash.expires_at, now);
            let about = match trash.path.rsplit_once('/').map(|(place, _)| place.trim_matches('/')) {
                Some(place) if !place.is_empty() => format!("{left} · was in {}", place.replace('/', " / ")),
                _ => left,
            };
            for (label, text) in [(lines.first_child(), &trash.name), (lines.last_child(), &about)] {
                if let Some(label) = label.and_downcast::<gtk::Label>() {
                    label.set_text(text);
                }
            }
            item.set_accessible_label(&trash.name);
            item.set_accessible_description(&about);
        }));
        factory
    }
}

fn trash_in(item: &gtk::ListItem) -> Option<TrashItem> {
    Some(item.item().and_downcast::<BoxedAnyObject>()?.borrow::<TrashItem>().clone())
}
