//! All photos and videos by month and day, and the albums. Files stays a page of its own: this one only
//! shows the same files in another way.

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use adw::prelude::*;
use drive_desktop::photos::{
    albums_of, between, days_of, has_words, is_video, lines_of, memories_of, photos_in, years_in, Album,
    Date, Day, Heading, Line, Memory, Photo,
};
use gtk::{
    gdk, gio,
    glib::{self, clone, BoxedAnyObject},
};

use crate::{
    menus::pop_up,
    previews::{Previews, Size},
    tile::{make_square, Tile},
};

/// Between the photos.
const GAP: i32 = 3;
/// How wide a photo wants to be, from large to small. From the third on, there are only months.
const TILES: [i32; 4] = [250, 165, 105, 64];
const ONLY_MONTHS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    All,
    Videos,
    Starred,
    Albums,
}

const VIEWS: [(View, &str); 4] =
    [(View::All, "All"), (View::Videos, "Videos"), (View::Starred, "Starred"), (View::Albums, "Albums")];

/// Which album is open. One of a person's own may have the same name as one that the app found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAlbum {
    pub name: String,
    pub own: bool,
}

pub enum Wish {
    /// One of these, with the others to go on to.
    Open(Vec<Photo>, usize),
    /// Something else is selected, or another album is open.
    Changed,
    Larger(bool),
}

/// The widgets of one line, of which only some are on screen.
struct LineView {
    month: gtk::Label,
    /// The names of days, in the same columns as the photos below.
    days: gtk::Grid,
    checks: RefCell<Vec<(gtk::CheckButton, Vec<String>)>>,
    tiles: gtk::Box,
    all: RefCell<Vec<Rc<Tile>>>,
    /// Whether its photos are in the tiles. The list keeps many more lines than are on screen, and those
    /// far away only take their room.
    filled: Cell<bool>,
    memories: gtk::ScrolledWindow,
    cards: gtk::Box,
    line: RefCell<Option<Line>>,
}

pub struct PhotosPage {
    root: gtk::Box,
    pages: gtk::Stack,
    chips: gtk::Box,
    chip: Vec<gtk::ToggleButton>,
    empty: adw::StatusPage,
    scroll: gtk::ScrolledWindow,
    list: gtk::ListView,
    lines: gio::ListStore,
    years: gtk::Box,
    albums_box: gtk::Box,
    bar: gtk::Revealer,
    /// In it.
    buttons: [gtk::Button; 5],
    narrow: Cell<bool>,
    count: gtk::Label,
    take_out: gtk::Button,
    star: gtk::Button,

    previews: Rc<Previews>,
    /// Everything, and what of it is on screen.
    days: RefCell<Rc<Vec<Day>>>,
    shown: RefCell<Vec<Day>>,
    today: Cell<i64>,
    view: Cell<View>,
    album: RefCell<Option<OpenAlbum>>,
    words: RefCell<String>,
    tiles: Cell<usize>,
    width: Cell<i32>,
    columns: Cell<usize>,
    selected: RefCell<HashSet<String>>,
    /// Where a selection with Shift begins.
    last: RefCell<Option<String>>,
    held: Cell<gdk::ModifierType>,
    views: RefCell<HashMap<gtk::ListItem, Rc<LineView>>>,
    /// The lines near the screen are looked for in a moment.
    looking: Cell<bool>,
    /// Changed by the app itself.
    settling: Cell<bool>,
    /// The page was just opened, and begins at its top as soon as it knows how wide it is.
    opening: Cell<bool>,

    wish: OnceCell<Box<dyn Fn(Wish)>>,
    menu: OnceCell<Box<dyn Fn() -> gio::Menu>>,
}

impl PhotosPage {
    pub fn new(previews: &Rc<Previews>, tiles: usize) -> Rc<Self> {
        let chips = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .css_classes(["chips"])
            .build();
        let mut chip: Vec<gtk::ToggleButton> = Vec::new();
        for (_, title) in VIEWS {
            let button = gtk::ToggleButton::builder().label(title).css_classes(["chip"]).build();
            button.set_group(chip.first());
            chips.append(&button);
            chip.push(button);
        }
        chip[0].set_active(true);

        let lines = gio::ListStore::new::<BoxedAnyObject>();
        let list = gtk::ListView::builder()
            .model(&gtk::NoSelection::new(Some(lines.clone())))
            .css_classes(["photos"])
            .build();
        list.update_property(&[gtk::accessible::Property::Label("Photos and videos")]);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .vexpand(true)
            .hexpand(true)
            .build();
        let years = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .css_classes(["years"])
            .build();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        // Its size is the room that the photos have.
        let room = gtk::DrawingArea::new();
        let over = gtk::Overlay::builder().child(&room).hexpand(true).build();
        over.add_overlay(&scroll);
        row.append(&over);
        row.append(&years);

        let albums_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes(["albums"]).build();
        let albums_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&albums_box)
            .vexpand(true)
            .build();
        let empty = adw::StatusPage::builder().vexpand(true).build();
        let pages = gtk::Stack::new();
        pages.add_named(&empty, Some("empty"));
        pages.add_named(&row, Some("photos"));
        pages.add_named(&albums_scroll, Some("albums"));

