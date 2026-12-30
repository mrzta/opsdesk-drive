//! One photo among others: a square with signs for a video, a star and whether it is selected.

use std::cell::RefCell;

use adw::prelude::*;
use drive_desktop::photos::{is_video, Photo};
use gtk::{gdk, glib, subclass::prelude::*};

mod square {
    use super::*;

    /// As high as it is wide.
    #[derive(Default)]
    pub struct SquareLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for SquareLayout {
        const NAME: &'static str = "OpsDeskSquareLayout";
        type Type = super::SquareLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for SquareLayout {}

    impl LayoutManagerImpl for SquareLayout {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, widget: &gtk::Widget, way: gtk::Orientation, other: i32) -> (i32, i32, i32, i32) {
            const LEAST: i32 = 24;
            if let Some(child) = widget.first_child() {
                // It has to be asked before it gets its place.
                child.measure(way, -1);
            }
            let side = if way == gtk::Orientation::Vertical { other.max(LEAST) } else { LEAST };
            (side, side, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _: i32) {
            if let Some(child) = widget.first_child() {
                child.allocate(width, height, -1, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct SquareLayout(ObjectSubclass<square::SquareLayout>) @extends gtk::LayoutManager;
}

/// Makes a widget with one child as high as it is wide.
pub fn make_square(widget: &impl IsA<gtk::Widget>) {
    widget.set_layout_manager(Some(glib::Object::new::<SquareLayout>()));
}

pub struct Tile {
    pub root: adw::Bin,
    pub button: gtk::Button,
    pub check: gtk::CheckButton,
    picture: gtk::Picture,
    sign: gtk::Image,
    star: gtk::Image,
    photo: RefCell<Option<Photo>>,
}

impl Tile {
    pub fn new() -> Self {
        let picture = gtk::Picture::builder().content_fit(gtk::ContentFit::Cover).can_shrink(true).build();
        let sign = gtk::Image::builder().pixel_size(32).css_classes(["dim-label"]).build();
        let inside = gtk::Overlay::builder().child(&picture).build();
        inside.add_overlay(&sign);
        let button = gtk::Button::builder().child(&inside).overflow(gtk::Overflow::Hidden).build();
        let star = gtk::Image::builder()
            .icon_name("starred-symbolic")
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .css_classes(["sign"])
            .can_target(false)
            .build();
        let check = gtk::CheckButton::builder()
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .css_classes(["selection-mode"])
            .focusable(false)
            .build();
        check.set_tooltip_text(Some("Select"));
        let all = gtk::Overlay::builder().child(&button).build();
        all.add_overlay(&star);
        all.add_overlay(&check);
        let root = adw::Bin::builder().child(&all).hexpand(true).css_classes(["tile"]).build();
        make_square(&root);
        Self { root, button, check, picture, sign, star, photo: RefCell::default() }
    }

    pub fn photo(&self) -> Option<Photo> {
        self.photo.borrow().clone()
    }

    pub fn is_of(&self, id: &str) -> bool {
        self.photo.borrow().as_ref().is_some_and(|photo| photo.node_id == id)
    }

    /// Without a photo it only takes its room, at the end of a day.
    pub fn set_photo(&self, photo: Option<&Photo>) {
        self.photo.replace(photo.cloned());
        self.picture.set_paintable(gdk::Paintable::NONE);
        self.root.set_visible(true);
        self.root.set_opacity(if photo.is_some() { 1.0 } else { 0.0 });
        self.root.set_can_target(photo.is_some());
        self.root.set_can_focus(photo.is_some());
        let Some(photo) = photo else {
            self.button.update_property(&[gtk::accessible::Property::Label("")]);
            return;
        };
        self.star.set_visible(photo.starred);
        let video = is_video(photo);
        self.sign.set_visible(true);
        self.sign.set_icon_name(Some(if video { "video-x-generic-symbolic" } else { "image-x-generic-symbolic" }));
        self.button.update_property(&[gtk::accessible::Property::Label(&describe(photo))]);
    }

    pub fn show(&self, picture: &gdk::Texture) {
        self.picture.set_paintable(Some(picture));
        let video = self.photo.borrow().as_ref().is_some_and(|photo| is_video(photo));
        if video {
            self.sign.set_icon_name(Some("media-playback-start-symbolic"));
            self.sign.add_css_class("play");
        } else {
            self.sign.remove_css_class("play");
        }
        self.sign.set_visible(video);
    }

    pub fn set_selected(&self, selected: bool) {
        self.check.set_active(selected);
        if selected {
            self.root.add_css_class("selected");
        } else {
            self.root.remove_css_class("selected");
        }
    }
}

/// What somebody hears who does not see the picture.
pub fn describe(photo: &Photo) -> String {
    let kind = if is_video(photo) { "Video" } else { "Photo" };
    let when = photo.dated_at.and_then(|at| glib::DateTime::from_unix_utc(at).ok());
    let when = when.and_then(|when| when.format("%-d %B %Y, %H:%M").ok());
    let star = if photo.starred { ", starred" } else { "" };
    format!("{kind}, {}{star}", when.as_deref().unwrap_or(&photo.name))
}
