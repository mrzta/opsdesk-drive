//! The list of files and folders. It shows what it is given and says what the person wants; what that
//! means for the drive is in `drive_page`.

use std::{
    cell::{Cell, OnceCell, RefCell},
    cmp::Ordering,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use adw::prelude::*;
use drive_desktop::{photos::belongs, settings::Sort, NodeSummary};
use gtk::{
    gdk, gio,
    glib::{self, clone, BoxedAnyObject},
};

use crate::{
    menus::pop_up,
    previews::{Previews, Size},
    when,
};

/// One line of the list.
#[derive(Clone)]
pub struct Row {
    pub node: NodeSummary,
    /// The folder that it is in, in words.
    pub place: String,
    key: glib::FilenameCollationKey,
}

impl Row {
    pub fn new(node: &NodeSummary, place: String) -> Self {
        // As the desktop's own file manager sorts: "Photo 2" before "Photo 10".
        Self { node: node.clone(), place, key: glib::FilenameCollationKey::from(&node.name) }
    }

    fn looks_like(&self, other: &Self) -> bool {
        self.node == other.node && self.place == other.place
    }
}

/// Why there may be nothing in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Folder,
    Starred,
    Found,
}

/// What the person wants.
pub enum Wish {
    Open(NodeSummary),
    Star(NodeSummary),
    Upload { files: Vec<PathBuf>, unreadable: usize },
    Sorted(Sort, bool),
    Selected,
}

pub struct FilesPage {
    previews: Rc<Previews>,
    pages: gtk::Stack,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
    view: gtk::ColumnView,
    /// By name, last change and size.
    columns: OnceCell<[gtk::ColumnViewColumn; 3]>,
    kind: Cell<Kind>,
    narrow: Cell<bool>,
    /// Makes the menu for what is selected.
    menu: OnceCell<Box<dyn Fn() -> gio::Menu>>,
    wish: OnceCell<Box<dyn Fn(Wish)>>,
    selected_after: RefCell<Option<String>>,
}

impl FilesPage {
    pub fn new(previews: &Rc<Previews>) -> Rc<Self> {
        let store = gio::ListStore::new::<BoxedAnyObject>();
        let folders_first = gtk::CustomSorter::new(|a, b| {
            compare(a, b, |a, b| b.node.is_dir.cmp(&a.node.is_dir))
        });
        let sorter = gtk::MultiSorter::new();
        sorter.append(folders_first);
        let sorted = gtk::SortListModel::new(Some(store.clone()), Some(sorter.clone()));
        let selection = gtk::MultiSelection::new(Some(sorted));
        let view = gtk::ColumnView::builder()
            .model(&selection)
            .css_classes(["files"])
            .tab_behavior(gtk::ListTabBehavior::Item)
            .enable_rubberband(true)
            .build();
        view.update_property(&[gtk::accessible::Property::Label("Files and folders")]);
        if let Some(by_column) = view.sorter() {
            sorter.append(by_column);
        }

        let pages = gtk::Stack::new();
        for (name, icon, title, text) in [
            (
                "empty-folder",
                "folder-symbolic",
                "Nothing Here Yet",
                "Drop files into this window, or choose them.",
            ),
            (
                "empty-starred",
                "starred-symbolic",
                "Nothing Starred Yet",
                "Star the files you use most to find them here.",
            ),
            ("empty-found", "edit-find-symbolic", "Nothing Found", "Try another word."),
        ] {
            let page = adw::StatusPage::builder().icon_name(icon).title(title).description(text).build();
            if name == "empty-folder" {
                let upload = gtk::Button::builder()
                    .label("Upload Files…")
                    .action_name("win.upload-files")
                    .halign(gtk::Align::Center)
                    .css_classes(["pill", "suggested-action"])
                    .build();
                page.set_child(Some(&upload));
            }
            pages.add_named(&page, Some(name));
        }
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&view)
            .vexpand(true)
            .build();
        pages.add_named(&scroll, Some("list"));