        let tool = |icon: &str, label: &str, action: &str| {
            let content = adw::ButtonContent::builder().icon_name(icon).label(label).can_shrink(true).build();
            gtk::Button::builder().child(&content).action_name(action).tooltip_text(label).css_classes(["flat"]).build()
        };
        let count = gtk::Label::builder()
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Stop selecting")
            .css_classes(["flat", "circular"])
            .build();
        let star = tool("starred-symbolic", "Star", "win.star");
        let take_out = tool("list-remove-symbolic", "Take Out", "win.take-out");
        let tools = gtk::Box::builder().spacing(6).css_classes(["toolbar"]).build();
        tools.append(&close);
        tools.append(&count);
        tools.append(&gtk::Box::builder().hexpand(true).build());
        let buttons = [
            tool("list-add-symbolic", "Add to Album", "win.add-to-album"),
            take_out.clone(),
            star.clone(),
            tool("document-save-symbolic", "Download", "win.save"),
            tool("user-trash-symbolic", "Move to Trash", "win.trash"),
        ];
        for button in &buttons {
            tools.append(button);
        }
        let bar = gtk::Revealer::builder()
            .child(&tools)
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .build();

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&chips);
        root.append(&pages);
        root.append(&bar);

        let this = Rc::new(Self {
            root,
            pages,
            chips,
            chip,
            empty,
            scroll,
            list,
            lines,
            years,
            albums_box,
            bar,
            buttons,
            narrow: Cell::new(false),
            count,
            take_out,
            star,
            previews: previews.clone(),
            days: RefCell::default(),
            shown: RefCell::default(),
            today: Cell::new(0),
            view: Cell::new(View::All),
            album: RefCell::default(),
            words: RefCell::default(),
            tiles: Cell::new(tiles.min(TILES.len() - 1)),
            width: Cell::new(0),
            columns: Cell::new(1),
            selected: RefCell::default(),
            last: RefCell::default(),
            held: Cell::new(gdk::ModifierType::empty()),
            views: RefCell::default(),
            looking: Cell::new(false),
            settling: Cell::new(false),
            opening: Cell::new(false),
            wish: OnceCell::new(),
            menu: OnceCell::new(),
        });
        this.list.set_factory(Some(&this.factory()));
        this.connect(&room, &close);
        this
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Without words on the buttons, which would make the window wider than it is.
    pub fn set_narrow(&self, narrow: bool) {
        self.narrow.set(narrow);
        self.name_buttons();
    }

    fn name_buttons(&self) {
        for button in &self.buttons {
            if let Some(content) = button.child().and_downcast::<adw::ButtonContent>() {
                let name = button.tooltip_text().filter(|_| !self.narrow.get());
                content.set_label(name.as_deref().unwrap_or_default());
            }
        }
    }

    pub fn connect_wish(&self, wish: impl Fn(Wish) + 'static) {
        let _ = self.wish.set(Box::new(wish));
    }

    pub fn set_menu(&self, menu: impl Fn() -> gio::Menu + 'static) {
        let _ = self.menu.set(Box::new(menu));
    }

    fn wish(&self, wish: Wish) {
        if let Some(tell) = self.wish.get() {
            tell(wish);
        }
    }

    // --- What is shown ---

    pub fn set_days(self: &Rc<Self>, days: Rc<Vec<Day>>, today: i64) {
        if *self.days.borrow() == days && self.today.replace(today) == today {
            return;
        }
        self.today.set(today);
        self.days.replace(days);
        self.show();
    }

    /// Everything that came out of the vault goes.
    pub fn forget(self: &Rc<Self>) {
        self.album.take();
        self.words.take();
        self.selected.take();
        self.last.take();
        self.days.take();
        self.chip[0].set_active(true);
        self.show();
    }

    pub fn album(&self) -> Option<OpenAlbum> {
        self.album.borrow().clone()
    }

    pub fn albums(&self) -> Vec<Album> {
        albums_of(&self.days.borrow())
    }

    pub fn open_album(self: &Rc<Self>, album: Option<OpenAlbum>) {
        self.unselect();
        self.album.replace(album);
        self.show();
        self.to_top();
        self.wish(Wish::Changed);
    }

    pub fn search(self: &Rc<Self>, words: &str) {
        if self.words.replace(words.trim().to_string()) != words.trim() {
            self.show();
        }
    }

    pub fn resize(self: &Rc<Self>, larger: bool) {
        let now = self.tiles.get();
        let next = if larger { now.saturating_sub(1) } else { (now + 1).min(TILES.len() - 1) };
        if next != now {
            let top = self.on_top();
            self.tiles.set(next);
            self.columns.set(self.fitting());
            // All lines have other photos in them now, and at another size.
            let focused = self.list.focus_child().is_some();
            self.lines.remove_all();
            self.show();
            self.go_to(top.clone());
            match top {
                Some(top) if focused => self.focus(&top),
                None if focused => self.focus_first(),
                _ => {}
            }
        }
    }

    pub fn tiles(&self) -> usize {
        self.tiles.get()
    }

    /// Draws everything that depends on what is chosen at the top.
    fn show(self: &Rc<Self>) {
        let all = self.days.borrow().clone();
        let words = self.words.borrow().clone();
        // Its last photo was taken out, here or on another device.
        let open = self.album();
        let album = open.as_ref().and_then(|open| {
            self.albums().into_iter().find(|album| album.name == open.name && album.own == open.own)
        });
        if open.is_some() && album.is_none() && !all.is_empty() {
            self.album.take();
            self.wish(Wish::Changed);
        }
        let view = self.view.get();
        let whole = album.is_none() && words.is_empty();
        self.chips.set_visible(whole && !all.is_empty());

        if whole && view == View::Albums && !all.is_empty() {
            self.shown.take();
            self.show_albums();
            self.pages.set_visible_child_name("albums");
            return self.selection_changed();
        }
        let of = |photos: Vec<Photo>| {
            let today = self.today.get();
            days_of(&photos, today, day_here)
        };
        let shown: Vec<Day> = if let Some(album) = album {
            of(album.photos)
        } else if !words.is_empty() {
            of(photos_in(&all).filter(|photo| has_words(photo, &words)).cloned().collect())
        } else {
            match view {
                View::Videos => of(photos_in(&all).filter(|photo| is_video(photo)).cloned().collect()),
                View::Starred => of(photos_in(&all).filter(|photo| photo.starred).cloned().collect()),
                View::All | View::Albums => all.to_vec(),
            }
        };
        let memories = if whole && view == View::All { memories_of(&all, self.today.get()) } else { Vec::new() };
        // Nothing stays selected that is not on screen any more.
        let there: HashSet<&str> = photos_in(&shown).map(|photo| photo.node_id.as_str()).collect();
        self.selected.borrow_mut().retain(|id| there.contains(id.as_str()));

        if shown.is_empty() {
            let (icon, title, text) = match view {
                _ if !words.is_empty() => ("edit-find-symbolic", "Nothing Found", "Try another word, or the name of an album."),
                _ if all.is_empty() => (
                    "image-x-generic-symbolic",
                    "No Photos Yet",
                    "Pictures and videos in your drive show up here. The app on your phone can add new ones by itself.",
                ),
                View::Videos => ("video-x-generic-symbolic", "No Videos Yet", "Videos in your drive show up here."),
                _ => ("starred-symbolic", "Nothing Starred Yet", "Star the photos you like most to find them here."),
            };
            self.empty.set_icon_name(Some(icon));
            self.empty.set_title(title);
            self.empty.set_description(Some(text));
        }
        self.pages.set_visible_child_name(if shown.is_empty() { "empty" } else { "photos" });
        self.show_lines(lines_of(&shown, memories, self.columns.get(), self.tiles.get() >= ONLY_MONTHS));
        self.shown.replace(shown);
        self.selection_changed();
    }

    /// Only what changed is replaced, so that the page does not jump while somebody looks at it.
    fn show_lines(self: &Rc<Self>, lines: Vec<Line>) {
        let old: Vec<BoxedAnyObject> = self.lines.iter().flatten().collect();
        let same = |old: &BoxedAnyObject, new: &Line| *old.borrow::<Line>() == *new;
        let start = old.iter().zip(&lines).take_while(|(old, new)| same(old, new)).count();
        let rest = old[start..].iter().rev().zip(lines[start..].iter().rev());
        let end = rest.take_while(|(old, new)| same(old, new)).count();
        let count = |number: usize| u32::try_from(number).expect("fewer lines than that");
        self.show_years(&years_in(&lines));
        let new = lines.len() - start - end;
        let new: Vec<BoxedAnyObject> = lines.into_iter().skip(start).take(new).map(BoxedAnyObject::new).collect();
        let gone = old.len() - start - end;
        if gone > 0 || !new.is_empty() {
            self.lines.splice(count(start), count(gone), &new);
        }
    }

    /// A way to jump to a year, if there are several.
    fn show_years(self: &Rc<Self>, years: &[(i32, usize)]) {
        while let Some(child) = self.years.first_child() {
            self.years.remove(&child);
        }
        self.years.set_visible(years.len() > 1);
        // As many as fit next to a small window, the first and the last always.
        let step = years.len().div_ceil(14).max(1);
        for (at, (year, line)) in years.iter().enumerate() {
            if at % step != 0 && at + 1 != years.len() {
                continue;
            }
            let button = gtk::Button::builder().label(year.to_string()).css_classes(["flat", "caption"]).build();
            button.set_tooltip_text(Some(&format!("Go to {year}")));
            let line = u32::try_from(*line).unwrap_or(0);
            button.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.bring_to_top(line)
            ));
            self.years.append(&button);
        }
    }

    /// The list only scrolls as far as it has to, and then the line may be at the bottom.
    fn bring_to_top(self: &Rc<Self>, at: u32) {
        let wanted = self.lines.item(at).and_downcast::<BoxedAnyObject>();
        let Some(wanted) = wanted.map(|line| line.borrow::<Line>().clone()) else { return };
        self.list.scroll_to(at, gtk::ListScrollFlags::NONE, None);
        // Again, as the lines on the way only now tell how high they are.
        for later in [30, 90] {
            let wanted = wanted.clone();
            glib::timeout_add_local_once(
                std::time::Duration::from_millis(later),
                clone!(
                    #[weak(rename_to = this)]
                    self,
                    move || {
                        let view = {
                            let views = this.views.borrow();
                            views.values().find(|view| view.line.borrow().as_ref() == Some(&wanted)).cloned()
                        };
                        let line = view.and_then(|view| view.month.parent());
                        let zero = gtk::graphene::Point::new(0.0, 0.0);
                        if let Some(place) = line.and_then(|line| line.compute_point(&this.scroll, &zero)) {
                            let down = this.scroll.vadjustment();
                            down.set_value(down.value() + f64::from(place.y()));
                        }
                    }
                ),
            );
        }
    }

    fn to_top(&self) {
        if self.lines.n_items() > 0 {
            self.list.scroll_to(0, gtk::ListScrollFlags::NONE, None);
        }
    }

    /// The first whole photo on screen.
    fn on_top(&self) -> Option<String> {
        if self.scroll.vadjustment().value() < 1.0 {
            return None;
        }
        let mut top: Option<(f32, String)> = None;
        for view in self.views.borrow().values() {
            let first = view.all.borrow().first().cloned();
            let (Some(tile), true) = (first, view.tiles.is_mapped()) else { continue };
            let Some(photo) = tile.photo() else { continue };
            let Some(place) = tile.root.compute_point(&self.scroll, &gtk::graphene::Point::new(0.0, 0.0)) else { continue };
            if place.y() >= 0.0 && top.as_ref().is_none_or(|(y, _)| place.y() < *y) {
                top = Some((place.y(), photo.node_id.clone()));
            }
        }
        top.map(|(_, id)| id)
    }

    fn line_of(&self, id: &str) -> Option<u32> {
        (0..self.lines.n_items()).find(|at| {
            let line = self.lines.item(*at).and_downcast::<BoxedAnyObject>();
            line.is_some_and(|line| match &*line.borrow::<Line>() {
                Line::Photos(photos) => photos.iter().any(|photo| photo.node_id == id),
                _ => false,
            })
        })
    }

    pub fn go_to(&self, id: Option<String>) {
        if let Some(line) = id.and_then(|id| self.line_of(&id)) {
            self.list.scroll_to(line, gtk::ListScrollFlags::NONE, None);
        }
    }

    /// Where the photo is that was looked at last, and ready for the arrow keys.
    pub fn come_back_to(self: &Rc<Self>, id: &str) {
        self.go_to(Some(id.to_string()));
        self.focus(id);
    }

    /// At the top, and ready for the arrow keys.
    pub fn begin(self: &Rc<Self>) {
        self.opening.set(true);
        self.focus_first();
        glib::timeout_add_local_once(
            std::time::Duration::from_millis(400),
            clone!(
                #[weak(rename_to = this)]
                self,
                move || this.opening.set(false)
            ),
        );
    }

    fn focus_first(self: &Rc<Self>) {
        let first = photos_in(&self.shown.borrow()).next().map(|photo| photo.node_id.clone());
        let Some(first) = first else { return };
        self.focus(&first);
        // The names above it, and the memories, are part of it.
        glib::timeout_add_local_once(
            std::time::Duration::from_millis(60),
            clone!(
                #[weak(rename_to = this)]
                self,
                move || {
                    this.to_top();
                    this.scroll.vadjustment().set_value(0.0);
                }
            ),
        );
    }

    fn focus(self: &Rc<Self>, id: &str) {
        let id = id.to_string();
        // Later, as its line may only come on screen now.
        glib::timeout_add_local_once(
            std::time::Duration::from_millis(30),
            clone!(
                #[weak(rename_to = this)]
                self,
                move || {
                    this.look();
                    if let Some(tile) = this.tile_of(&id) {
                        tile.button.grab_focus();
                    }
                }
            ),
        );
    }

    fn tile_of(&self, id: &str) -> Option<Rc<Tile>> {
        let views = self.views.borrow();
        views.values().find_map(|view| view.all.borrow().iter().find(|tile| tile.is_of(id)).cloned())
    }

    // --- The lines ---

    fn factory(self: &Rc<Self>) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().expect("a line");
                item.set_activatable(false);
                item.set_focusable(false);
                let view = this.new_line();
                let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
                root.append(&view.month);
                root.append(&view.days);
                root.append(&view.tiles);
                root.append(&view.memories);
                item.set_child(Some(&root));
                this.views.borrow_mut().insert(item.clone(), view);
            }
        ));
        factory.connect_bind(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().expect("a line");
                let view = this.views.borrow().get(item).cloned();
                if let (Some(view), Some(line)) = (view, item.item().and_downcast::<BoxedAnyObject>()) {
                    let line = line.borrow::<Line>().clone();
                    this.fill(&view, line);
                }
            }
        ));
        factory.connect_unbind(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().expect("a line");
                if let Some(view) = this.views.borrow().get(item) {
                    view.line.take();
                    view.filled.set(false);
                    for tile in view.all.borrow().iter() {
                        tile.set_photo(None);
                    }
                }
            }
        ));
        factory.connect_teardown(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().expect("a line");
                let gone = this.views.borrow_mut().remove(item);
                drop(gone);
            }
        ));
        factory
    }

    fn new_line(self: &Rc<Self>) -> Rc<LineView> {
        let month = gtk::Label::builder().xalign(0.0).css_classes(["title-2", "month"]).build();
        let days = gtk::Grid::builder().column_homogeneous(true).column_spacing(GAP).css_classes(["days"]).build();
        let tiles = gtk::Box::builder().spacing(GAP).homogeneous(true).css_classes(["tiles"]).build();
        let cards = gtk::Box::builder().spacing(9).homogeneous(true).css_classes(["memories"]).build();
        let memories = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .child(&cards)
            .build();
        Rc::new(LineView {
            month,
            days,
            checks: RefCell::default(),
            tiles,
            all: RefCell::default(),
            filled: Cell::new(false),
            memories,
            cards,
            line: RefCell::default(),
        })
    }

    fn fill_days(self: &Rc<Self>, view: &LineView, days: &[Heading]) {
        while let Some(child) = view.days.first_child() {
            view.days.remove(&child);
        }
        let mut checks = Vec::new();
        for day in days {
            let name = day_name(day.number, self.today.get());
            let label = gtk::Label::builder()
                .label(&name)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .css_classes(["heading"])
                .build();
            let check = gtk::CheckButton::builder()
                .css_classes(["selection-mode"])
                .tooltip_text("Select this day")
                .build();
            check.update_property(&[gtk::accessible::Property::Label(&format!("Select {name}"))]);
            let photos = day.photos.clone();
            check.connect_toggled(clone!(
                #[weak(rename_to = this)]
                self,
                move |check| {
                    if !this.settling.get() {
                        this.select(photos.clone(), check.is_active());
                    }
                }
            ));
            let row = gtk::Box::builder().spacing(6).css_classes(["day"]).build();
            row.append(&label);
            row.append(&check);
            let number = |count: usize| i32::try_from(count).unwrap_or(1);
            view.days.attach(&row, number(day.column), 0, number(day.span), 1);
            checks.push((check, day.photos.clone()));
        }
        // Each column takes its room, also those without a name above.
        for column in 0..self.columns.get() {
            let nothing = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            view.days.attach(&nothing, i32::try_from(column).unwrap_or(0), 1, 1, 1);
        }
        view.checks.replace(checks);
    }

    fn fill(self: &Rc<Self>, view: &Rc<LineView>, line: Line) {
        view.month.set_visible(matches!(line, Line::Month { .. }));
        view.days.set_visible(matches!(line, Line::Days(_)));
        view.tiles.set_visible(matches!(line, Line::Photos(_)));
        view.memories.set_visible(matches!(line, Line::Memories(_)));
        match &line {
            Line::Month { year, month } => view.month.set_text(&month_name(*year, *month, self.today.get())),
            Line::Days(days) => self.fill_days(view, days),
            Line::Memories(memories) => self.fill_memories(view, memories),
            Line::Photos(_) => {
                for tile in view.all.borrow().iter() {
                    tile.root.set_visible(false);
                }
                view.filled.set(false);
                view.tiles.set_height_request(self.side());
                self.look_soon();
            }
        }
        view.line.replace(Some(line));
        self.mark(view);
    }

    /// How large a photo is in this window.
    fn side(&self) -> i32 {
        // As much as the lines have at their edges, see the style.
        const EDGES: i32 = 12;
        let columns = i32::try_from(self.columns.get()).unwrap_or(1).max(1);
        ((self.width.get() - EDGES - GAP * (columns - 1)) / columns).max(24)
    }

    fn look_soon(self: &Rc<Self>) {
        if !self.looking.replace(true) {
            glib::timeout_add_local_once(
                std::time::Duration::from_millis(15),
                clone!(
                    #[weak(rename_to = this)]
                    self,
                    move || this.look()
                ),
            );
        }
    }

    /// Whether this line is on screen, or will soon be.
    fn is_near(&self, view: &LineView) -> bool {
        let zero = gtk::graphene::Point::new(0.0, 0.0);
        let Some(place) = view.tiles.compute_point(&self.scroll, &zero) else { return false };
        #[allow(clippy::cast_precision_loss)]
        let height = self.scroll.height().max(1) as f32;
        view.tiles.is_mapped() && place.y() > -height && place.y() < height * 2.0
    }

    /// Fills the lines that are on screen or close to it.
    fn look(self: &Rc<Self>) {
        self.looking.set(false);
        let views: Vec<Rc<LineView>> = self.views.borrow().values().cloned().collect();
        for view in views {
            if view.filled.get() || !self.is_near(&view) {
                continue;
            }
            let Some(Line::Photos(photos)) = view.line.borrow().clone() else { continue };
            view.filled.set(true);
            {
                let columns = self.columns.get();
                let mut all = view.all.borrow_mut();
                while all.len() < columns {
                    let tile = self.new_tile();
                    view.tiles.append(&tile.root);
                    all.push(tile);
                }
                while all.len() > columns
                    && let Some(tile) = all.pop()
                {
                    view.tiles.remove(&tile.root);
                }
                for (at, tile) in all.iter().enumerate() {
                    self.fill_tile(&view, tile, photos.get(at));
                }
            }
            self.mark(&view);
        }
    }

    fn size(&self) -> Size {
        let real = TILES[self.tiles.get()] * self.root.scale_factor();
        if real <= 170 { Size::Small } else { Size::Normal }
    }

    fn fill_tile(self: &Rc<Self>, view: &Rc<LineView>, tile: &Rc<Tile>, photo: Option<&Photo>) {
        tile.set_photo(photo);
        let Some(photo) = photo else { return };
        let id = photo.node_id.clone();
        let (this, line) = (Rc::downgrade(self), Rc::downgrade(view));
        let (still, show) = (Rc::downgrade(tile), Rc::downgrade(tile));
        self.previews.show(
            photo,
            self.size(),
            move || {
                let (Some(this), Some(line), Some(tile)) = (this.upgrade(), line.upgrade(), still.upgrade()) else {
                    return false;
                };
                let near = tile.is_of(&id) && this.is_near(&line);
                if !near {
                    // Asked for again when it comes back.
                    line.filled.set(false);
                }
                near
            },
            move |picture| {
                if let Some(tile) = show.upgrade() {
                    tile.show(picture);
                }
            },
        );
    }

    fn new_tile(self: &Rc<Self>) -> Rc<Tile> {
        let tile = Rc::new(Tile::new());
        let held = gtk::GestureClick::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        held.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            move |click, _, _, _| this.held.set(click.current_event_state())
        ));
        tile.button.add_controller(held);
        tile.button.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            tile,
            move |_| {
                if let Some(photo) = tile.photo() {
                    let held = this.held.replace(gdk::ModifierType::empty());
                    this.clicked(&photo, held);
                }
            }
        ));
        tile.check.connect_toggled(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            tile,
            move |check| {
                if let (Some(photo), false) = (tile.photo(), this.settling.get()) {
                    this.last.replace(Some(photo.node_id.clone()));
                    this.select(vec![photo.node_id.clone()], check.is_active());
                }
            }
        ));
        let menu = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        menu.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            tile,
            move |click, _, x, y| {
                click.set_state(gtk::EventSequenceState::Claimed);
                this.menu_for(&tile, Some((x, y)));
            }
        ));
        tile.button.add_controller(menu);
        let hold = gtk::GestureLongPress::builder().touch_only(true).build();
        hold.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            tile,
            move |hold, _, _| {
                if let Some(photo) = tile.photo() {
                    hold.set_state(gtk::EventSequenceState::Claimed);
                    this.last.replace(Some(photo.node_id.clone()));
                    this.select(vec![photo.node_id.clone()], true);
                }
            }
        ));
        tile.button.add_controller(hold);
        tile
    }

    fn fill_memories(self: &Rc<Self>, view: &LineView, memories: &[Memory]) {
        while let Some(child) = view.cards.first_child() {
            view.cards.remove(&child);
        }
        for memory in memories {
            let title = memory.title();
            let card = self.card(&memory.photos[0], 150, 190);
            let name = gtk::Label::builder()
                .label(&title)
                .xalign(0.0)
                .valign(gtk::Align::End)
                .css_classes(["heading", "on-picture"])
                .build();
            card.0.add_overlay(&name);
            card.1.update_property(&[gtk::accessible::Property::Label(&title)]);
            let photos = memory.photos.clone();
            card.1.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.wish(Wish::Open(photos.clone(), 0))
            ));
            view.cards.append(&card.1);
        }
    }

    /// A picture to click on, that stands for more.
    fn card(&self, photo: &Photo, width: i32, height: i32) -> (gtk::Overlay, gtk::Button) {
        let picture = gtk::Picture::builder().content_fit(gtk::ContentFit::Cover).can_shrink(true).build();
        let inside = gtk::Overlay::builder().child(&picture).build();
        let button = gtk::Button::builder()
            .child(&inside)
            .overflow(gtk::Overflow::Hidden)
            .width_request(width)
            .height_request(height)
            .css_classes(["picture-card"])
            .build();
        let icon = if is_video(photo) { "video-x-generic-symbolic" } else { "image-x-generic-symbolic" };
        let sign = gtk::Image::builder().icon_name(icon).pixel_size(32).css_classes(["dim-label"]).build();
        inside.add_overlay(&sign);
        let (still, show) = (picture.downgrade(), picture.downgrade());
        self.previews.show(
            photo,
            Size::Normal,
            move || still.upgrade().is_some(),
            move |texture| {
                if let Some(picture) = show.upgrade() {
                    picture.set_paintable(Some(texture));
                    sign.set_visible(false);
                }
            },
        );
        (inside, button)
    }

    fn show_albums(self: &Rc<Self>) {
        while let Some(child) = self.albums_box.first_child() {
            self.albums_box.remove(&child);
        }
        let (own, found): (Vec<Album>, Vec<Album>) = self.albums().into_iter().partition(|album| album.own);
        let hint = "To make one, select photos and choose Add to Album.";
        for (title, albums, small) in [("Your Albums", own, false), ("Found by the App", found, true)] {
            let heading = gtk::Label::builder().label(title).xalign(0.0).css_classes(["title-4", "month"]).build();
            if albums.is_empty() {
                if !small {
                    self.albums_box.append(&heading);
                    let hint = gtk::Label::builder()
                        .label(hint)
                        .xalign(0.0)
                        .wrap(true)
                        .css_classes(["dim-label", "day"])
                        .build();
                    self.albums_box.append(&hint);
                }
                continue;
            }
            self.albums_box.append(&heading);
            let grid = gtk::FlowBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .homogeneous(true)
                .min_children_per_line(2)
                .max_children_per_line(if small { 12 } else { 8 })
                .halign(gtk::Align::Start)
                .row_spacing(12)
                .column_spacing(12)
                .build();
            for album in albums {
                grid.append(&self.album_card(&album));
            }
            self.albums_box.append(&grid);
        }
    }

    fn album_card(self: &Rc<Self>, album: &Album) -> gtk::Widget {
        let column = gtk::Box::new(gtk::Orientation::Vertical, 3);
        let count = match (album.photos.len(), album.photos.iter().all(is_a_video)) {
            (1, true) => "1 video".to_string(),
            (count, true) => format!("{count} videos"),
            (count, false) => photos(count),
        };
        if let Some(cover) = album.cover() {
            let (_, button) = self.card(cover, -1, -1);
            let square = adw::Bin::builder().child(&button).width_request(if album.own { 165 } else { 110 }).build();
            make_square(&square);
            button.update_property(&[gtk::accessible::Property::Label(&format!("{}, {count}", album.name))]);
            let open = OpenAlbum { name: album.name.clone(), own: album.own };
            button.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.open_album(Some(open.clone()))
            ));
            column.append(&square);
        }
        let name = gtk::Label::builder()
            .label(&album.name)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .margin_top(3)
            .build();
        column.append(&name);
        let count = gtk::Label::builder()
            .label(&count)
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build();
        column.append(&count);
        column.upcast()
    }

    // --- Selecting ---

    pub fn selected(&self) -> Vec<Photo> {
        let selected = self.selected.borrow();
        photos_in(&self.shown.borrow()).filter(|photo| selected.contains(&photo.node_id)).cloned().collect()
    }

    pub fn unselect(&self) {
        self.selected.borrow_mut().clear();
        self.last.take();
        self.selection_changed();
    }

    pub fn select_all(&self) {
        let all = photos_in(&self.shown.borrow()).map(|photo| photo.node_id.clone()).collect();
        self.selected.replace(all);
        self.selection_changed();
    }

    fn select(&self, ids: Vec<String>, on: bool) {
        {
            let mut selected = self.selected.borrow_mut();
            for id in ids {
                if on {
                    selected.insert(id);
                } else {
                    selected.remove(&id);
                }
            }
        }
        self.selection_changed();
    }

    fn clicked(self: &Rc<Self>, photo: &Photo, held: gdk::ModifierType) {
        let id = photo.node_id.clone();
        let from = self.last.borrow().clone();
        if held.contains(gdk::ModifierType::SHIFT_MASK)
            && let Some(from) = from
        {
            let all: Vec<Photo> = photos_in(&self.shown.borrow()).cloned().collect();
            return self.select(between(&all, &from, &id).into_iter().collect(), true);
        }
        // Once something is selected, a click selects more, as on the phone.
        let selecting = !self.selected.borrow().is_empty();
        if selecting || held.contains(gdk::ModifierType::CONTROL_MASK) {
            let on = !self.selected.borrow().contains(&id);
            self.last.replace(Some(id.clone()));
            return self.select(vec![id], on);
        }
        let all: Vec<Photo> = photos_in(&self.shown.borrow()).cloned().collect();
        if let Some(at) = all.iter().position(|one| one.node_id == id) {
            self.wish(Wish::Open(all, at));
        }
    }

    fn menu_for(self: &Rc<Self>, tile: &Rc<Tile>, place: Option<(f64, f64)>) {
        let (Some(photo), Some(menu)) = (tile.photo(), self.menu.get()) else { return };
        if !self.selected.borrow().contains(&photo.node_id) {
            self.selected.replace(HashSet::from([photo.node_id.clone()]));
            self.last.replace(Some(photo.node_id.clone()));
            self.selection_changed();
        }
        let button = tile.button.clone();
        pop_up(self.root.upcast_ref(), &menu(), tile.button.upcast_ref(), place, move || {
            button.grab_focus();
        });
    }

    fn selection_changed(&self) {
        let views: Vec<Rc<LineView>> = self.views.borrow().values().cloned().collect();
        for view in views {
            self.mark(&view);
        }
        let selected = self.selected();
        if selected.is_empty() {
            self.list.remove_css_class("selecting");
        } else {
            self.list.add_css_class("selecting");
            self.count.set_text(&format!("{} selected", selected.len()));
            let all_starred = selected.iter().all(|photo| photo.starred);
            self.star.set_action_name(Some(if all_starred { "win.unstar" } else { "win.star" }));
            self.star.set_tooltip_text(Some(if all_starred { "Remove Star" } else { "Star" }));
            self.name_buttons();
            self.take_out.set_visible(self.album.borrow().as_ref().is_some_and(|album| album.own));
        }
        self.bar.set_reveal_child(!selected.is_empty());
        self.wish(Wish::Changed);
    }

    /// Shows what is selected in this line.
    fn mark(&self, view: &LineView) {
        let selected = self.selected.borrow();
        self.settling.set(true);
        for tile in view.all.borrow().iter() {
            let on = tile.photo().is_some_and(|photo| selected.contains(&photo.node_id));
            tile.set_selected(on);
        }
        for (check, photos) in view.checks.borrow().iter() {
            check.set_active(photos.iter().all(|id| selected.contains(id)));
        }
        self.settling.set(false);
    }

    // --- Mouse and keyboard ---

    fn connect(self: &Rc<Self>, room: &gtk::DrawingArea, close: &gtk::Button) {
        for (button, (view, _)) in self.chip.iter().zip(VIEWS) {
            button.connect_toggled(clone!(
                #[weak(rename_to = this)]
                self,
                move |button| {
                    if button.is_active() && this.view.replace(view) != view {
                        this.unselect();
                        this.show();
                        this.to_top();
                    }
                }
            ));
        }
        close.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.unselect()
        ));
        room.connect_resize(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, width, _| {
                this.width.set(width);
                // Not while the window hands out its room.
                glib::idle_add_local_once(clone!(
                    #[weak]
                    this,
                    move || this.arrange()
                ));
            }
        ));

        self.scroll.vadjustment().connect_value_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.look_soon()
        ));
        self.list.connect_map(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.look_soon()
        ));

        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        wheel.connect_scroll(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |wheel, _, by| {
                if !wheel.current_event_state().contains(gdk::ModifierType::CONTROL_MASK) || by == 0.0 {
                    return glib::Propagation::Proceed;
                }
                this.wish(Wish::Larger(by < 0.0));
                glib::Propagation::Stop
            }
        ));
        self.scroll.add_controller(wheel);

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, held| {
                if this.key(key, held) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
            }
        ));
        self.scroll.add_controller(keys);
    }

    /// As many columns as the window has room for.
    fn fitting(&self) -> usize {
        let wide = TILES[self.tiles.get()];
        usize::try_from((self.width.get() + GAP) / (wide + GAP)).unwrap_or(1).max(2)
    }

    fn arrange(self: &Rc<Self>) {
        let columns = self.fitting();
        if self.width.get() > 0 && self.columns.get() != columns {
            let top = self.on_top();
            let focused = self.list.focus_child().is_some();
            self.columns.set(columns);
            self.lines.remove_all();
            self.show();
            self.go_to(top.clone());
            match top {
                _ if self.opening.get() => self.focus_first(),
                Some(top) if focused => self.focus(&top),
                None if focused => self.focus_first(),
                _ => {}
            }
        }
    }

    fn key(self: &Rc<Self>, key: gdk::Key, held: gdk::ModifierType) -> bool {
        let command = held.contains(gdk::ModifierType::CONTROL_MASK);
        if held.contains(gdk::ModifierType::ALT_MASK) {
            return false;
        }
        match key {
            gdk::Key::Escape if !self.selected.borrow().is_empty() => {
                self.unselect();
                return true;
            }
            gdk::Key::a if command => {
                self.select_all();
                return true;
            }
            _ => {}
        }
        // The rest is about the photo that has the focus.
        let focused = self.views.borrow().values().find_map(|view| {
            view.all.borrow().iter().find(|tile| tile.button.has_focus()).cloned()
        });
        let Some(tile) = focused else { return false };
        let Some(photo) = tile.photo() else { return false };
        let id = photo.node_id.as_str();
        match key {
            gdk::Key::space => {
                let on = !self.selected.borrow().contains(id);
                self.last.replace(Some(id.to_string()));
                self.select(vec![id.to_string()], on);
                return true;
            }
            gdk::Key::Menu => {
                self.menu_for(&tile, None);
                return true;
            }
            gdk::Key::F10 if held.contains(gdk::ModifierType::SHIFT_MASK) => {
                self.menu_for(&tile, None);
                return true;
            }
            _ => {}
        }
        if command {
            return false;
        }
        let next = match key {
            gdk::Key::Left => self.beside(id, -1),
            gdk::Key::Right => self.beside(id, 1),
            gdk::Key::Up => self.above(id, false),
            gdk::Key::Down => self.above(id, true),
            _ => return false,
        };
        let Some(next) = next else { return key != gdk::Key::Up };
        if held.contains(gdk::ModifierType::SHIFT_MASK) {
            self.select(vec![id.to_string(), next.clone()], true);
        }
        self.come_back_to(&next);
        true
    }

    fn beside(&self, id: &str, by: isize) -> Option<String> {
        let shown = self.shown.borrow();
        let all: Vec<&Photo> = photos_in(&shown).collect();
        let at = all.iter().position(|photo| photo.node_id == id)?;
        Some(all.get(at.checked_add_signed(by)?)?.node_id.clone())
    }

    /// The photo in the same column of the next line of photos, or the last one there.
    fn above(&self, id: &str, below: bool) -> Option<String> {
        let from = self.line_of(id)?;
        let photos = |at: u32| {
            let line = self.lines.item(at).and_downcast::<BoxedAnyObject>()?;
            match &*line.borrow::<Line>() {
                Line::Photos(photos) => Some(photos.clone()),
                _ => None,
            }
        };
        let column = photos(from)?.iter().position(|photo| photo.node_id == id)?;
        let line = if below {
            (from + 1..self.lines.n_items()).find_map(photos)
        } else {
            (0..from).rev().find_map(photos)
        }?;
        line.get(column).or(line.last()).map(|photo| photo.node_id.clone())
    }
}

