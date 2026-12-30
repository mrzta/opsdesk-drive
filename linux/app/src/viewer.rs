//! One photo or video, as large as the window, with the others of its list to go on to.

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::VecDeque,
    rc::Rc,
    sync::Arc,
};

use adw::prelude::*;
use drive_desktop::{
    library::Library,
    photos::{is_video, neighbour, Photo},
    words::plain,
    DriveClient, DriveError, PhotoDetails,
};
use gtk::{
    gdk, gio,
    glib::{self, clone},
};

use crate::{
    pictures::{decode, Pixels, WHOLE},
    previews::{Previews, Size},
    work,
};

/// Whole photos to keep at hand, for going back and forth.
const KEPT: usize = 4;
const MOST_ZOOM: f64 = 8.0;

pub enum Wish {
    /// With the photo that was looked at last.
    Close(String),
    /// Another photo is on screen.
    Changed,
    /// In the app that the desktop has for it.
    OpenElsewhere(Photo),
    ShowFolder(Photo),
    TakeOut(Photo, String),
}

pub struct Viewer {
    root: adw::ToolbarView,
    split: adw::OverlaySplitView,
    title: adw::WindowTitle,
    star: gtk::Button,
    info: gtk::ToggleButton,
    menu: gtk::MenuButton,
    scroll: gtk::ScrolledWindow,
    picture: gtk::Picture,
    spinner: gtk::Spinner,
    play: gtk::Button,
    problem: adw::StatusPage,
    before: gtk::Button,
    after: gtk::Button,
    details: gtk::Box,

    previews: Rc<Previews>,
    drive: RefCell<Option<Arc<DriveClient>>>,
    library: RefCell<Arc<Library>>,
    photos: RefCell<Vec<Photo>>,
    at: Cell<usize>,
    zoom: Cell<f64>,
    whole: RefCell<VecDeque<(String, gdk::Texture)>>,
    /// Those that are on their way.
    loading: RefCell<Vec<String>>,
    wish: OnceCell<Box<dyn Fn(Wish)>>,
}