        let this = Rc::new(Self {
            previews: previews.clone(),
            pages,
            store,
            selection,
            view,
            columns: OnceCell::new(),
            kind: Cell::new(Kind::Folder),
            narrow: Cell::new(false),
            menu: OnceCell::new(),
            wish: OnceCell::new(),
            selected_after: RefCell::default(),
        });
        this.add_columns();
        this.connect();
        this
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.pages
    }

    pub fn view(&self) -> &gtk::ColumnView {
        &self.view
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

    /// Only what changed is replaced, so that the list does not jump while somebody looks at it.
    pub fn show(&self, kind: Kind, rows: Vec<Row>) {
        let same_list = self.kind.replace(kind) == kind;
        // Kept until the list has it, which can take until the next answer of the server.
        let next = self.selected_after.borrow().clone().filter(|id| rows.iter().any(|row| row.node.node_id == *id));
        let chosen = match &next {
            Some(id) => vec![id.clone()],
            None => self.selected().into_iter().map(|node| node.node_id).collect(),
        };
        let old: Vec<BoxedAnyObject> = self.store.iter().flatten().collect();
        let same = |old: &BoxedAnyObject, new: &Row| same_list && old.borrow::<Row>().looks_like(new);
        let start = old.iter().zip(&rows).take_while(|(old, new)| same(old, new)).count();
        let end = old[start..]
            .iter()
            .rev()
            .zip(rows[start..].iter().rev())
            .take_while(|(old, new)| same(old, new))
            .count();
        let (gone, count) = (old.len() - start - end, rows.len());
        let new: Vec<BoxedAnyObject> =
            rows.into_iter().skip(start).take(count - start - end).map(BoxedAnyObject::new).collect();
        let changed = gone > 0 || !new.is_empty();
        if changed {
            self.store.splice(at(start), at(gone), &new);
        }
        if changed || next.is_some() {
            self.select(&chosen);
        }
        self.pages.set_visible_child_name(match kind {
            _ if count > 0 => "list",
            Kind::Folder => "empty-folder",
            Kind::Starred => "empty-starred",
            Kind::Found => "empty-found",
        });
        if next.is_some() {
            self.selected_after.take();
            self.focus();
        }
    }

    /// Selects this as soon as it is in the list, such as a new folder.
    pub fn select_later(&self, id: String) {
        self.selected_after.replace(Some(id));
    }

    fn select(&self, ids: &[String]) {
        self.selection.unselect_all();
        for at in 0..self.selection.n_items() {
            let here = self.at(at).is_some_and(|row| ids.contains(&row.borrow::<Row>().node.node_id));
            if here {
                self.selection.select_item(at, false);
            }
        }
    }

    /// So that the arrow keys go on from here: what is selected, or else the first line.
    /// Tells whether there is anything to go to.
    pub fn focus(&self) -> bool {
        let any = self.selection.n_items() > 0;
        if any {
            let chosen = self.selection.selection();
            let line = if chosen.is_empty() { 0 } else { chosen.minimum() };
            self.view.scroll_to(line, None, gtk::ListScrollFlags::FOCUS, None);
        }
        any
    }

    pub fn unselect(&self) {
        self.selection.unselect_all();
    }

    pub fn select_all(&self) {
        self.selection.select_all();
    }

    fn at(&self, position: u32) -> Option<BoxedAnyObject> {
        self.selection.item(position).and_downcast()
    }

    /// In the order on screen.
    pub fn selected(&self) -> Vec<NodeSummary> {
        let chosen = self.selection.selection();
        (0..u32::try_from(chosen.size()).unwrap_or(u32::MAX))
            .filter_map(|nth| self.at(chosen.nth(nth)))
            .map(|row| row.borrow::<Row>().node.clone())
            .collect()
    }

    pub fn sort_by(&self, sort: Sort, descending: bool) {
        let Some(columns) = self.columns.get() else { return };
        let column = &columns[SORTS.iter().position(|one| *one == sort).unwrap_or(0)];
        let order = if descending { gtk::SortType::Descending } else { gtk::SortType::Ascending };
        self.view.sort_by_column(Some(column), order);
    }

    /// In a narrow window, the date and size go below the name.
    pub fn set_narrow(&self, narrow: bool) {
        if self.narrow.replace(narrow) == narrow {
            return;
        }
        if let Some([_, changed, size]) = self.columns.get() {
            changed.set_visible(!narrow);
            size.set_visible(!narrow);
        }
        // Every line is drawn again, which only happens for new ones.
        let chosen: Vec<String> = self.selected().into_iter().map(|node| node.node_id).collect();
        let focused = self.view.focus_child().is_some();
        let old: Vec<BoxedAnyObject> = self.store.iter().flatten().collect();
        let new: Vec<BoxedAnyObject> =
            old.iter().map(|row| BoxedAnyObject::new(row.borrow::<Row>().clone())).collect();
        self.store.splice(0, self.store.n_items(), &new);
        self.select(&chosen);
        if focused {
            self.focus();
        }
    }

    /// The second line below the name.
    fn about(&self, row: &Row) -> Option<String> {
        match (self.kind.get(), self.narrow.get()) {
            (Kind::Folder, false) => None,
            (Kind::Folder, true) if row.node.is_dir => Some(when::short(row.node.updated_at)),
            (Kind::Folder, true) => {
                Some(format!("{} · {}", glib::format_size(row.node.size_bytes), when::short(row.node.updated_at)))
            }
            _ => Some(format!("In {}", row.place)),
        }
    }

    fn add_columns(self: &Rc<Self>) {
        let name = self.column("Name", new_name_cell, |this, item, cell, row| {
            let icon = cell.first_child().and_downcast::<gtk::Image>();
            let lines = cell.last_child();
            let (Some(icon), Some(lines)) = (icon, lines) else { return };
            icon.set_from_gicon(&icon_of(&row.node.name, row.node.is_dir));
            icon.remove_css_class("small-picture");
            if belongs(&row.node) {
                this.show_picture(item, &icon, &row.node);
            }
            let about = this.about(row);
            if let Some(label) = lines.first_child().and_downcast::<gtk::Label>() {
                label.set_text(&row.node.name);
            }
            if let Some(label) = lines.last_child().and_downcast::<gtk::Label>() {
                label.set_visible(about.is_some());
                label.set_text(about.as_deref().unwrap_or_default());
            }
        });
        name.set_expand(true);
        name.set_sorter(Some(&gtk::CustomSorter::new(|a, b| compare(a, b, |a, b| a.key.cmp(&b.key)))));

        let changed = self.column("Last Changed", new_text_cell, |_, _, cell, row| {
            set_text(cell, &when::short(row.node.updated_at));
        });
        changed.set_fixed_width(150);
        changed.set_sorter(Some(&gtk::CustomSorter::new(|a, b| {
            compare(a, b, |a, b| a.node.updated_at.cmp(&b.node.updated_at).then_with(|| a.key.cmp(&b.key)))
        })));

        let size = self.column("Size", new_text_cell, |_, _, cell, row| {
            set_text(cell, &if row.node.is_dir { String::new() } else { glib::format_size(row.node.size_bytes).into() });
        });
        size.set_fixed_width(110);
        size.set_sorter(Some(&gtk::CustomSorter::new(|a, b| {
            compare(a, b, |a, b| a.node.size_bytes.cmp(&b.node.size_bytes).then_with(|| a.key.cmp(&b.key)))
        })));

        let star = self.button_column(
            |button, row| {
                let starred = row.node.starred;
                button.set_icon_name(if starred { "starred-symbolic" } else { "non-starred-symbolic" });
                button.set_tooltip_text(Some(if starred { "Remove from Starred" } else { "Add to Starred" }));
                if starred {
                    button.add_css_class("starred");
                } else {
                    button.remove_css_class("starred");
                }
            },
            |this, _, item| {
                if let Some(row) = row_in(item) {
                    let node = row.borrow::<Row>().node.clone();
                    this.wish(Wish::Star(node));
                }
            },
        );
        let more = self.button_column(
            |button, row| {
                button.set_icon_name("view-more-symbolic");
                button.set_tooltip_text(Some("More"));
                let label = format!("More for {}", row.node.name);
                button.update_property(&[gtk::accessible::Property::Label(&label)]);
            },
            |this, button, item| {
                this.choose(item);
                this.pop_up(button.upcast_ref(), None);
            },
        );

        self.view.set_row_factory(Some(&row_names()));
        let sortable = [name, changed, size];
        for column in sortable.iter().chain([&star, &more]) {
            self.view.append_column(column);
        }
        let _ = self.columns.set(sortable);
    }

    /// The picture itself instead of a sign for pictures.
    fn show_picture(&self, item: &gtk::ListItem, icon: &gtk::Image, node: &NodeSummary) {
        let id = node.node_id.clone();
        let still = item.downgrade();
        let is_wanted = move || {
            let row = still.upgrade().and_then(|item| row_in(&item));
            row.is_some_and(|row| row.borrow::<Row>().node.node_id == id)
        };
        let icon = icon.downgrade();
        self.previews.show(&Arc::new(node.clone()), Size::Small, is_wanted, move |picture| {
            if let Some(icon) = icon.upgrade() {
                icon.set_paintable(Some(picture));
                icon.add_css_class("small-picture");
            }
        });
    }

    /// All of the list, in the order on screen.
    pub fn listed(&self) -> Vec<NodeSummary> {
        (0..self.selection.n_items())
            .filter_map(|at| self.at(at))
            .map(|row| row.borrow::<Row>().node.clone())
            .collect()
    }

    fn column(
        self: &Rc<Self>,
        title: &str,
        make: fn() -> gtk::Box,
        fill: fn(&Self, &gtk::ListItem, &gtk::Box, &Row),
    ) -> gtk::ColumnViewColumn {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, item| {
                let cell = make();
                let item = item.downcast_ref::<gtk::ListItem>().expect("a cell");
                this.listen_for_menu(&cell, item);
                item.set_child(Some(&cell));
            }
        ));
        factory.connect_bind(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().expect("a cell");
                if let (Some(row), Some(cell)) = (row_in(item), item.child().and_downcast::<gtk::Box>()) {
                    fill(&this, item, &cell, &row.borrow::<Row>());
                }
            }
        ));
        gtk::ColumnViewColumn::new(Some(title), Some(factory))
    }

    fn button_column(
        self: &Rc<Self>,
        fill: fn(&gtk::Button, &Row),
        clicked: fn(&Self, &gtk::Button, &gtk::ListItem),
    ) -> gtk::ColumnViewColumn {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().expect("a cell");
                let button = gtk::Button::builder()
                    .css_classes(["flat", "circular"])
                    .valign(gtk::Align::Center)
                    .halign(gtk::Align::Center)
                    .build();
                button.connect_clicked(clone!(
                    #[weak]
                    this,
                    #[weak]
                    item,
                    move |button| clicked(&this, button, &item)
                ));
                item.set_child(Some(&button));
            }
        ));
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("a cell");
            if let (Some(row), Some(button)) = (row_in(item), item.child().and_downcast::<gtk::Button>()) {
                fill(&button, &row.borrow::<Row>());
            }
        });
        let column = gtk::ColumnViewColumn::new(None, Some(factory));
        column.set_fixed_width(46);
        column
    }

    fn connect(self: &Rc<Self>) {
        self.view.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, position| {
                if let Some(row) = this.at(position) {
                    let node = row.borrow::<Row>().node.clone();
                    this.wish(Wish::Open(node));
                }
            }
        ));
        self.selection.connect_selection_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _| this.wish(Wish::Selected)
        ));
        self.selection.connect_items_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _, _| this.wish(Wish::Selected)
        ));
        if let Some(sorter) = self.view.sorter().and_downcast::<gtk::ColumnViewSorter>() {
            sorter.connect_changed(clone!(
                #[weak(rename_to = this)]
                self,
                move |sorter, _| {
                    let Some(columns) = this.columns.get() else { return };
                    let by = sorter.primary_sort_column();
                    let Some(at) = columns.iter().position(|column| Some(column) == by.as_ref()) else { return };
                    let descending = sorter.primary_sort_order() == gtk::SortType::Descending;
                    this.wish(Wish::Sorted(SORTS[at], descending));
                }
            ));
        }

        // Below the last file, and in an empty folder.
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        click.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            move |click, _, x, y| {
                click.set_state(gtk::EventSequenceState::Claimed);
                this.unselect();
                this.pop_up(this.pages.upcast_ref(), Some((x, y)));
            }
        ));
        self.pages.add_controller(click);

        let keys = gtk::ShortcutController::new();
        for (key, action) in
            [("Delete", "win.trash"), ("F2", "win.rename"), ("<Control>s", "win.save")]
        {
            let trigger = gtk::ShortcutTrigger::parse_string(key);
            keys.add_shortcut(gtk::Shortcut::new(trigger, Some(gtk::NamedAction::new(action))));
        }
        let menu_key = gtk::CallbackAction::new(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, _| {
                let focused = this.view.root().and_then(|root| root.focus());
                this.pop_up(&focused.unwrap_or_else(|| this.view.clone().upcast()), None);
                glib::Propagation::Stop
            }
        ));
        let trigger = gtk::ShortcutTrigger::parse_string("<Shift>F10|Menu");
        keys.add_shortcut(gtk::Shortcut::new(trigger, Some(menu_key)));
        self.view.add_controller(keys);

        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        drop.connect_enter(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            gdk::DragAction::empty(),
            move |_, _, _| {
                if this.kind.get() != Kind::Folder {
                    return gdk::DragAction::empty();
                }
                this.pages.add_css_class("dropping");
                gdk::DragAction::COPY
            }
        ));
        drop.connect_leave(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.pages.remove_css_class("dropping")
        ));
        drop.connect_drop(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |_, value, _, _| {
                this.pages.remove_css_class("dropping");
                let Ok(list) = value.get::<gdk::FileList>() else { return false };
                if this.kind.get() != Kind::Folder {
                    return false;
                }
                let dropped = list.files();
                let files: Vec<PathBuf> = dropped.iter().filter_map(|file| file.path()).collect();
                let unreadable = dropped.len() - files.len();
                this.wish(Wish::Upload { files, unreadable });
                true
            }
        ));
        self.pages.add_controller(drop);
    }

    /// Selects a line, unless it belongs to the selection already.
    fn choose(&self, item: &gtk::ListItem) {
        if !item.is_selected() {
            self.selection.select_item(item.position(), true);
        }
    }

    fn listen_for_menu(self: &Rc<Self>, cell: &gtk::Box, item: &gtk::ListItem) {
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        click.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            item,
            #[weak]
            cell,
            move |click, _, x, y| {
                click.set_state(gtk::EventSequenceState::Claimed);
                this.choose(&item);
                this.pop_up(cell.upcast_ref(), Some((x, y)));
            }
        ));
        cell.add_controller(click);
        // On a touch screen, holding a line does the same.
        let hold = gtk::GestureLongPress::builder().touch_only(true).build();
        hold.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            item,
            #[weak]
            cell,
            move |hold, x, y| {
                hold.set_state(gtk::EventSequenceState::Claimed);
                this.choose(&item);
                this.pop_up(cell.upcast_ref(), Some((x, y)));
            }
        ));
        cell.add_controller(hold);
    }

    fn pop_up(&self, from: &gtk::Widget, place: Option<(f64, f64)>) {
        if let Some(menu) = self.menu.get() {
            let view = self.view.clone();
            pop_up(self.pages.upcast_ref(), &menu(), from, place, move || {
                view.grab_focus();
            });
        }
    }
}