fn is_a_video(photo: &Photo) -> bool {
    is_video(photo)
}

/// "1 photo" or "12 photos".
pub fn photos(count: usize) -> String {
    if count == 1 { "1 photo".to_string() } else { format!("{count} photos") }
}

/// Which day it was here at this moment, in days since 1970.
pub fn day_here(unix: i64) -> i64 {
    let offset = glib::DateTime::from_unix_local(unix).map_or(0, |at| at.utc_offset().as_seconds());
    (unix + offset).div_euclid(86_400)
}

pub fn today() -> i64 {
    day_here(glib::DateTime::now_utc().map_or(0, |now| now.to_unix()))
}

fn name_of(date: Date, format: &str) -> String {
    glib::DateTime::from_utc(date.year, date.month.into(), date.day.into(), 0, 0, 0.0)
        .and_then(|date| date.format(format))
        .map(Into::into)
        .unwrap_or_default()
}

fn month_name(year: i32, month: u8, today: i64) -> String {
    let format = if year == Date::from_days(today).year { "%B" } else { "%B %Y" };
    name_of(Date { year, month, day: 1 }, format)
}

fn day_name(number: i64, today: i64) -> String {
    let date = Date::from_days(number);
    match today - number {
        0 => "Today".to_string(),
        1 => "Yesterday".to_string(),
        _ if date.year == Date::from_days(today).year => name_of(date, "%a, %-d %b"),
        _ => name_of(date, "%a, %-d %b %Y"),
    }
}
