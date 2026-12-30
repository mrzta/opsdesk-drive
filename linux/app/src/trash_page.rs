//! What was deleted, until it is gone for good.

use std::{cell::OnceCell, rc::Rc};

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
}

pub struct TrashPage {
    pages: gtk::Stack,
    items: gio::ListStore,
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
        pages.add_named(&empty, Some("empty"));
        pages.add_named(&scroll, Some("list"));

        let this = Rc::new(Self { pages, items, wish: OnceCell::new() });
        list.set_factory(Some(&this.rows()));
        this
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.pages
    }

    pub fn connect_wish(&self, wish: impl Fn(Wish) + 'static) {
        let _ = self.wish.set(Box::new(wish));
    }

    pub fn show(&self, trash: &[TrashItem]) {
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
        factory.connect_bind(|_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("a list row");
            let (Some(trash), Some(row)) = (trash_in(item), item.child()) else { return };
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
        });
        factory
    }
}

fn trash_in(item: &gtk::ListItem) -> Option<TrashItem> {
    Some(item.item().and_downcast::<BoxedAnyObject>()?.borrow::<TrashItem>().clone())
}