const SORTS: [Sort; 3] = [Sort::Name, Sort::Changed, Sort::Size];

fn at(position: usize) -> u32 {
    u32::try_from(position).expect("fewer files than that")
}

fn compare(a: &glib::Object, b: &glib::Object, by: impl Fn(&Row, &Row) -> Ordering) -> gtk::Ordering {
    let row = |object: &glib::Object| object.clone().downcast::<BoxedAnyObject>().expect("a line");
    by(&row(a).borrow::<Row>(), &row(b).borrow::<Row>()).into()
}

fn row_in(item: &gtk::ListItem) -> Option<BoxedAnyObject> {
    item.item().and_downcast()
}

/// What a screen reader says for a line.
fn row_names() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_bind(|_, item| {
        let Some(line) = item.downcast_ref::<gtk::ColumnViewRow>() else { return };
        let Some(row) = line.item().and_downcast::<BoxedAnyObject>() else { return };
        let row = row.borrow::<Row>();
        let kind = if row.node.is_dir { "Folder" } else { "File" };
        let star = if row.node.starred { ", starred" } else { "" };
        line.set_accessible_label(&format!("{}, {kind}{star}", row.node.name));
    });
    factory
}

fn new_name_cell() -> gtk::Box {
    let icon = gtk::Image::builder().pixel_size(32).build();
    let name = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).build();
    let about = gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["caption", "dim-label"])
        .build();
    let lines = gtk::Box::new(gtk::Orientation::Vertical, 2);
    lines.set_valign(gtk::Align::Center);
    lines.set_hexpand(true);
    lines.append(&name);
    lines.append(&about);
    let cell = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    cell.append(&icon);
    cell.append(&lines);
    cell
}

fn new_text_cell() -> gtk::Box {
    let label = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["dim-label", "numeric"])
        .build();
    let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    cell.append(&label);
    cell
}

fn set_text(cell: &gtk::Box, text: &str) {
    if let Some(label) = cell.first_child().and_downcast::<gtk::Label>() {
        label.set_text(text);
    }
}

/// The desktop's own picture for this kind of file.
pub fn icon_of(name: &str, is_dir: bool) -> gio::Icon {
    if is_dir {
        return gio::ThemedIcon::new("folder").upcast();
    }
    let (kind, _) = gio::content_type_guess(Some(name), None::<&[u8]>);
    gio::content_type_get_icon(&kind)
}