impl Viewer {
    pub fn new(previews: &Rc<Previews>) -> Rc<Self> {
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::ScaleDown)
            .can_shrink(true)
            .hexpand(true)
            .vexpand(true)
            .build();
        let scroll = gtk::ScrolledWindow::builder()
            .child(&picture)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .build();
        let round = |icon: &str, tip: &str, side: gtk::Align| {
            gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tip)
                .halign(side)
                .valign(gtk::Align::Center)
                .margin_start(12)
                .margin_end(12)
                .css_classes(["osd", "circular"])
                .build()
        };
        let before = round("go-previous-symbolic", "Previous", gtk::Align::Start);
        let after = round("go-next-symbolic", "Next", gtk::Align::End);
        let play = gtk::Button::builder()
            .icon_name("media-playback-start-symbolic")
            .tooltip_text("Play")
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .css_classes(["osd", "circular", "play-button"])
            .build();
        let spinner = gtk::Spinner::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(24)
            .width_request(24)
            .height_request(24)
            .can_target(false)
            .build();
        let elsewhere = gtk::Button::builder()
            .label("Open in Another App")
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let problem = adw::StatusPage::builder()
            .icon_name("image-missing-symbolic")
            .child(&elsewhere)
            .visible(false)
            .build();
        let stage = gtk::Overlay::builder().child(&scroll).css_classes(["stage"]).build();
        for widget in [problem.upcast_ref::<gtk::Widget>(), play.upcast_ref(), spinner.upcast_ref(), before.upcast_ref(), after.upcast_ref()] {
            stage.add_overlay(widget);
        }

        let details = gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes(["photo-details"]).build();
        let details_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&details)
            .build();
        let split = adw::OverlaySplitView::builder()
            .content(&stage)
            .sidebar(&details_scroll)
            .sidebar_position(gtk::PackType::End)
            .show_sidebar(false)
            .max_sidebar_width(340.0)
            .build();

        let title = adw::WindowTitle::new("", "");
        let back = gtk::Button::builder().icon_name("go-previous-symbolic").tooltip_text("Back").build();
        let star = gtk::Button::new();
        let info = gtk::ToggleButton::builder().icon_name("help-about-symbolic").tooltip_text("Details").build();
        let delete = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Move to Trash")
            .action_name("win.trash")
            .build();
        let menu = gtk::MenuButton::builder().icon_name("view-more-symbolic").tooltip_text("More").build();
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        header.pack_start(&back);
        header.pack_end(&menu);
        header.pack_end(&delete);
        header.pack_end(&info);
        header.pack_end(&star);
        let root = adw::ToolbarView::builder().content(&split).css_classes(["viewer"]).build();
        root.add_top_bar(&header);
        split.bind_property("show-sidebar", &info, "active").sync_create().bidirectional().build();

        let this = Rc::new(Self {
            root,
            split,
            title,
            star,
            info,
            menu,
            scroll,
            picture,
            spinner,
            play,
            problem,
            before,
            after,
            details,
            previews: previews.clone(),
            drive: RefCell::default(),
            library: RefCell::default(),
            photos: RefCell::default(),
            at: Cell::new(0),
            zoom: Cell::new(1.0),
            whole: RefCell::default(),
            loading: RefCell::default(),
            wish: OnceCell::new(),
        });
        this.connect(&back, &elsewhere);
        this
    }

    pub fn widget(&self) -> &adw::ToolbarView {
        &self.root
    }

    pub fn connect_wish(&self, wish: impl Fn(Wish) + 'static) {
        let _ = self.wish.set(Box::new(wish));
    }

    fn wish(&self, wish: Wish) {
        if let Some(tell) = self.wish.get() {
            tell(wish);
        }
    }

    pub fn is_open(&self) -> bool {
        !self.photos.borrow().is_empty()
    }

    pub fn now(&self) -> Option<Photo> {
        self.photos.borrow().get(self.at.get()).cloned()
    }

    pub fn open(self: &Rc<Self>, drive: Arc<DriveClient>, library: Arc<Library>, photos: Vec<Photo>, at: usize) {
        self.drive.replace(Some(drive));
        self.library.replace(library);
        self.photos.replace(photos);
        // Photos look best in the dark, and then all around them has to be.
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        self.go(at);
        self.root.grab_focus();
        self.scroll.grab_focus();
    }

    /// Nothing of it stays in memory.
    pub fn forget(&self) {
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
        self.photos.take();
        self.whole.take();
        self.loading.take();
        self.drive.take();
        self.library.take();
        self.picture.set_paintable(gdk::Paintable::NONE);
        self.split.set_show_sidebar(false);
    }

    fn close(&self) {
        let last = self.now().map(|photo| photo.node_id.clone());
        self.forget();
        self.wish(Wish::Close(last.unwrap_or_default()));
    }

    /// Another device, or this one, changed something meanwhile.
    pub fn update(self: &Rc<Self>, library: Arc<Library>) {
        if !self.is_open() {
            return;
        }
        let Some(now) = self.now() else { return };
        let old = self.photos.borrow().clone();
        let is_there = |photo: &Photo| library.get(&photo.node_id).is_some();
        // The next one that is still there.
        let at = self.at.get();
        let next = old[at..].iter().chain(old[..at].iter().rev()).find(|photo| is_there(photo)).cloned();
        let new: Vec<Photo> = old
            .iter()
            .filter_map(|photo| {
                let fresh = library.get(&photo.node_id)?;
                // The same one if nothing changed, which spares work.
                Some(if *fresh == **photo { photo.clone() } else { Arc::new(fresh.clone()) })
            })
            .collect();
        self.library.replace(library);
        let Some(next) = next else { return self.close() };
        let at = new.iter().position(|photo| photo.node_id == next.node_id).unwrap_or(0);
        self.photos.replace(new);
        if next.node_id == now.node_id {
            self.at.set(at);
            self.label();
            self.show_details();
        } else {
            self.go(at);
        }
    }

    /// It is on its way to the trash, so the next one comes on screen at once.
    pub fn take(self: &Rc<Self>, id: &str) {
        let at = self.at.get();
        let next = {
            let photos = self.photos.borrow();
            if photos.get(at).is_none_or(|photo| photo.node_id != id) {
                return;
            }
            neighbour(&photos, at)
        };
        self.photos.borrow_mut().remove(at);
        match next {
            // Those after it moved up by one.
            Some(next) => self.go(if next > at { at } else { next }),
            None => self.close(),
        }
    }

    // --- One photo ---

    fn go(self: &Rc<Self>, at: usize) {
        self.at.set(at);
        let Some(photo) = self.now() else { return };
        self.set_zoom(1.0, None);
        self.problem.set_visible(false);
        self.play.set_visible(is_video(&photo));
        let count = self.photos.borrow().len();
        self.before.set_visible(at > 0);
        self.after.set_visible(at + 1 < count);
        self.label();
        self.show_details();
        self.wish(Wish::Changed);

        if let Some(whole) = self.kept(&photo.node_id) {
            self.spinner.set_spinning(false);
            self.picture.set_paintable(Some(&whole));
        } else {
            // The small one until the whole one is here.
            self.picture.set_paintable(gdk::Paintable::NONE);
            let (id, this) = (photo.node_id.clone(), Rc::downgrade(self));
            let is_wanted = {
                let (id, this) = (id.clone(), this.clone());
                move || {
                    this.upgrade().is_some_and(|this| {
                        this.now().is_some_and(|now| now.node_id == id) && this.kept(&id).is_none()
                    })
                }
            };
            self.previews.show(&photo, Size::Normal, is_wanted, move |small| {
                if let Some(this) = this.upgrade() {
                    this.picture.set_paintable(Some(small));
                }
            });
            self.load(&photo);
        }
        // The next one is ready by the time that somebody wants it.
        let next = self.photos.borrow().get(at + 1).cloned();
        if let Some(next) = next {
            self.load(&next);
        }
    }

    fn step(self: &Rc<Self>, by: isize) {
        let next = self.at.get().checked_add_signed(by).filter(|next| *next < self.photos.borrow().len());
        if let Some(next) = next {
            self.go(next);
        }
    }

    fn kept(&self, id: &str) -> Option<gdk::Texture> {
        self.whole.borrow().iter().find(|(kept, _)| kept == id).map(|(_, picture)| picture.clone())
    }

    fn load(self: &Rc<Self>, photo: &Photo) {
        let id = photo.node_id.clone();
        if is_video(photo) {
            self.spinner.set_spinning(false);
            return;
        }
        let is_now = self.now().is_some_and(|now| now.node_id == id);
        if is_now {
            self.spinner.set_spinning(true);
        }
        if self.kept(&id).is_some() || self.loading.borrow().contains(&id) {
            return;
        }
        let Some(drive) = self.drive.borrow().clone() else { return };
        self.loading.borrow_mut().push(id.clone());
        glib::spawn_future_local(clone!(
            #[strong(rename_to = this)]
            self,
            async move {
                let loaded = work::run({
                    let (drive, id) = (drive.clone(), id.clone());
                    move || {
                        let whole = drive.preview_file(id)?;
                        Ok::<_, DriveError>(decode(&whole.data, WHOLE).map(|picture| Pixels::of(&picture)))
                    }
                })
                .await;
                this.loading.borrow_mut().retain(|loading| *loading != id);
                // Closed, or somebody signed out meanwhile.
                if !this.drive.borrow().as_ref().is_some_and(|here| Arc::ptr_eq(here, &drive)) {
                    return;
                }
                let is_now = this.now().is_some_and(|now| now.node_id == id);
                let problem = match loaded {
                    Ok(Some(pixels)) => {
                        let picture = pixels.texture();
                        let mut whole = this.whole.borrow_mut();
                        whole.push_back((id, picture.clone()));
                        if whole.len() > KEPT {
                            whole.pop_front();
                        }
                        drop(whole);
                        if is_now {
                            this.picture.set_paintable(Some(&picture));
                        }
                        None
                    }
                    Ok(None) => Some("This computer can't show this kind of picture. Another app may.".to_string()),
                    Err(error) => Some(plain(&error)),
                };
                if is_now {
                    this.spinner.set_spinning(false);
                    // The small picture is better than words.
                    if let Some(problem) = problem.filter(|_| this.picture.paintable().is_none()) {
                        this.problem.set_title("Can't Show This Photo");
                        this.problem.set_description(Some(&glib::markup_escape_text(&problem)));
                        this.problem.set_visible(true);
                    }
                }
            }
        ));
    }

    fn label(&self) {
        let Some(photo) = self.now() else { return };
        let when = photo.dated_at.and_then(|at| glib::DateTime::from_unix_utc(at).ok());
        let when = when.and_then(|when| when.format("%-d %B %Y, %H:%M").ok());
        match when {
            Some(when) => {
                self.title.set_title(&when);
                self.title.set_subtitle(&photo.name);
            }
            None => {
                self.title.set_title(&photo.name);
                self.title.set_subtitle("");
            }
        }
        let (icon, tip, action) = if photo.starred {
            ("starred-symbolic", "Remove from Starred", "win.unstar")
        } else {
            ("non-starred-symbolic", "Add to Starred", "win.star")
        };
        self.star.set_icon_name(icon);
        self.star.set_tooltip_text(Some(tip));
        self.star.set_action_name(Some(action));
        self.picture.set_alternative_text(Some(&crate::tile::describe(&photo)));

        let menu = gio::Menu::new();
        let first = gio::Menu::new();
        first.append(Some("Add to Album…"), Some("win.add-to-album"));
        first.append(Some("Share a Link…"), Some("win.share"));
        first.append(Some("Save a Copy…"), Some("win.save"));
        first.append(Some("Open in Another App"), Some("viewer.elsewhere"));
        first.append(Some("Show in Its Folder"), Some("viewer.folder"));
        menu.append_section(None, &first);
        let second = gio::Menu::new();
        second.append(Some("Rename…"), Some("win.rename"));
        second.append(Some("Change Date…"), Some("win.change-date"));
        second.append(Some("Full Screen"), Some("viewer.full"));
        menu.append_section(None, &second);
        self.menu.set_menu_model(Some(&menu));
    }

    // --- Details ---

    fn show_details(self: &Rc<Self>) {
        if !self.split.shows_sidebar() {
            return;
        }
        let Some(photo) = self.now() else { return };
        while let Some(child) = self.details.first_child() {
            self.details.remove(&child);
        }
        let group = |title: &str| {
            let group = adw::PreferencesGroup::builder().title(title).build();
            self.details.append(&group);
            group
        };
        let taken = group("");
        let when = photo.dated_at.and_then(|at| glib::DateTime::from_unix_utc(at).ok());
        let when = when.and_then(|when| when.format("%A, %-d %B %Y, %H:%M").ok());
        let when = row_of("Taken", when.as_deref().unwrap_or("Nothing says when"));
        let change = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text("Change Date")
            .action_name("win.change-date")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        when.add_suffix(&change);
        taken.add(&when);
        let camera = group("");
        camera.set_visible(false);

        let file = group("");
        file.add(&row_of("Name", &photo.name));
        file.add(&row_of("Size", &glib::format_size(photo.size_bytes)));
        let folder = row_of("Folder", &self.library.borrow().place(&photo));
        let show = gtk::Button::builder()
            .icon_name("folder-open-symbolic")
            .tooltip_text("Show in Its Folder")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        show.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            #[strong]
            photo,
            move |_| this.wish(Wish::ShowFolder(photo.clone()))
        ));
        folder.add_suffix(&show);
        file.add(&folder);

        if !photo.albums.is_empty() {
            let albums = group("Albums");
            for album in &photo.albums {
                let row = adw::ActionRow::builder().title(album).use_markup(false).build();
                let out = gtk::Button::builder()
                    .icon_name("list-remove-symbolic")
                    .tooltip_text("Take out of this album")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let album = album.clone();
                out.connect_clicked(clone!(
                    #[weak(rename_to = this)]
                    self,
                    #[strong]
                    photo,
                    move |_| this.wish(Wish::TakeOut(photo.clone(), album.clone()))
                ));
                row.add_suffix(&out);
                albums.add(&row);
            }
        }

        // What the photo says about itself is in its first piece.
        let Some(drive) = self.drive.borrow().clone() else { return };
        let id = photo.node_id.clone();
        glib::spawn_future_local(clone!(
            #[weak]
            camera,
            async move {
                let Ok(details) = work::run(move || drive.photo_details(id)).await else { return };
                if let Some(name) = &details.camera {
                    camera.add(&row_of("Camera", name));
                }
                let numbers = numbers_of(&details);
                if !numbers.is_empty() {
                    camera.add(&row_of("Settings", &numbers));
                }
                if let (Some(latitude), Some(longitude)) = (details.latitude, details.longitude) {
                    let row = row_of("Place", &format!("{latitude:.5}, {longitude:.5}"));
                    let map = gtk::Button::builder()
                        .icon_name("mark-location-symbolic")
                        .tooltip_text("Open in a Map App")
                        .valign(gtk::Align::Center)
                        .css_classes(["flat"])
                        .build();
                    map.connect_clicked(move |button| {
                        // An app of the desktop shows it. This one asks nobody for a map.
                        let place = gtk::UriLauncher::new(&format!("geo:{latitude},{longitude}"));
                        let window = button.root().and_downcast::<gtk::Window>();
                        let button = button.clone();
                        place.launch(window.as_ref(), gio::Cancellable::NONE, move |opened| {
                            if opened.is_err() {
                                button.set_sensitive(false);
                                button.set_tooltip_text(Some("There is no map app on this computer"));
                            }
                        });
                    });
                    row.add_suffix(&map);
                    camera.add(&row);
                }
                camera.set_visible(details.camera.is_some() || !numbers.is_empty() || details.latitude.is_some());
            }
        ));
    }

    // --- Zoom ---

    /// 1 is as large as the window. `place` stays where it is on screen.
    fn set_zoom(&self, zoom: f64, place: Option<(f64, f64)>) {
        let zoom = zoom.clamp(1.0, MOST_ZOOM);
        let before = self.zoom.replace(zoom);
        let (across, down) = (self.scroll.hadjustment(), self.scroll.vadjustment());
        let (width, height) = (f64::from(self.scroll.width()), f64::from(self.scroll.height()));
        #[allow(clippy::cast_possible_truncation)]
        let size = |length: f64| if zoom > 1.0 { (length * zoom) as i32 } else { -1 };
        self.picture.set_size_request(size(width), size(height));
        // As small as the window it would not grow beyond its own size.
        let fit = if zoom > 1.0 { gtk::ContentFit::Contain } else { gtk::ContentFit::ScaleDown };
        self.picture.set_content_fit(fit);
        if zoom > 1.0 {
            let (x, y) = place.unwrap_or((width / 2.0, height / 2.0));
            let by = zoom / before;
            let to = ((across.value() + x) * by - x, (down.value() + y) * by - y);
            across.set_upper((width * zoom).max(across.upper()));
            down.set_upper((height * zoom).max(down.upper()));
            across.set_value(to.0);
            down.set_value(to.1);
        }
    }

    // --- Mouse and keyboard ---

    fn connect(self: &Rc<Self>, back: &gtk::Button, elsewhere: &gtk::Button) {
        let on = |button: &gtk::Button, run: fn(&Rc<Self>)| {
            button.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| run(&this)
            ));
        };
        let open: fn(&Rc<Self>) = |this| {
            if let Some(photo) = this.now() {
                this.wish(Wish::OpenElsewhere(photo));
            }
        };
        on(back, |this| this.close());
        on(&self.before, |this| this.step(-1));
        on(&self.after, |this| this.step(1));
        on(&self.play, open);
        on(elsewhere, open);
        self.info.connect_toggled(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.show_details()
        ));

        let actions = gio::SimpleActionGroup::new();
        let action = |name: &str, run: fn(&Rc<Self>)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| run(&this)
            ));
            actions.add_action(&action);
        };
        action("elsewhere", open);
        action("folder", |this| {
            if let Some(photo) = this.now() {
                this.wish(Wish::ShowFolder(photo));
            }
        });
        action("full", |this| this.full_screen());
        self.root.insert_action_group("viewer", Some(&actions));

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, held| {
                let other = gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK;
                if held.intersects(other) {
                    return glib::Propagation::Proceed;
                }
                match key {
                    gdk::Key::Escape => {
                        let window = this.root.root().and_downcast::<gtk::Window>();
                        match window {
                            Some(window) if window.is_fullscreen() => window.unfullscreen(),
                            _ => this.close(),
                        }
                    }
                    gdk::Key::Left | gdk::Key::Page_Up => this.step(-1),
                    gdk::Key::Right | gdk::Key::Page_Down => this.step(1),
                    gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => this.set_zoom(this.zoom.get() * 1.5, None),
                    gdk::Key::minus | gdk::Key::KP_Subtract => this.set_zoom(this.zoom.get() / 1.5, None),
                    gdk::Key::_0 | gdk::Key::KP_0 => this.set_zoom(1.0, None),
                    gdk::Key::i => this.split.set_show_sidebar(!this.split.shows_sidebar()),
                    gdk::Key::f | gdk::Key::F11 => this.full_screen(),
                    gdk::Key::Delete => drop(this.root.activate_action("win.trash", None)),
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            }
        ));
        self.root.add_controller(keys);

        let place = Rc::new(Cell::new((0.0, 0.0)));
        let mouse = gtk::EventControllerMotion::new();
        mouse.connect_motion(clone!(
            #[strong]
            place,
            move |_, x, y| place.set((x, y))
        ));
        self.scroll.add_controller(mouse);
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        wheel.connect_scroll(clone!(
            #[weak(rename_to = this)]
            self,
            #[strong]
            place,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, _, by| {
                // Nothing to scroll while all of it is on screen, so the wheel makes it larger.
                this.set_zoom(this.zoom.get() * (-by * 0.25).exp(), Some(place.get()));
                glib::Propagation::Stop
            }
        ));
        self.scroll.add_controller(wheel);

        let twice = gtk::GestureClick::new();
        twice.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, count, x, y| {
                if count == 2 {
                    let zoom = if this.zoom.get() > 1.0 { 1.0 } else { 2.5 };
                    this.set_zoom(zoom, Some((x, y)));
                }
            }
        ));
        self.scroll.add_controller(twice);

        let from = Rc::new(Cell::new((0.0, 0.0)));
        let drag = gtk::GestureDrag::new();
        drag.connect_drag_begin(clone!(
            #[weak(rename_to = this)]
            self,
            #[strong]
            from,
            move |_, _, _| from.set((this.scroll.hadjustment().value(), this.scroll.vadjustment().value()))
        ));
        drag.connect_drag_update(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, x, y| {
                this.scroll.hadjustment().set_value(from.get().0 - x);
                this.scroll.vadjustment().set_value(from.get().1 - y);
            }
        ));
        self.scroll.add_controller(drag);

        let first = Rc::new(Cell::new(1.0));
        let pinch = gtk::GestureZoom::new();
        pinch.connect_begin(clone!(
            #[weak(rename_to = this)]
            self,
            #[strong]
            first,
            move |_, _| first.set(this.zoom.get())
        ));
        pinch.connect_scale_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |pinch, scale| this.set_zoom(first.get() * scale, pinch.bounding_box_center())
        ));
        self.scroll.add_controller(pinch);
    }

    fn full_screen(&self) {
        if let Some(window) = self.root.root().and_downcast::<gtk::Window>() {
            window.set_fullscreened(!window.is_fullscreen());
        }
    }
}

fn row_of(title: &str, text: &str) -> adw::ActionRow {
    adw::ActionRow::builder()
        .title(title)
        .subtitle(text)
        .subtitle_selectable(true)
        .css_classes(["property"])
        .use_markup(false)
        .build()
}

/// Such as "f/1.8 · 1/120 s · 24 mm · ISO 100".
fn numbers_of(details: &PhotoDetails) -> String {
    let exposure = |seconds: f64| {
        if seconds > 0.0 && seconds < 0.4 { format!("1/{:.0} s", 1.0 / seconds) } else { format!("{seconds:.1} s") }
    };
    [
        details.aperture.map(|number| format!("f/{number:.1}")),
        details.exposure.map(exposure),
        details.focal_length.map(|length| format!("{length:.0} mm")),
        details.iso.map(|iso| format!("ISO {iso}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}
