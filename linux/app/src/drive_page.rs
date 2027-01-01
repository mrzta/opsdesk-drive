//! The drive: the places on the left, the open folder on the right, and everything that the person can do
//! with their files.

use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use adw::prelude::*;
use drive_desktop::{
    copies,
    library::{count_of, trash_shown, Library, Shown},
    links::{files, Link, Request, Shared},
    session::Session,
    photos::{belongs, days_of, Day, Photo},
    settings::Sort,
    transfers::{self, at_once, plan_download, plan_upload, Download, DownloadPlan, Outcome, SmallPictures, Upload},
    sign_in::FolderLink,
    words::plain,
    DriveClient, DriveError, FolderRole, NodeSummary, SharedFolder, TrashItem, UsageSummary,
    sync,
};
use gtk::{
    gdk, gio,
    glib::{self, clone},
};

use crate::{
    dialogs, file_dialogs,
    files_page::{self, FilesPage, Kind, Row},
    folder_dialogs,
    folders_page::FoldersPage,
    form::open_dialog,
    photos_page::{self, day_here, photos, PhotosPage},
    pictures::{decode, preview_of, PREVIEW},
    preferences::{self, Preferences},
    previews::Previews,
    share_dialogs,
    shared_page::{self, SharedPage},
    sync_folder::SyncFolder,
    transfer_bar::{Batch, TransferBar},
    trash_page::{self, TrashPage},
    viewer::{self, Viewer},
    when,
    window::Ui,
    work, APP_NAME,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Files,
    Photos,
    Starred,
    /// Links for people without an account.
    Shared,
    Trash,
    /// The list of folders that several people share.
    Folders,
    /// In one of them.
    Folder,
    FolderTrash,
}

impl Place {
    /// Whether there is something of the drive to search, sort and select.
    fn has_files(self) -> bool {
        !matches!(self, Self::Shared | Self::Trash | Self::Folders | Self::FolderTrash)
    }

    /// Whether this is a shared folder and not the person's own drive.
    fn is_inside(self) -> bool {
        matches!(self, Self::Folder | Self::FolderTrash)
    }
}

/// Name, title, icon.
const PLACES: [(Place, &str, &str, &str); 6] = [
    (Place::Files, "files", "Files", "folder-symbolic"),
    (Place::Photos, "photos", "Photos", "folder-pictures-symbolic"),
    (Place::Folders, "folders", "Shared Folders", "system-users-symbolic"),
    (Place::Starred, "starred", "Starred", "starred-symbolic"),
    (Place::Shared, "shared", "Shared", "emblem-shared-symbolic"),
    (Place::Trash, "trash", "Trash", "user-trash-symbolic"),
];

/// Somebody who comes back after this long sees what other devices did meanwhile.
const OLD: Duration = Duration::from_secs(60);

type Left = Box<dyn Fn(Option<&str>)>;
type Renewed = Box<dyn Fn(Session)>;

/// A shared folder that is open. It is a drive of its own.
struct Inside {
    folder: SharedFolder,
    drive: Arc<DriveClient>,
    library: Arc<Library>,
    trash: Vec<TrashItem>,
    loaded: bool,
}

impl Inside {
    fn name(&self) -> &str {
        self.folder.name.as_deref().unwrap_or("Shared Folder")
    }

    fn may_change(&self) -> bool {
        self.folder.role != FolderRole::Viewer
    }

    fn is_mine(&self) -> bool {
        self.folder.role == FolderRole::Owner
    }
}

struct State {
    /// The shared folder that is open, or was the last.
    inside: Option<Inside>,
    drive: Option<Arc<DriveClient>>,
    session: Option<Session>,
    usage: Option<UsageSummary>,
    library: Arc<Library>,
    trash: Vec<TrashItem>,
    place: Place,
    /// The open folders from the top down.
    way: Vec<String>,
    /// Where the person was before.
    before: Vec<(Place, Vec<String>)>,
    loaded: bool,
    refreshing: bool,
    /// Something changed while the list was on its way.
    again: bool,
    refreshed: Option<Instant>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            inside: None,
            drive: None,
            session: None,
            usage: None,
            library: Arc::default(),
            trash: Vec::new(),
            place: Place::Files,
            way: Vec::new(),
            before: Vec::new(),
            loaded: false,
            refreshing: false,
            again: false,
            refreshed: None,
        }
    }
}

impl State {
    /// The shared folder that the person is in.
    fn inside(&self) -> Option<&Inside> {
        self.inside.as_ref().filter(|_| self.place.is_inside())
    }

    /// What is on screen: the drive of the person, or the shared folder.
    fn drive_now(&self) -> Option<Arc<DriveClient>> {
        self.inside().map(|inside| inside.drive.clone()).or_else(|| self.drive.clone())
    }

    fn library_now(&self) -> Arc<Library> {
        self.inside().map_or(&self.library, |inside| &inside.library).clone()
    }

    /// What the top of it is called.
    fn top(&self) -> String {
        self.inside().map_or("Files", Inside::name).to_string()
    }

    fn may_change(&self) -> bool {
        self.inside().is_none_or(Inside::may_change)
    }
}

pub struct DrivePage {
    ui: Rc<Ui>,
    /// The drive, or one photo as large as the window.
    root: gtk::Stack,
    split: adw::OverlaySplitView,
    places: gtk::ListBox,
    /// How many files from others are waiting.
    waiting: gtk::Label,
    account: adw::WindowTitle,
    storage: gtk::Box,
    storage_bar: gtk::LevelBar,
    storage_text: gtk::Label,

    back: gtk::Button,
    /// The way to the open folder, or the words to search for.
    top: gtk::Stack,
    path: gtk::Box,
    path_scroll: gtk::ScrolledWindow,
    search: gtk::SearchEntry,
    search_button: gtk::ToggleButton,
    add: gtk::MenuButton,
    view: gtk::MenuButton,
    /// Searching, adding and sorting. In a narrow window they are at the bottom.
    tools: gtk::Box,
    bottom: gtk::CenterBox,

    body: gtk::Stack,
    problem: adw::StatusPage,
    files: Rc<FilesPage>,
    previews: Rc<Previews>,
    photos: Rc<PhotosPage>,
    viewer: Rc<Viewer>,
    shared: Rc<SharedPage>,
    folders: Rc<FoldersPage>,
    /// The newest question about shared folders. Answers to earlier ones come too late.
    asked: Cell<u64>,
    trash: Rc<TrashPage>,
    transfers: Rc<TransferBar>,
    preferences: RefCell<Option<Rc<Preferences>>>,
    /// The folder that syncs by itself.
    sync: OnceCell<Rc<SyncFolder>>,

    state: RefCell<State>,
    left: OnceCell<Left>,
    renewed: OnceCell<Renewed>,
    /// The list of places is changed by the app itself.
    settling: Cell<bool>,
    /// What the menu for the page is about. A new one closes it, which only may happen for a reason.
    menu_is_for: Cell<Option<(Place, bool)>>,
    leaving: Cell<bool>,
}

impl DrivePage {
    pub fn new(ui: &Rc<Ui>) -> Rc<Self> {
        let places = gtk::ListBox::builder().css_classes(["navigation-sidebar"]).build();
        places.update_property(&[gtk::accessible::Property::Label("Places")]);
        let waiting = gtk::Label::builder().css_classes(["waiting", "caption"]).valign(gtk::Align::Center).visible(false).build();
        for (place, _, title, icon) in PLACES {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.append(&gtk::Image::from_icon_name(icon));
            row.append(&gtk::Label::builder().label(title).xalign(0.0).hexpand(true).build());
            if place == Place::Shared {
                row.append(&waiting);
            }
            let line = gtk::ListBoxRow::builder().child(&row).build();
            line.update_property(&[gtk::accessible::Property::Label(title)]);
            places.append(&line);
        }

        let path = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let path_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(true)
            .hexpand(true)
            .child(&path)
            .css_classes(["path-bar"])
            .valign(gtk::Align::Center)
            .build();
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Search your drive")
            // By itself it takes so much that a narrow window has no room for its buttons.
            .width_chars(8)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        let top = gtk::Stack::builder().hexpand(true).hhomogeneous(false).build();
        top.add_named(&path_scroll, Some("path"));
        top.add_named(&search, Some("search"));

        let button = |icon: &str, tip: &str, action: &str| {
            gtk::Button::builder().icon_name(icon).tooltip_text(tip).action_name(action).build()
        };
        let previews = Rc::new(Previews::default());
        let tiles = ui.settings.borrow().tiles;
        let this = Rc::new(Self {
            ui: ui.clone(),
            root: gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build(),
            split: adw::OverlaySplitView::builder().max_sidebar_width(260.0).build(),
            places,
            waiting,
            account: adw::WindowTitle::new(APP_NAME, ""),
            storage: gtk::Box::new(gtk::Orientation::Vertical, 6),
            storage_bar: gtk::LevelBar::new(),
            storage_text: gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["caption", "dim-label"]).build(),
            back: button("go-previous-symbolic", "Back", "win.back"),
            top,
            path,
            path_scroll,
            search,
            search_button: gtk::ToggleButton::builder()
                .icon_name("edit-find-symbolic")
                .tooltip_text("Search")
                .build(),
            add: gtk::MenuButton::builder().icon_name("list-add-symbolic").tooltip_text("Add").build(),
            view: gtk::MenuButton::builder().icon_name("view-more-symbolic").tooltip_text("View").build(),
            tools: gtk::Box::new(gtk::Orientation::Horizontal, 6),
            bottom: gtk::CenterBox::builder().css_classes(["toolbar"]).visible(false).build(),
            body: gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build(),
            problem: adw::StatusPage::new(),
            files: FilesPage::new(&previews),
            photos: PhotosPage::new(&previews, tiles),
            viewer: Viewer::new(&previews),
            previews,
            shared: SharedPage::new(),
            folders: FoldersPage::new(),
            asked: Cell::new(0),
            trash: TrashPage::new(),
            transfers: TransferBar::new(),
            preferences: RefCell::default(),
            sync: OnceCell::new(),
            state: RefCell::default(),
            left: OnceCell::new(),
            renewed: OnceCell::new(),
            settling: Cell::new(false),
            menu_is_for: Cell::new(None),
            leaving: Cell::new(false),
        });
        let stored = clone!(
            #[weak]
            this,
            #[upgrade_or_default]
            move || this.state.borrow().library.all().to_vec()
        );
        let changed = clone!(
            #[weak]
            this,
            move || this.refresh()
        );
        let _ = this.sync.set(SyncFolder::new(ui, stored, changed));
        this.lay_out();
        this.add_actions();
        this.connect();
        this
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.root
    }

    /// The folder on this computer.
    pub fn sync(&self) -> &Rc<SyncFolder> {
        self.sync.get().expect("made with the page")
    }

    /// Called when nobody is signed in any more, with the reason if it was not the person's wish.
    pub fn connect_left(&self, left: impl Fn(Option<&str>) + 'static) {
        let _ = self.left.set(Box::new(left));
    }

    /// Called when the person has another way in, such as after changing the password.
    pub fn connect_renewed(&self, renewed: impl Fn(Session) + 'static) {
        let _ = self.renewed.set(Box::new(renewed));
    }

    // --- How it looks ---

    fn lay_out(self: &Rc<Self>) {
        self.root.add_named(&self.split, Some("drive"));
        self.root.add_named(self.viewer.widget(), Some("viewer"));
        let menu = gio::Menu::new();
        let app = gio::Menu::new();
        app.append(Some("Preferences"), Some("win.preferences"));
        app.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
        app.append(Some(&format!("About {APP_NAME}")), Some("win.about"));
        let account = gio::Menu::new();
        account.append(Some("Sign Out…"), Some("win.sign-out"));
        menu.append_section(None, &account);
        menu.append_section(None, &app);
        let main_menu = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Main Menu")
            .menu_model(&menu)
            .primary(true)
            .build();

        self.storage.set_margin_top(12);
        self.storage.set_margin_bottom(15);
        self.storage.set_margin_start(15);
        self.storage.set_margin_end(15);
        // Green for nearly full would say the wrong thing.
        for mark in ["low", "high", "full"] {
            self.storage_bar.remove_offset_value(Some(mark));
        }
        self.storage_bar.update_property(&[gtk::accessible::Property::Label("Storage used")]);
        self.storage.append(&self.storage_bar);
        self.storage.append(&self.storage_text);
        self.storage.set_visible(false);

        let header = adw::HeaderBar::builder().title_widget(&self.account).build();
        header.pack_end(&main_menu);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&self.places)
            .vexpand(true)
            .build();
        let sidebar = adw::ToolbarView::builder().content(&scroll).build();
        sidebar.add_top_bar(&header);
        sidebar.add_bottom_bar(self.sync().line());
        sidebar.add_bottom_bar(&self.storage);
        self.split.set_sidebar(Some(&sidebar));

        let add = gio::Menu::new();
        add.append(Some("Upload Files…"), Some("win.upload-files"));
        add.append(Some("Upload a Folder…"), Some("win.upload-folder"));
        add.append(Some("New Folder…"), Some("win.new-folder"));
        self.add.set_menu_model(Some(&add));
        self.tools.append(&self.search_button);
        self.tools.append(&self.add);
        self.tools.append(&self.view);

        let show_places = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text("Places")
            .build();
        self.split.bind_property("collapsed", &show_places, "visible").sync_create().build();
        self.split.bind_property("show-sidebar", &show_places, "active").sync_create().bidirectional().build();

        // Not an `AdwHeaderBar`, which keeps its middle in the middle: the way to a folder needs all the room.
        let bar = gtk::Box::builder().spacing(6).css_classes(["toolbar"]).build();
        let window_buttons = gtk::WindowControls::new(gtk::PackType::Start);
        // Beside the places, they are above those.
        self.split.bind_property("collapsed", &window_buttons, "visible").sync_create().build();
        bar.append(&window_buttons);
        bar.append(&show_places);
        bar.append(&self.back);
        bar.append(&self.top);
        bar.append(&self.tools);
        bar.append(&gtk::WindowControls::new(gtk::PackType::End));
        let header = gtk::WindowHandle::builder().child(&bar).build();

        let spinner = gtk::Spinner::builder().spinning(true).width_request(32).height_request(32).build();
        spinner.set_halign(gtk::Align::Center);
        self.body.add_named(&spinner, Some("loading"));
        self.body.add_named(&self.problem, Some("problem"));
        self.body.add_named(&self.older_copy_page(), Some("older"));
        self.body.add_named(self.files.widget(), Some("files"));
        self.body.add_named(self.photos.widget(), Some("photos"));
        self.body.add_named(self.shared.widget(), Some("shared"));
        self.body.add_named(self.folders.widget(), Some("folders"));
        self.body.add_named(self.trash.widget(), Some("trash"));
        let again = gtk::Button::builder()
            .label("Try Again")
            .action_name("win.refresh")
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        self.problem.set_child(Some(&again));
        self.problem.set_icon_name(Some("network-offline-symbolic"));
        self.problem.set_title("Can't Show Your Files");

        let content = adw::ToolbarView::builder().content(&self.body).build();
        content.add_top_bar(&header);
        content.add_top_bar(self.sync().banner());
        content.add_bottom_bar(self.transfers.widget());
        content.add_bottom_bar(&self.bottom);
        self.split.set_content(Some(&content));

        let condition = adw::BreakpointCondition::parse("max-width: 700sp").expect("a right condition");
        let narrow = adw::Breakpoint::new(condition);
        narrow.add_setter(&self.split, "collapsed", Some(&true.to_value()));
        narrow.connect_apply(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            bar,
            move |_| {
                bar.remove(&this.tools);
                this.tools.set_spacing(36);
                this.bottom.set_center_widget(Some(&this.tools));
                this.bottom.set_visible(true);
                this.files.set_narrow(true);
                this.photos.set_narrow(true);
            }
        ));
        narrow.connect_unapply(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            bar,
            move |_| {
                this.bottom.set_center_widget(gtk::Widget::NONE);
                this.bottom.set_visible(false);
                this.tools.set_spacing(6);
                bar.insert_child_after(&this.tools, Some(&this.top));
                this.files.set_narrow(false);
                this.photos.set_narrow(false);
            }
        ));
        self.ui.window.add_breakpoint(narrow);
    }

    /// Nothing is shown or changed until the person decides.
    fn older_copy_page(self: &Rc<Self>) -> adw::StatusPage {
        let check = gtk::Button::builder()
            .label("Check Again")
            .action_name("win.refresh")
            .css_classes(["pill", "suggested-action"])
            .build();
        let go_on = gtk::Button::builder().label("Go On With the Older Copy…").css_classes(["flat"]).build();
        go_on.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                glib::spawn_future_local(async move {
                    let sure = dialogs::confirm(
                        &this.ui.window,
                        "Go On With the Older Copy?",
                        "Only do this if you know that the server was restored from a backup. If you locked out a \
                         lost device since that backup was made, do that again afterwards.",
                        "Go On",
                    );
                    if sure.await && this.change(None, |drive| drive.accept_older_copy()).await.is_some() {
                        // The folder noticed it too, and would ask the same again.
                        this.sync().tell(sync::Request::AcceptOlder);
                    }
                });
            }
        ));
        let buttons = gtk::Box::new(gtk::Orientation::Vertical, 12);
        buttons.set_halign(gtk::Align::Center);
        buttons.append(&check);
        buttons.append(&go_on);
        adw::StatusPage::builder()
            .icon_name("dialog-warning-symbolic")
            .title("The Server Went Back in Time")
            .description(
                "It is showing an older copy of your drive than this computer has seen, so newer files may be \
                 missing. Nothing was changed.\n\nIf you restored the server from a backup, you can go on with \
                 the older copy. If you did not, find out what happened to the server first.",
            )
            .child(&buttons)
            .build()
    }

    // --- What the person does ---

    fn add_actions(self: &Rc<Self>) {
        let action = |name: &str, run: fn(&Rc<Self>)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| {
                    if this.is_free() {
                        run(&this);
                    }
                }
            ));
            self.ui.window.add_action(&action);
        };
        action("refresh", |this| this.refresh());
        action("sync-folder", |this| {
            this.open_preferences();
            if let Some(preferences) = &*this.preferences.borrow() {
                preferences.dialog.set_visible_page_name("folder");
            }
        });
        action("back", |this| this.go_back());
        action("up", |this| this.go_up());
        action("search", |this| this.start_search());
        action("select-all", |this| {
            if this.state.borrow().place == Place::Photos { this.photos.select_all() } else { this.files.select_all() }
        });
        action("upload-files", |this| this.spawn(|this| async move { this.choose_uploads(false).await }));
        action("upload-folder", |this| this.spawn(|this| async move { this.choose_uploads(true).await }));
        action("new-folder", |this| this.spawn(|this| async move { this.new_folder().await }));
        action("open", |this| {
            if let [node] = this.chosen().as_slice() {
                this.open(node);
            }
        });
        action("save", |this| this.spawn(|this| async move { this.save().await }));
        action("rename", |this| this.spawn(|this| async move { this.rename().await }));
        action("copy", |this| this.copy());
        action("move", |this| this.spawn(|this| async move { this.move_away().await }));
        action("star", |this| this.star(&this.chosen(), true));
        action("unstar", |this| this.star(&this.chosen(), false));
        action("add-to-album", |this| this.spawn(|this| async move { this.add_to_album().await }));
        action("take-out", |this| {
            if let Some(album) = this.photos.album() {
                this.take_out(this.chosen(), album.name);
            }
        });
        action("rename-album", |this| this.spawn(|this| async move { this.rename_album().await }));
        action("delete-album", |this| this.spawn(|this| async move { this.delete_album().await }));
        action("larger", |this| this.resize_photos(true));
        action("smaller", |this| this.resize_photos(false));
        action("trash", |this| this.move_to_trash());
        action("share", |this| this.share());
        action("share-with-people", |this| this.spawn(|this| async move { this.share_with_people().await }));
        action("request-files", |this| this.request_files());
        action("versions", |this| this.spawn(|this| async move { this.earlier_versions().await }));
        action("change-date", |this| this.spawn(|this| async move { this.change_date().await }));
        action("preferences", |this| this.open_preferences());
        action("new-shared-folder", |this| this.spawn(|this| async move { this.new_shared_folder().await }));
        action("join-folder", |this| {
            this.spawn(|this| async move {
                let Some(link) = folder_dialogs::ask_link(&this.ui.window).await else { return };
                match FolderLink::read(&link) {
                    Some(link) => this.join_folder(link).await,
                    None => this.ui.say("This is not a whole invitation link. Copy it again."),
                }
            });
        });
        action("folder-people", |this| this.show_people());
        action("folder-trash", |this| this.go(Place::FolderTrash, None));
        action("open-shared-here", |this| {
            let id = this.state.borrow().inside().map(|inside| inside.folder.folder_id.clone());
            if let Some(path) = id.and_then(|id| this.sync().place_of_shared(&id)) {
                this.sync().open_path(path);
            } else {
                this.ui.say("It is not on this computer yet");
            }
        });
        action("keep-shared-here", |this| this.keep_shared_here(true));
        action("leave-shared-out", |this| this.keep_shared_here(false));
        action("rename-shared-folder", |this| this.spawn(|this| async move { this.rename_shared_folder().await }));
        action("leave-shared-folder", |this| this.spawn(|this| async move { this.leave_shared_folder().await }));
        action("show-folder", |this| {
            if let [node] = this.chosen().as_slice() {
                this.show_folder(node);
            }
        });

        let show = gio::SimpleAction::new("show", Some(glib::VariantTy::STRING));
        show.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, name| {
                let name = name.and_then(|name| name.str());
                let place = PLACES.iter().find(|place| Some(place.1) == name);
                if let (Some(place), true) = (place, this.is_free()) {
                    this.go(place.0, None);
                }
            }
        ));
        self.ui.window.add_action(&show);

        let (sort, descending) = {
            let settings = self.ui.settings.borrow();
            (settings.sort, settings.descending)
        };
        let by = gio::SimpleAction::new_stateful(
            "sort",
            Some(glib::VariantTy::STRING),
            &sort_name(sort).to_variant(),
        );
        by.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, name| {
                let name = name.and_then(|name| name.str());
                let sort = [Sort::Name, Sort::Changed, Sort::Size].into_iter().find(|sort| Some(sort_name(*sort)) == name);
                // The newest and the largest are what people look for.
                let sort = sort.unwrap_or_default();
                this.files.sort_by(sort, sort != Sort::Name);
            }
        ));
        self.ui.window.add_action(&by);
        let reverse = gio::SimpleAction::new_stateful("descending", None, &descending.to_variant());
        reverse.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _| {
                let (sort, descending) = {
                    let settings = this.ui.settings.borrow();
                    (settings.sort, settings.descending)
                };
                this.files.sort_by(sort, !descending);
            }
        ));
        self.ui.window.add_action(&reverse);
        self.selection_changed();
    }

    /// Whether somebody is signed in, and not busy with a question: keys work behind it too.
    fn is_free(&self) -> bool {
        self.state.borrow().drive.is_some() && !self.leaving.get() && open_dialog(&self.ui.window).is_none()
    }

    /// While the drive is taken off this computer, no key does anything here.
    pub fn set_leaving(&self, leaving: bool) {
        self.leaving.set(leaving);
    }

    fn enable(&self, action: &str, on: bool) {
        if let Some(action) = self.ui.window.lookup_action(action).and_downcast::<gio::SimpleAction>() {
            action.set_enabled(on);
        }
    }

    fn connect(self: &Rc<Self>) {
        self.files.connect_wish(clone!(
            #[weak(rename_to = this)]
            self,
            move |wish| match wish {
                files_page::Wish::Open(node) => this.open(&node),
                files_page::Wish::Star(node) => this.star(std::slice::from_ref(&node), !node.starred),
                files_page::Wish::Upload { files, unreadable } => {
                    this.spawn(move |this| async move { this.upload(files, unreadable).await });
                }
                files_page::Wish::Sorted(sort, descending) => this.sorted(sort, descending),
                files_page::Wish::Selected => this.selection_changed(),
            }
        ));
        self.files.set_menu(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or_default]
            move || this.menu()
        ));
        let (sort, descending) = {
            let settings = self.ui.settings.borrow();
            (settings.sort, settings.descending)
        };
        self.files.sort_by(sort, descending);
        self.photos.connect_wish(clone!(
            #[weak(rename_to = this)]
            self,
            move |wish| match wish {
                photos_page::Wish::Open(photos, at) => this.look_at(photos, at),
                // Later, as the page is still busy with itself.
                photos_page::Wish::Changed => drop(glib::idle_add_local_once(move || this.album_changed())),
                photos_page::Wish::Larger(larger) => this.resize_photos(larger),
            }
        ));
        self.photos.set_menu(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or_default]
            move || this.menu()
        ));
        self.viewer.connect_wish(clone!(
            #[weak(rename_to = this)]
            self,
            move |wish| match wish {
                viewer::Wish::Close(last) => this.stop_looking(&last),
                viewer::Wish::Changed => this.selection_changed(),
                viewer::Wish::OpenElsewhere(photo) => this.open_elsewhere(&photo),
                viewer::Wish::ShowFolder(photo) => this.show_folder(&photo),
                viewer::Wish::TakeOut(photo, album) => this.take_out(vec![NodeSummary::clone(&photo)], album),
            }
        ));
        self.shared.connect_wish(clone!(
            #[weak(rename_to = this)]
            self,
            move |wish| match wish {
                shared_page::Wish::Show(node) if node.is_dir => this.open(&node),
                shared_page::Wish::Show(node) => this.show_folder(&node),
                shared_page::Wish::TurnOff(link) => this.spawn(|this| async move { this.turn_link_off(link).await }),
                shared_page::Wish::Collect(request) => {
                    this.spawn(|this| async move { let _ = this.collect(&request).await; });
                }
                shared_page::Wish::CopyShare(link) => {
                    if let Some(url) = &link.url {
                        this.ui.window.clipboard().set_text(url);
                        this.ui.say("Link copied");
                    }
                }
                shared_page::Wish::ShareCode(link) => {
                    let how = if link.has_password { "with the password" } else { "without an account" };
                    let about = format!("Whoever scans this can open {}, {how}.", called(&link.node));
                    share_dialogs::show_code(&this.ui.window, link.url.as_deref().unwrap_or_default(), &about);
                }
                shared_page::Wish::ChangeEnd(link) => this.change_link_end(link),
                shared_page::Wish::ChangePassword(link) => this.change_link_password(link),
                shared_page::Wish::CopyLink(request) => this.spawn(|this| async move { this.copy_link(request).await }),
                shared_page::Wish::RequestCode(request) => {
                    this.spawn(|this| async move { this.show_request_code(request).await });
                }
                shared_page::Wish::Stop(request) => this.spawn(|this| async move { this.stop_request(request).await }),
            }
        ));
        self.folders.connect_open(clone!(
            #[weak(rename_to = this)]
            self,
            move |folder| this.spawn(move |this| async move { this.enter_folder(folder).await })
        ));
        self.trash.connect_wish(clone!(
            #[weak(rename_to = this)]
            self,
            move |wish| {
                this.spawn(move |this| async move {
                    match wish {
                        trash_page::Wish::Restore(item) => this.restore(item).await,
                        trash_page::Wish::Delete(item) => this.delete_forever(item).await,
                        trash_page::Wish::Empty => this.empty_trash().await,
                    }
                });
            }
        ));

        self.places.connect_row_selected(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, row| {
                let place = row.and_then(|row| PLACES.get(usize::try_from(row.index()).ok()?));
                // The list also tells when it only gets the focus, and that is no reason to go anywhere.
                let elsewhere = place.is_some_and(|place| place.0 != this.state.borrow().place);
                if let (Some(place), true, false) = (place, elsewhere, this.settling.get()) {
                    this.go(place.0, None);
                }
            }
        ));
        // Files again leads to the top.
        self.places.connect_row_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, row| {
                let place = usize::try_from(row.index()).ok().and_then(|at| PLACES.get(at));
                if let Some((place @ (Place::Files | Place::Folders), ..)) = place {
                    this.go(*place, None);
                }
                if this.split.is_collapsed() {
                    this.split.set_show_sidebar(false);
                }
            }
        ));

        self.search_button.connect_toggled(clone!(
            #[weak(rename_to = this)]
            self,
            move |button| {
                if button.is_active() {
                    this.search.grab_focus();
                } else {
                    this.search.set_text("");
                }
                this.show();
                if button.is_active() {
                    this.search.grab_focus();
                }
            }
        ));
        self.search.connect_search_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.show()
        ));
        self.search.connect_stop_search(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.stop_search()
        ));
        // Typing in the list starts to search.
        let typing = gtk::EventControllerKey::new();
        typing.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, held| {
                let command = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK;
                match key.to_unicode().filter(|letter| letter.is_alphanumeric() && !held.intersects(command)) {
                    Some(letter) => {
                        this.search_button.set_active(true);
                        this.search.set_text(letter.encode_utf8(&mut [0; 4]));
                        this.search.set_position(-1);
                        glib::Propagation::Stop
                    }
                    None => glib::Propagation::Proceed,
                }
            }
        ));
        self.files.view().add_controller(typing);

        // Also when somebody went on to what was found.
        let escape = gtk::EventControllerKey::new();
        escape.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key != gdk::Key::Escape || !this.search_button.is_active() {
                    return glib::Propagation::Proceed;
                }
                this.stop_search();
                glib::Propagation::Stop
            }
        ));
        self.split.add_controller(escape);

        // The buttons on the side of a mouse.
        let side = gtk::GestureClick::builder().button(8).build();
        side.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _, _| this.go_back()
        ));
        self.split.add_controller(side);

        self.ui.window.connect_is_active_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.refresh_if_old()
        ));
        glib::timeout_add_local(OLD, {
            let this = Rc::downgrade(self);
            move || match this.upgrade() {
                Some(this) => {
                    this.refresh_if_old();
                    glib::ControlFlow::Continue
                }
                None => glib::ControlFlow::Break,
            }
        });
        let adjustment = self.path_scroll.hadjustment();
        // The end of the way is what matters.
        adjustment.connect_changed(|way| way.set_value(way.upper() - way.page_size()));
    }

    fn spawn<F: Future<Output = ()> + 'static>(self: &Rc<Self>, run: impl FnOnce(Rc<Self>) -> F) {
        glib::spawn_future_local(run(self.clone()));
    }

    /// For what is selected, or for the open folder if nothing is.
    fn menu(&self) -> gio::Menu {
        let menu = gio::Menu::new();
        let section = |items: &[(&str, &str)]| {
            let section = gio::Menu::new();
            for (label, action) in items {
                section.append(Some(label), Some(action));
            }
            menu.append_section(None, &section);
        };
        let selected = self.chosen();
        let (on_photos, is_inside, may_change) = {
            let state = self.state.borrow();
            (state.place == Place::Photos, state.place.is_inside(), state.may_change())
        };
        if !may_change {
            if selected.len() == 1 {
                section(&[("Open", "win.open")]);
            }
            section(if selected.is_empty() { &[("Refresh", "win.refresh")] } else { &[("Download…", "win.save")] });
            return menu;
        }
        if selected.is_empty() {
            section(&[
                ("Upload Files…", "win.upload-files"),
                ("Upload a Folder…", "win.upload-folder"),
                ("New Folder…", "win.new-folder"),
            ]);
            section(&[("Select All", "win.select-all"), ("Refresh", "win.refresh")]);
            return menu;
        }
        if selected.len() == 1 {
            section(&[("Open", "win.open")]);
        }
        let star = if selected.iter().all(|node| node.starred) {
            ("Remove from Starred", "win.unstar")
        } else {
            ("Add to Starred", "win.star")
        };
        if is_inside { section(&[("Download…", "win.save")]) } else { section(&[("Download…", "win.save"), star]) }
        if let ([node], false) = (selected.as_slice(), is_inside) {
            let mut share = vec![("Share a Link…", "win.share")];
            if node.is_dir {
                share.push(("Share With People…", "win.share-with-people"));
                share.push(("Ask for Files…", "win.request-files"));
            }
            section(&share);
        }
        if on_photos {
            let mut albums = vec![("Add to Album…", "win.add-to-album")];
            if self.photos.album().is_some_and(|album| album.own) {
                albums.push(("Take Out of This Album", "win.take-out"));
            }
            albums.push(("Change Date…", "win.change-date"));
            section(&albums);
        }
        let mut change = vec![("Move…", "win.move")];
        if selected.iter().all(|node| !node.is_dir) {
            change.insert(0, ("Make a Copy", "win.copy"));
        }
        if selected.len() == 1 {
            change.insert(0, ("Rename…", "win.rename"));
            if on_photos || self.kind() != Kind::Folder {
                change.push(("Show in Its Folder", "win.show-folder"));
            }
            if !selected[0].is_dir && !on_photos {
                change.push(("Earlier Versions…", "win.versions"));
            }
        }
        section(&change);
        section(&[("Move to Trash", "win.trash")]);
        menu
    }

    fn selection_changed(&self) {
        let chosen = self.chosen();
        let selected = chosen.len();
        let only = |right: fn(&NodeSummary) -> bool| matches!(chosen.as_slice(), [node] if right(node));
        self.enable("request-files", only(|node| node.is_dir));
        self.enable("share-with-people", only(|node| node.is_dir));
        self.enable("versions", only(|node| !node.is_dir));
        self.enable("change-date", selected > 0 && chosen.iter().all(belongs));
        self.enable("copy", selected > 0 && chosen.iter().all(|node| !node.is_dir));
        for action in ["save", "move", "star", "unstar", "trash", "add-to-album", "take-out"] {
            self.enable(action, selected > 0);
        }
        for action in ["open", "rename", "share", "show-folder"] {
            self.enable(action, selected == 1);
        }
        let own_album = self.photos.album().is_some_and(|album| album.own);
        for action in ["rename-album", "delete-album"] {
            self.enable(action, own_album);
        }
        let state = self.state.borrow();
        if state.place.is_inside() {
            // About the own drive only: links, stars and albums.
            for action in ["star", "unstar", "share", "share-with-people", "request-files", "add-to-album", "take-out", "change-date"] {
                self.enable(action, false);
            }
        }
        if !state.may_change() {
            for action in ["rename", "move", "copy", "trash", "versions"] {
                self.enable(action, false);
            }
        }
    }

    /// What the person means: the photo as large as the window, or what is selected.
    fn chosen(&self) -> Vec<NodeSummary> {
        if let Some(photo) = self.viewer.now() {
            return vec![NodeSummary::clone(&photo)];
        }
        match self.state.borrow().place {
            Place::Shared | Place::Trash | Place::Folders | Place::FolderTrash => Vec::new(),
            Place::Photos => self.photos.selected().iter().map(|photo| NodeSummary::clone(photo)).collect(),
            Place::Files | Place::Starred | Place::Folder => self.files.selected(),
        }
    }

    fn sorted(&self, sort: Sort, descending: bool) {
        for (action, state) in [("sort", sort_name(sort).to_variant()), ("descending", descending.to_variant())] {
            let action = self.ui.window.lookup_action(action).and_downcast::<gio::SimpleAction>();
            if let Some(action) = action {
                action.set_state(&state);
            }
        }
        let mut settings = self.ui.settings.borrow_mut();
        (settings.sort, settings.descending) = (sort, descending);
    }

    // --- Going around ---

    fn go(self: &Rc<Self>, place: Place, folder: Option<String>) {
        {
            let mut state = self.state.borrow_mut();
            let was = std::mem::replace(&mut state.place, place);
            let way: Vec<String> =
                state.library_now().path(folder.as_deref()).iter().map(|folder| folder.node_id.clone()).collect();
            if (was, &state.way) != (place, &way) {
                let before = (was, std::mem::replace(&mut state.way, way));
                state.before.push(before);
                drop(state);
                self.files.unselect();
            }
        }
        if self.viewer.is_open() {
            self.viewer.forget();
            self.root.set_visible_child_name("drive");
        }
        self.leave_search();
        self.show();
        match place {
            Place::Photos => self.photos.begin(),
            Place::Files | Place::Starred | Place::Folder if self.files.focus() => {}
            _ => self.focus_page(),
        }
        if place == Place::Folders {
            self.ask_for_folders();
        }
    }

    fn go_back(self: &Rc<Self>) {
        if self.search_button.is_active() {
            return self.stop_search();
        }
        if self.state.borrow().place == Place::Photos && self.photos.album().is_some() {
            return self.photos.open_album(None);
        }
        let before = self.state.borrow_mut().before.pop();
        if let Some((place, way)) = before {
            {
                let mut state = self.state.borrow_mut();
                // The shared folder may be gone meanwhile.
                let gone = place.is_inside() && state.inside.is_none();
                state.place = if gone { Place::Folders } else { place };
                let library = state.library_now();
                let still = library.still_there(&way);
                state.way = library.path(still.as_deref()).iter().map(|folder| folder.node_id.clone()).collect();
            }
            self.files.unselect();
            self.show();
            // Photos stay where they were scrolled to.
            if !matches!(place, Place::Files | Place::Starred | Place::Folder) || !self.files.focus() {
                self.focus_page();
            }
        }
    }

    fn go_up(self: &Rc<Self>) {
        let (place, above) = {
            let state = self.state.borrow();
            if !matches!(state.place, Place::Files | Place::Folder) || state.way.is_empty() {
                return;
            }
            // The folder that was open is easy to find again.
            self.files.select_later(state.way[state.way.len() - 1].clone());
            (state.place, state.way.iter().rev().nth(1).cloned())
        };
        self.go(place, above);
    }

    fn folder(&self) -> Option<String> {
        self.state.borrow().way.last().cloned()
    }

    fn start_search(&self) {
        if self.state.borrow().place.has_files() {
            self.search_button.set_active(true);
            self.search.grab_focus();
        }
    }

    fn leave_search(&self) {
        self.search_button.set_active(false);
    }

    fn stop_search(&self) {
        self.leave_search();
        if self.state.borrow().place == Place::Photos {
            self.photos.begin();
        } else {
            self.files.view().grab_focus();
        }
    }

    fn kind(&self) -> Kind {
        if self.search_button.is_active() && !self.search.text().trim().is_empty() {
            Kind::Found
        } else if self.state.borrow().place == Place::Starred {
            Kind::Starred
        } else {
            Kind::Folder
        }
    }

    /// Draws everything that depends on where the person is.
    fn show(self: &Rc<Self>) {
        let kind = self.kind();
        let state = self.state.borrow();
        let place = state.place;
        let library = state.library_now();
        let folder = state.way.last().cloned();
        let may_add = matches!(place, Place::Files | Place::Folder) && state.may_change();
        // The small pictures are where the files are.
        if let Some(drive) = state.drive_now() {
            self.previews.follow(&drive);
        }
        let in_album = place == Place::Photos && self.photos.album().is_some();
        self.back.set_visible(!state.before.is_empty() || self.search_button.is_active() || in_album);
        let (trash, only_restores) = match state.inside() {
            Some(inside) => (&inside.trash, !inside.is_mine()),
            None => (&state.trash, false),
        };
        self.trash.show(trash, only_restores);
        let loaded = state.inside().map_or(state.loaded, |inside| inside.loaded);
        drop(state);

        let on_list = if place.is_inside() { Place::Folders } else { place };
        let row = PLACES.iter().position(|one| one.0 == on_list).and_then(|at| i32::try_from(at).ok());
        self.settling.set(true);
        self.places.select_row(row.and_then(|at| self.places.row_at_index(at)).as_ref());
        self.settling.set(false);

        self.top.set_visible_child_name(if self.search_button.is_active() { "search" } else { "path" });
        self.show_path(place, &library, folder.as_deref());
        let hint = match place {
            Place::Photos => "Search your photos",
            Place::Folder => "Search this folder",
            _ => "Search your drive",
        };
        self.search.set_placeholder_text(Some(hint));
        self.fit_view_menu(place);
        self.search_button.set_sensitive(place.has_files());
        self.add.set_visible(may_add);
        for action in ["upload-files", "upload-folder", "new-folder"] {
            self.enable(action, may_add);
        }

        if place == Place::Folders {
            // It says itself whether it waits for something.
            self.body.set_visible_child_name("folders");
        } else if !loaded && place.is_inside() {
            self.body.set_visible_child_name("loading");
        } else if loaded && place == Place::Photos {
            let words = if self.search_button.is_active() { self.search.text() } else { "".into() };
            self.photos.search(&words);
            self.body.set_visible_child_name("photos");
        } else if loaded {
            let shown = match kind {
                Kind::Found => Shown::Search(self.search.text().to_string()),
                Kind::Starred => Shown::Starred,
                Kind::Folder => Shown::Folder(folder),
            };
            let rows = library.list(&shown).into_iter().map(|node| Row::new(node, library.place(node))).collect();
            self.files.show(kind, rows);
            self.body.set_visible_child_name(match place {
                Place::Shared => "shared",
                Place::Trash | Place::FolderTrash => "trash",
                _ => "files",
            });
        }
        self.selection_changed();
        self.find_focus();
    }

    /// An empty page has nothing to go to, and what had the focus may be gone. Without any, GTK 4.14 does
    /// not even listen to shortcuts.
    fn find_focus(self: &Rc<Self>) {
        glib::idle_add_local_once(clone!(
            #[weak(rename_to = this)]
            self,
            move || {
                let window = &this.ui.window;
                let nobody = gtk::prelude::GtkWindowExt::focus(window).is_none() && open_dialog(window).is_none();
                if nobody && this.split.is_mapped() {
                    this.focus_page();
                }
            }
        ));
    }

    /// The first thing on the page, or its line in the list of places if it is empty.
    fn focus_page(&self) {
        let (page, focus) = (self.body.visible_child(), gtk::prelude::GtkWindowExt::focus(&self.ui.window));
        // Not from where it is already on: the next thing may be on the page that is just fading out.
        let _ = page.is_some_and(|page| {
            focus.is_some_and(|focus| focus.is_ancestor(&page)) || page.child_focus(gtk::DirectionType::TabForward)
        }) || self.places.selected_row().is_some_and(|here| here.grab_focus())
            || self.view.grab_focus();
    }

    fn show_path(self: &Rc<Self>, place: Place, library: &Library, folder: Option<&str>) {
        while let Some(child) = self.path.first_child() {
            self.path.remove(&child);
        }
        let way = library.path(folder);
        let title_of = |place| PLACES.iter().find(|one| one.0 == place).map_or("", |one| one.2);
        let album = self.photos.album().filter(|_| place == Place::Photos);
        let mut steps = match self.state.borrow().inside() {
            Some(inside) => vec![
                (Place::Folders, None, title_of(Place::Folders).to_string()),
                (Place::Folder, None, inside.name().to_string()),
            ],
            None => vec![(place, None, title_of(place).to_string())],
        };
        let files = if place.is_inside() { Place::Folder } else { place };
        steps.extend(way.iter().map(|folder| (files, Some(folder.node_id.clone()), folder.name.clone())));
        steps.extend(album.iter().map(|album| (place, None, album.name.clone())));
        if place == Place::FolderTrash {
            steps.push((place, None, title_of(Place::Trash).to_string()));
        }
        let inside = steps.len() - 1;
        for (at, (leads_to, id, name)) in steps.into_iter().enumerate() {
            if at > 0 {
                let between = gtk::Label::builder().label("/").css_classes(["dim-label"]).build();
                between.set_accessible_role(gtk::AccessibleRole::Presentation);
                self.path.append(&between);
            }
            let label = gtk::Label::builder()
                .label(&name)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .max_width_chars(28)
                .build();
            let step = gtk::Button::builder().child(&label).css_classes(["flat"]).build();
            if name.chars().count() > 28 {
                step.set_tooltip_text(Some(&name));
            }
            if at == inside {
                step.add_css_class("here");
            }
            let to_album = at > 0 && album.is_some();
            step.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| {
                    if place == Place::Photos {
                        if !to_album && this.photos.album().is_some() {
                            this.photos.open_album(None);
                        }
                    } else {
                        this.go(leads_to, id.clone());
                    }
                }
            ));
            self.path.append(&step);
        }
    }

    // --- The list from the server ---

    pub async fn enter(self: &Rc<Self>, session: Session) -> Result<(), String> {
        let places = self.ui.places.clone();
        let connecting = session.clone();
        let drive = work::run(move || connecting.connect(&places)).await.map_err(|error| plain(&error))?;
        self.state.replace(State { drive: Some(drive.clone()), session: Some(session.clone()), ..State::default() });
        self.previews.set_drive(Some(drive.clone()));
        self.account.set_subtitle(&session.username);
        self.leave_search();
        self.body.set_visible_child_name("loading");
        self.show();
        self.refresh();
        self.sync().enter(&session);
        glib::spawn_future_local(work::run(move || say_name(&drive)));
        Ok(())
    }

    pub fn session(&self) -> Option<Session> {
        self.state.borrow().session.clone()
    }

    /// Ends the sign-in, here at once, and on the server when what this returns is done.
    pub fn sign_out(&self) -> Option<glib::JoinHandle<()>> {
        let drive = self.state.borrow().drive.clone();
        self.leave(None);
        let drive = drive?;
        Some(glib::spawn_future_local(work::run(move || drop(drive.sign_out()))))
    }

    /// Everything that came out of the vault goes.
    fn leave(&self, why: Option<&str>) {
        self.stop_transfers();
        self.sync().leave();
        self.state.replace(State::default());
        self.viewer.forget();
        self.root.set_visible_child_name("drive");
        self.previews.set_drive(None);
        self.photos.forget();
        self.files.show(Kind::Folder, Vec::new());
        self.shared.forget();
        self.folders.forget();
        self.asked.set(self.asked.get() + 1);
        self.show_waiting(0);
        self.trash.show(&[], false);
        // Before it is gone from here, as closing it looks for it.
        let preferences = self.preferences.borrow().clone();
        if let Some(preferences) = preferences {
            preferences.dialog.force_close();
        }
        self.leave_search();
        self.storage.set_visible(false);
        if let Some(left) = self.left.get() {
            left(why);
        }
    }

    /// Whether this is still the drive on screen, after waiting for it.
    fn is_here(&self, drive: &Arc<DriveClient>) -> bool {
        let state = self.state.borrow();
        let inside = state.inside.as_ref().map(|inside| &inside.drive);
        state.drive.iter().chain(inside).any(|here| Arc::ptr_eq(here, drive))
    }

    /// This page, unless it is gone or somebody signed out by the time that it is asked for.
    fn for_now(self: &Rc<Self>, drive: &Arc<DriveClient>) -> impl Fn() -> Option<Rc<Self>> + use<> {
        let (this, drive) = (Rc::downgrade(self), drive.clone());
        move || this.upgrade().filter(|this| this.is_here(&drive))
    }

    fn refresh_if_old(self: &Rc<Self>) {
        let old = self.state.borrow().refreshed.is_some_and(|at| at.elapsed() >= OLD);
        if old && self.ui.window.is_active() {
            self.refresh();
        }
    }

    fn refresh(self: &Rc<Self>) {
        let place = self.state.borrow().place;
        if place == Place::Folders || place.is_inside() {
            self.ask_for_folders();
        }
        if place.is_inside() {
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            if state.drive.is_none() {
                return;
            }
            if state.refreshing {
                state.again = true;
                return;
            }
            state.refreshing = true;
        }
        if !self.state.borrow().loaded {
            self.body.set_visible_child_name("loading");
        }
        self.spawn(|this| async move { this.fetch().await });
    }

    async fn fetch(self: Rc<Self>) {
        loop {
            let Some(drive) = self.state.borrow().drive.clone() else { return };
            let first = !self.state.borrow().loaded;
            let previews = self.ui.places.previews();
            let found = work::run({
                let drive = drive.clone();
                move || {
                    let library = Library::new(drive.list_nodes()?);
                    let today = photos_page::today();
                    let all: Vec<Photo> =
                        library.all().iter().filter(|node| belongs(node)).cloned().map(Arc::new).collect();
                    let days = days_of(&all, today, day_here);
                    if first {
                        // Without them, small pictures are fetched again each time.
                        let _ = drive.keep_previews_in(previews.to_string_lossy().into_owned());
                    }
                    Ok((library, days, today))
                }
            })
            .await;
            if !self.is_here(&drive) {
                return;
            }
            match found {
                Ok((library, days, today)) => self.found(library, days, today),
                // It asked with a password or keys that are just being replaced. The new ones ask again.
                Err(_) if self.is_renewing() => {
                    self.state.borrow_mut().refreshing = false;
                    return;
                }
                Err(error) => {
                    self.not_found(&error);
                    return;
                }
            }
            let (trash, usage, shared) = work::run({
                let (drive, library) = (drive.clone(), self.state.borrow().library.clone());
                move || (drive.list_trash(), drive.get_usage(), Shared::ask(&drive, &library, when::now()))
            })
            .await;
            if !self.is_here(&drive) {
                return;
            }
            if let Ok(trash) = trash {
                self.state.borrow_mut().trash = trash_shown(trash);
                self.show();
            }
            if let Ok(usage) = usage {
                self.show_usage(&usage);
                self.state.borrow_mut().usage = Some(usage);
            }
            match shared {
                Ok(shared) => {
                    self.show_waiting(shared.waiting());
                    self.shared.show(shared);
                }
                Err(error) => self.shared.show_problem(&plain(&error)),
            }
            let mut state = self.state.borrow_mut();
            if !std::mem::take(&mut state.again) {
                state.refreshing = false;
                return;
            }
        }
    }

    fn found(self: &Rc<Self>, library: Library, days: Vec<Day>, today: i64) {
        let library = Arc::new(library);
        let first = {
            let mut state = self.state.borrow_mut();
            // Another device may have moved or removed the open folder.
            let still = library.still_there(&state.way);
            // In a shared folder, it is the way in there.
            if !state.place.is_inside() {
                state.way = library.path(still.as_deref()).iter().map(|folder| folder.node_id.clone()).collect();
            }
            state.library = library.clone();
            state.refreshed = Some(Instant::now());
            !std::mem::replace(&mut state.loaded, true)
        };
        self.photos.set_days(Rc::new(days), today);
        self.show();
        if !self.state.borrow().place.is_inside() {
            self.viewer.update(library);
        }
        if first && !self.search_button.is_active() {
            self.files.focus();
        }
    }

    fn not_found(&self, error: &DriveError) {
        if matches!(error, DriveError::Unauthorized { .. }) {
            return self.leave(Some("You were signed out. Sign in again."));
        }
        let loaded = {
            let mut state = self.state.borrow_mut();
            (state.refreshing, state.again) = (false, false);
            // Tries again when the person comes back.
            state.refreshed = Some(Instant::now());
            state.loaded &= !matches!(error, DriveError::OlderCopy);
            state.loaded
        };
        let place = self.state.borrow().place;
        if place == Place::Folders || place.is_inside() {
            // About what is not on screen. It is said when the person goes there.
        } else if matches!(error, DriveError::OlderCopy) {
            self.body.set_visible_child_name("older");
        } else if loaded {
            self.ui.say(&plain(error));
        } else {
            self.problem.set_description(Some(&glib::markup_escape_text(&plain(error))));
            self.body.set_visible_child_name("problem");
        }
    }

    fn show_waiting(&self, count: u64) {
        let new = files(usize::try_from(count).unwrap_or(usize::MAX));
        let text = if count > 0 { format!("{new} from others to collect") } else { String::new() };
        self.waiting.set_text(&count.to_string());
        self.waiting.set_tooltip_text(Some(&text));
        self.waiting.set_visible(count > 0);
        if let Some(line) = self.waiting.ancestor(gtk::ListBoxRow::static_type()) {
            line.update_property(&[gtk::accessible::Property::Description(&text)]);
        }
    }

    fn show_usage(&self, usage: &UsageSummary) {
        let size = |bytes| glib::format_size(bytes);
        let (used, all, text) = match usage.limit_bytes {
            Some(limit) => {
                let used = usage.used_bytes + usage.reclaimable_bytes;
                (used, limit, format!("{} of {} used", size(used), size(limit)))
            }
            // Not every server can tell how much is free.
            None if usage.free_bytes > 0 => {
                let text = format!("{} used, {} free", size(usage.used_bytes), size(usage.free_bytes));
                (usage.used_bytes, usage.used_bytes + usage.free_bytes, text)
            }
            None => (0, 0, format!("{} used", size(usage.used_bytes))),
        };
        #[allow(clippy::cast_precision_loss)]
        self.storage_bar.set_value(if all == 0 { 0.0 } else { (used as f64 / all as f64).clamp(0.0, 1.0) });
        self.storage_bar.set_visible(all > 0);
        self.storage_text.set_text(&text);
        self.storage.set_visible(true);
    }

    // --- Changes ---

    /// Changes something on the server, says how it went, and shows the drive as it is then.
    async fn change<T: Send + 'static>(
        self: &Rc<Self>,
        done: Option<&str>,
        change: impl FnOnce(&DriveClient) -> Result<T, DriveError> + Send + 'static,
    ) -> Option<T> {
        let drive = self.state.borrow().drive_now()?;
        let result = work::run({
            let drive = drive.clone();
            move || change(&drive)
        })
        .await;
        if !self.is_here(&drive) {
            return None;
        }
        let result = match result {
            Ok(result) => {
                if let Some(done) = done {
                    self.ui.say(done);
                }
                Some(result)
            }
            Err(error) => {
                self.ui.say(&plain(&error));
                None
            }
        };
        self.refresh();
        result
    }

    /// The same for several items. Gives back those that worked.
    async fn change_each(
        self: &Rc<Self>,
        ids: Vec<String>,
        change: impl Fn(&DriveClient, &str) -> Result<(), DriveError> + Send + Sync + 'static,
    ) -> Vec<String> {
        let Some(drive) = self.state.borrow().drive_now() else { return Vec::new() };
        self.change_each_in(drive, ids, change).await
    }

    async fn change_each_in(
        self: &Rc<Self>,
        drive: Arc<DriveClient>,
        ids: Vec<String>,
        change: impl Fn(&DriveClient, &str) -> Result<(), DriveError> + Send + Sync + 'static,
    ) -> Vec<String> {
        let all = ids.len();
        let results = work::run({
            let drive = drive.clone();
            move || at_once(ids, |id| change(&drive, id))
        })
        .await;
        if !self.is_here(&drive) {
            return Vec::new();
        }
        let (worked, failed): (Vec<_>, Vec<_>) = results.into_iter().partition(|(_, result)| result.is_ok());
        if let Some((_, Err(error))) = failed.first() {
            let why = plain(error);
            self.ui.say(&if all == 1 { why } else { format!("{} of {all} did not work. {why}", failed.len()) });
        }
        self.refresh();
        worked.into_iter().map(|(id, _)| id).collect()
    }

    async fn new_folder(self: Rc<Self>) {
        let folder = self.folder();
        let library = self.state.borrow().library_now();
        let problem = {
            let folder = folder.clone();
            move |name: &str| name_problem(&library, folder.as_deref(), name, None)
        };
        let Some(name) = dialogs::ask_name(&self.ui.window, "New Folder", "", "Create", problem).await else {
            return;
        };
        if let Some(id) = self.change(None, move |drive| drive.create_folder(name, folder)).await {
            self.files.select_later(id);
        }
    }

    async fn rename(self: Rc<Self>) {
        let Ok([node]) = <[NodeSummary; 1]>::try_from(self.chosen()) else { return };
        let library = self.state.borrow().library_now();
        let problem = {
            let (parent, id) = (node.parent_id.clone(), node.node_id.clone());
            move |name: &str| name_problem(&library, parent.as_deref(), name, Some(&id))
        };
        let name = dialogs::ask_name(&self.ui.window, "Rename", &node.name, "Rename", problem).await;
        if let Some(name) = name {
            self.change(None, move |drive| drive.rename_node(node.node_id, name, node.parent_id)).await;
        }
    }

    async fn move_away(self: Rc<Self>) {
        let selected = self.chosen();
        let ids: Vec<String> = selected.iter().map(|node| node.node_id.clone()).collect();
        if ids.is_empty() {
            return;
        }
        let (library, top) = {
            let state = self.state.borrow();
            (state.library_now(), state.top())
        };
        let from = selected[0].parent_id.clone().filter(|id| library.get(id).is_some());
        let to = dialogs::ask_folder(&self.ui.window, library.clone(), ids.clone(), from, top.clone()).await;
        let Some(to) = to else { return };
        let name = to.as_deref().and_then(|id| library.get(id)).map_or(&top, |node| &node.name).to_string();
        let worked = self.change_each(ids, move |drive, id| drive.move_node(id.to_string(), to.clone())).await;
        if !worked.is_empty() {
            let names: Vec<&str> = selected
                .iter()
                .filter(|node| worked.contains(&node.node_id))
                .map(|node| node.name.as_str())
                .collect();
            self.ui.say(&format!("{} moved to \"{name}\"", count_of(&names)));
        }
    }

    fn star(self: &Rc<Self>, nodes: &[NodeSummary], on: bool) {
        let ids = nodes.iter().filter(|node| node.starred != on).map(|node| node.node_id.clone()).collect();
        self.spawn(move |this| async move {
            this.change_each(ids, move |drive, id| drive.set_starred(id.to_string(), on).map(drop)).await;
        });
    }

    fn move_to_trash(self: &Rc<Self>) {
        let selected = self.chosen();
        if let Some(photo) = self.viewer.now() {
            self.viewer.take(&photo.node_id);
        }
        self.photos.unselect();
        self.spawn(move |this| async move {
            let folders: Vec<String> =
                selected.iter().filter(|node| node.is_dir).map(|node| node.node_id.clone()).collect();
            let ids = selected.iter().map(|node| node.node_id.clone()).collect();
            let worked = this
                .change_each(ids, move |drive, id| {
                    if folders.iter().any(|folder| folder == id) {
                        drive.trash_with_contents(id.to_string())
                    } else {
                        drive.delete_node(id.to_string())
                    }
                })
                .await;
            if worked.is_empty() {
                return;
            }
            let names: Vec<&str> = selected
                .iter()
                .filter(|node| worked.contains(&node.node_id))
                .map(|node| node.name.as_str())
                .collect();
            let text = format!("{} moved to Trash", count_of(&names));
            this.say_with_undo(&text, worked, |drive, id| {
                drive.restore_from_trash(id.to_string(), true).map(drop)
            });
        });
    }

    fn show_folder(self: &Rc<Self>, node: &NodeSummary) {
        self.files.select_later(node.node_id.clone());
        let place = if self.state.borrow().place.is_inside() { Place::Folder } else { Place::Files };
        self.go(place, node.parent_id.clone());
    }

    // --- Shared folders ---

    /// Asks which there are, and what is in the one that is open.
    fn ask_for_folders(self: &Rc<Self>) {
        let round = self.asked.get() + 1;
        self.asked.set(round);
        self.spawn(move |this| async move {
            let (own, open) = {
                let state = this.state.borrow();
                let Some(own) = state.drive.clone() else { return };
                (own, state.inside().map(|inside| (inside.folder.folder_id.clone(), inside.drive.clone())))
            };
            let found = work::run(move || {
                let folders = own.list_shared_folders()?;
                let Some((id, drive)) = open else { return Ok((folders, None)) };
                let Some(folder) = folders.iter().find(|folder| folder.folder_id == id).cloned() else {
                    return Ok((folders, None));
                };
                let library = drive.list_nodes().map(Library::new);
                let trash = drive.list_trash().map(trash_shown).unwrap_or_default();
                Ok::<_, DriveError>((folders, Some((folder, library, trash))))
            })
            .await;
            if this.asked.get() != round {
                return;
            }
            match found {
                Ok((folders, open)) => {
                    this.folders.show(folders);
                    this.found_inside(open).await;
                }
                Err(error @ DriveError::Unauthorized { .. }) => this.not_found(&error),
                Err(error) if this.state.borrow().place.is_inside() => this.ui.say(&plain(&error)),
                Err(error) => this.folders.show_problem(&plain(&error)),
            }
        });
    }

    async fn found_inside(self: &Rc<Self>, open: Option<(SharedFolder, Result<Library, DriveError>, Vec<TrashItem>)>) {
        if !self.state.borrow().place.is_inside() {
            return;
        }
        let Some((folder, library, trash)) = open else {
            self.ui.say("This shared folder is not there any more, or not for you");
            return self.close_folder();
        };
        let library = match library {
            Ok(library) => Arc::new(library),
            Err(DriveError::OlderCopy) => {
                let sure = dialogs::confirm(
                    &self.ui.window,
                    "The Server Went Back in Time",
                    "It is showing an older copy of this shared folder than this computer has seen, so newer files \
                     may be missing. Go on only if you know that the server was restored from a backup.",
                    "Go On With the Older Copy",
                );
                if sure.await {
                    self.change(None, |drive| drive.accept_older_copy()).await;
                } else {
                    self.close_folder();
                }
                return;
            }
            Err(error) => {
                self.ui.say(&plain(&error));
                if !self.state.borrow().inside().is_some_and(|inside| inside.loaded) {
                    self.close_folder();
                }
                return;
            }
        };
        let first = {
            let mut state = self.state.borrow_mut();
            // Somebody else may have moved or removed the folder that is open in it.
            let still = library.still_there(&state.way);
            state.way = library.path(still.as_deref()).iter().map(|folder| folder.node_id.clone()).collect();
            let Some(inside) = &mut state.inside else { return };
            // With other rights, the menu has other lines.
            if inside.folder.role != folder.role {
                self.menu_is_for.set(None);
            }
            (inside.folder, inside.library, inside.trash) = (folder, library.clone(), trash);
            !std::mem::replace(&mut inside.loaded, true)
        };
        self.show();
        self.viewer.update(library);
        if first {
            self.files.focus();
        }
    }

    async fn enter_folder(self: Rc<Self>, folder: SharedFolder) {
        let Some(own) = self.state.borrow().drive.clone() else { return };
        let id = folder.folder_id.clone();
        let opened = work::run({
            let own = own.clone();
            move || own.open_shared_folder(id)
        })
        .await;
        if !self.is_here(&own) {
            return;
        }
        match opened {
            Ok(drive) => {
                {
                    let mut state = self.state.borrow_mut();
                    // Going back leads to this one, and no longer to the last.
                    state.before.retain(|before| !before.0.is_inside());
                    if state.place.is_inside() {
                        (state.place, state.way) = (Place::Folders, Vec::new());
                    }
                    state.inside = Some(Inside { folder, drive, library: Arc::default(), trash: Vec::new(), loaded: false });
                }
                self.menu_is_for.set(None);
                self.go(Place::Folder, None);
                self.ask_for_folders();
            }
            Err(error) => {
                self.ui.say(&plain(&error));
                self.ask_for_folders();
            }
        }
    }

    /// Back to the list, with nothing left of it.
    fn close_folder(self: &Rc<Self>) {
        {
            let mut state = self.state.borrow_mut();
            state.inside = None;
            state.before.retain(|before| !before.0.is_inside());
            (state.place, state.way) = (Place::Files, Vec::new());
        }
        self.go(Place::Folders, None);
    }

    /// Asks the own drive for something about shared folders.
    async fn about_folders<T: Send + 'static>(
        self: &Rc<Self>,
        ask: impl FnOnce(&DriveClient) -> Result<T, DriveError> + Send + 'static,
    ) -> Option<T> {
        let own = self.state.borrow().drive.clone()?;
        let answer = work::run({
            let own = own.clone();
            move || ask(&own)
        })
        .await;
        if !self.is_here(&own) {
            return None;
        }
        answer.map_err(|error| self.ui.say(&plain(&error))).ok()
    }

    fn my_name(&self) -> String {
        self.session().map(|session| session.username).filter(|name| !name.is_empty()).unwrap_or("Somebody".to_string())
    }

    /// Opens one that was just made or joined.
    async fn enter_by_id(self: Rc<Self>, id: String) {
        let found = self.about_folders(move |own| Ok(own.list_shared_folders()?.into_iter().find(|one| one.folder_id == id)));
        if let Some(Some(folder)) = found.await {
            self.enter_folder(folder).await;
        }
    }

    async fn new_shared_folder(self: Rc<Self>) {
        let Some(name) = dialogs::ask_name(&self.ui.window, "New Shared Folder", "", "Create", |_| None).await else {
            return;
        };
        let me = self.my_name();
        if let Some(id) = self.about_folders(move |own| own.create_shared_folder(name, me)).await {
            self.clone().enter_by_id(id).await;
            // Nobody else is in it yet, and that is what it is for.
            self.show_people();
        }
    }

    fn keep_shared_here(self: &Rc<Self>, keep: bool) {
        let Some(id) = self.state.borrow().inside().map(|inside| inside.folder.folder_id.clone()) else { return };
        self.sync().keep_shared(&id, keep);
        self.menu_is_for.set(None);
        self.show();
        self.ui.say(if keep { "It comes to this computer now" } else { "It leaves this computer, and stays for everybody" });
    }

    /// Makes a shared folder of the selected one, which may take a while.
    async fn share_with_people(self: Rc<Self>) {
        let chosen = self.chosen();
        let ([folder], Some(drive)) = (chosen.as_slice(), self.state.borrow().drive.clone()) else { return };
        if !folder.is_dir || !folder_dialogs::ask_to_share(&self.ui.window, &folder.name).await || !self.is_here(&drive) {
            return;
        }
        let (folder, me) = (folder.clone(), self.my_name());
        let bytes = self.state.borrow().library.bytes_in(&folder.node_id);
        let this = self.for_now(&drive);
        let made: Arc<Mutex<Option<String>>> = Arc::default();
        self.transfers.add(Batch {
            doing: "Sharing",
            files: vec![(folder.name.clone(), bytes)],
            work: Box::new({
                let made = made.clone();
                move |meter| {
                    transfers::run_share(&drive, &folder, bytes, &me, meter, |id| {
                        *made.lock().unwrap_or_else(PoisonError::into_inner) = Some(id);
                    })
                }
            }),
            then: Box::new(move |outcome, stopped| {
                let Some(this) = this() else { return };
                this.refresh();
                let Some(id) = made.lock().unwrap_or_else(PoisonError::into_inner).take() else {
                    match outcome.problems.first() {
                        Some((name, error)) => this.ui.say(&format!("{name}: {}", plain(error))),
                        None if stopped => this.ui.say("Stopped. The folder is where it was."),
                        None => {}
                    }
                    return;
                };
                this.spawn(|this| async move {
                    this.clone().enter_by_id(id.clone()).await;
                    // Nobody else is in it yet, and that is what it is for.
                    if this.state.borrow().inside().is_some_and(|inside| inside.folder.folder_id == id) {
                        this.show_people();
                    }
                });
            }),
        });
    }

    pub async fn join_folder(self: &Rc<Self>, link: FolderLink) {
        if !self.session().is_some_and(|session| session.is_at(&link.server)) {
            return self.ui.say(&format!("This invitation is for {}. Sign in there first.", link.server));
        }
        let code = link.code.clone();
        let Some(offered) = self.about_folders(move |own| own.look_at_folder_invitation(code)).await else { return };
        let me = self.my_name();
        if !folder_dialogs::ask_to_join(&self.ui.window, &offered, &me).await {
            return;
        }
        if let Some(id) = self.about_folders(move |own| own.accept_folder_invitation(link.code, me)).await {
            self.clone().enter_by_id(id).await;
        }
    }

    fn show_people(&self) {
        let state = self.state.borrow();
        if let (Some(own), Some(inside)) = (state.drive.clone(), state.inside()) {
            folder_dialogs::people(&self.ui.window, own, inside.folder.clone());
        }
    }

    async fn rename_shared_folder(self: Rc<Self>) {
        let Some(folder) = self.state.borrow().inside().map(|inside| inside.folder.clone()) else { return };
        let before = folder.name.clone().unwrap_or_default();
        let name = dialogs::ask_name(&self.ui.window, "Rename Shared Folder", &before, "Rename", |_| None).await;
        let Some(name) = name else { return };
        if self.about_folders(move |own| own.rename_shared_folder(folder.folder_id, name)).await.is_some() {
            self.ask_for_folders();
        }
    }

    async fn leave_shared_folder(self: Rc<Self>) {
        let Some(folder) = self.state.borrow().inside().map(|inside| inside.folder.clone()) else { return };
        let (name, mine) = (folder.name.clone().unwrap_or_default(), folder.role == FolderRole::Owner);
        let (title, text, go) = if mine {
            (
                format!("Delete \"{name}\" for Everybody?"),
                "Everything in it is deleted for good, for everybody in it. This can't be undone. Download first what \
                 somebody still needs.",
                "Delete for Good",
            )
        } else {
            (
                format!("Leave \"{name}\"?"),
                "You will not see it any more. To come back, you need a new invitation. What you added stays in the \
                 folder.",
                "Leave",
            )
        };
        if !dialogs::confirm(&self.ui.window, &title, text, go).await {
            return;
        }
        let left = self.about_folders(move |own| {
            let id = folder.folder_id;
            if mine {
                return own.delete_shared_folder(id);
            }
            let me = own.list_folder_members(id.clone())?.into_iter().find(|member| member.is_me);
            me.map_or(Ok(()), |me| own.remove_folder_member(id, me.member_id, false))
        });
        if left.await.is_some() {
            self.close_folder();
        }
    }

    // --- Photos ---

    fn look_at(self: &Rc<Self>, photos: Vec<Photo>, at: usize) {
        let (drive, library) = {
            let state = self.state.borrow();
            (state.drive_now(), state.library_now())
        };
        if let (Some(drive), false) = (drive, photos.is_empty()) {
            self.root.set_visible_child_name("viewer");
            self.viewer.open(drive, library, photos, at);
        }
    }

    fn stop_looking(self: &Rc<Self>, last: &str) {
        self.root.set_visible_child_name("drive");
        if self.state.borrow().place == Place::Photos {
            self.photos.come_back_to(last);
        } else {
            self.files.view().grab_focus();
        }
        self.selection_changed();
    }

    /// Another album is open, or something else is selected.
    fn album_changed(self: &Rc<Self>) {
        self.selection_changed();
        if self.state.borrow().place == Place::Photos {
            let library = self.state.borrow().library.clone();
            self.show_path(Place::Photos, &library, None);
            let state = self.state.borrow();
            let back = !state.before.is_empty() || self.photos.album().is_some() || self.search_button.is_active();
            self.back.set_visible(back);
            drop(state);
            self.fit_view_menu(Place::Photos);
        }
    }

    fn fit_view_menu(&self, place: Place) {
        let own_album = place == Place::Photos && self.photos.album().is_some_and(|album| album.own);
        if self.menu_is_for.replace(Some((place, own_album))) != Some((place, own_album)) {
            self.view.set_menu_model(Some(&self.view_menu(place)));
        }
    }

    fn view_menu(&self, place: Place) -> gio::Menu {
        let menu = gio::Menu::new();
        let section = |title: Option<&str>, items: &[(&str, &str)]| {
            let section = gio::Menu::new();
            for (label, action) in items {
                section.append(Some(label), Some(action));
            }
            menu.append_section(title, &section);
        };
        if place == Place::Photos {
            section(None, &[("Larger Photos", "win.larger"), ("Smaller Photos", "win.smaller")]);
            if self.photos.album().is_some_and(|album| album.own) {
                section(None, &[("Rename Album…", "win.rename-album"), ("Delete Album…", "win.delete-album")]);
            }
        } else if place.has_files() {
            if let Some(inside) = self.state.borrow().inside() {
                let people = if inside.is_mine() { "Share This Folder…" } else { "Who Is in This Folder…" };
                let mut about = vec![(people, "win.folder-people")];
                if inside.may_change() {
                    about.push(("Trash of This Folder", "win.folder-trash"));
                }
                match self.sync().keeps_shared(&inside.folder.folder_id) {
                    Some(true) => {
                        about.push(("Open on This Computer", "win.open-shared-here"));
                        about.push(("Do Not Keep on This Computer", "win.leave-shared-out"));
                    }
                    Some(false) => about.push(("Keep on This Computer", "win.keep-shared-here")),
                    None => {}
                }
                if inside.is_mine() {
                    about.push(("Rename This Shared Folder…", "win.rename-shared-folder"));
                    about.push(("Delete This Shared Folder…", "win.leave-shared-folder"));
                } else {
                    about.push(("Leave This Shared Folder…", "win.leave-shared-folder"));
                }
                section(None, &about);
            }
            let sorts = [("Name", "win.sort::name"), ("Last Changed", "win.sort::changed"), ("Size", "win.sort::size")];
            section(Some("Sort By"), &sorts);
            section(None, &[("Reverse Order", "win.descending")]);
        }
        if !place.has_files() {
            section(None, &[("Refresh", "win.refresh")]);
        } else {
            section(None, &[("Select All", "win.select-all"), ("Refresh", "win.refresh")]);
        }
        menu
    }

    fn resize_photos(self: &Rc<Self>, larger: bool) {
        if self.state.borrow().place != Place::Photos {
            return;
        }
        self.photos.resize(larger);
        self.ui.settings.borrow_mut().tiles = self.photos.tiles();
    }

    async fn add_to_album(self: Rc<Self>) {
        let chosen: Vec<NodeSummary> = self.chosen().into_iter().filter(belongs).collect();
        if chosen.is_empty() {
            return;
        }
        let own = self.photos.albums().into_iter().filter(|album| album.own);
        let albums = own.map(|album| (album.name, album.photos.len())).collect();
        let Some(album) = dialogs::ask_album(&self.ui.window, albums).await else { return };
        let ids = chosen.into_iter().map(|node| node.node_id).collect();
        let into = album.clone();
        let worked = self
            .change_each(ids, move |drive, id| {
                drive.change_albums(id.to_string(), vec![into.clone()], Vec::new()).map(drop)
            })
            .await;
        if !worked.is_empty() {
            self.photos.unselect();
            self.ui.say(&format!("Added {} to \"{album}\"", photos(worked.len())));
        }
    }

    fn take_out(self: &Rc<Self>, chosen: Vec<NodeSummary>, album: String) {
        self.photos.unselect();
        self.spawn(move |this| async move {
            let ids = chosen.into_iter().map(|node| node.node_id).collect();
            let from = album.clone();
            let worked = this
                .change_each(ids, move |drive, id| {
                    drive.change_albums(id.to_string(), Vec::new(), vec![from.clone()]).map(drop)
                })
                .await;
            if !worked.is_empty() {
                let text = format!("Took {} out of \"{album}\"", photos(worked.len()));
                this.say_with_undo(&text, worked, move |drive, id| {
                    drive.change_albums(id.to_string(), vec![album.clone()], Vec::new()).map(drop)
                });
            }
        });
    }

    fn in_album(&self, name: &str) -> Vec<String> {
        let album = self.photos.albums().into_iter().find(|album| album.own && album.name == name);
        album.map(|album| album.photos.iter().map(|photo| photo.node_id.clone()).collect()).unwrap_or_default()
    }

    async fn rename_album(self: Rc<Self>) {
        let Some(open) = self.photos.album().filter(|album| album.own) else { return };
        let taken: Vec<String> =
            self.photos.albums().into_iter().filter(|album| album.own).map(|album| album.name).collect();
        let problem = move |name: &str| {
            // Nobody could tell them apart again.
            taken.iter().any(|one| one == name).then_some("There is an album with this name already")
        };
        let name = dialogs::ask_name(&self.ui.window, "Rename Album", &open.name, "Rename", problem).await;
        let Some(name) = name else { return };
        let (from, to) = (open.name.clone(), name.clone());
        let ids = self.in_album(&open.name);
        self.photos.open_album(None);
        let worked = self
            .change_each(ids, move |drive, id| {
                drive.change_albums(id.to_string(), vec![to.clone()], vec![from.clone()]).map(drop)
            })
            .await;
        if !worked.is_empty() {
            self.ui.say(&format!("The album is now called \"{name}\""));
        }
    }

    /// The photos stay.
    async fn delete_album(self: Rc<Self>) {
        let Some(open) = self.photos.album().filter(|album| album.own) else { return };
        let text = format!("The photos in \"{}\" stay in your drive.", open.name);
        if !dialogs::confirm(&self.ui.window, "Delete This Album?", &text, "Delete").await {
            return;
        }
        let ids = self.in_album(&open.name);
        self.photos.open_album(None);
        let name = open.name.clone();
        let worked = self
            .change_each(ids, move |drive, id| {
                drive.change_albums(id.to_string(), Vec::new(), vec![name.clone()]).map(drop)
            })
            .await;
        if !worked.is_empty() {
            let name = open.name;
            self.say_with_undo("Album deleted. Its photos are still here.", worked, move |drive, id| {
                drive.change_albums(id.to_string(), vec![name.clone()], Vec::new()).map(drop)
            });
        }
    }

    fn say_with_undo(
        self: &Rc<Self>,
        text: &str,
        ids: Vec<String>,
        undo: impl Fn(&DriveClient, &str) -> Result<(), DriveError> + Send + Sync + 'static,
    ) {
        let (back, undo) = (Rc::downgrade(self), Arc::new(undo));
        // Where it was done, wherever the person is by the time that they want it back.
        let Some(drive) = self.state.borrow().drive_now() else { return };
        self.ui.say_with(text, "Undo", move || {
            let (Some(this), drive, ids, undo) = (back.upgrade(), drive.clone(), ids.clone(), undo.clone()) else {
                return;
            };
            this.spawn(move |this| async move {
                this.change_each_in(drive, ids, move |drive, id| undo(drive, id)).await;
            });
        });
    }

    async fn restore(self: Rc<Self>, item: TrashItem) {
        let done = format!("\"{}\" is back", item.name);
        self.change(Some(&done), move |drive| drive.restore_from_trash(item.node_id, true)).await;
    }

    async fn delete_forever(self: Rc<Self>, item: TrashItem) {
        let text = format!("\"{}\" can't be brought back after this.", item.name);
        if dialogs::confirm(&self.ui.window, "Delete Forever?", &text, "Delete Forever").await {
            self.change(Some("Deleted for good"), move |drive| drive.delete_forever(item.node_id)).await;
        }
    }

    async fn empty_trash(self: Rc<Self>) {
        let text = "Everything in it is deleted for good. This can't be undone.";
        if !dialogs::confirm(&self.ui.window, "Empty the Trash?", text, "Empty Trash").await {
            return;
        }
        self.trash.set_busy(true);
        let is_empty = self
            .change(None, |drive| {
                drive.empty_trash()?;
                // A folder stays while something in it is not in the trash.
                Ok(drive.list_trash().map_or(true, |left| trash_shown(left).is_empty()))
            })
            .await;
        self.trash.set_busy(false);
        match is_empty {
            Some(true) => self.ui.say("The trash is empty"),
            Some(false) => self.ui.say("Folders with something in them that is not in the trash are still here"),
            None => {}
        }
    }

    async fn earlier_versions(self: Rc<Self>) {
        let Ok([file]) = <[NodeSummary; 1]>::try_from(self.chosen()) else { return };
        let Some(drive) = self.state.borrow().drive_now() else { return };
        let Some(version) = file_dialogs::ask_version(&self.ui.window, drive, &file).await else { return };
        let done = format!("\"{}\" is as it was {}", file.name, when::moment(version.created_at));
        self.files.select_later(file.node_id.clone());
        self.change(Some(&done), move |drive| drive.restore_version(file.node_id, version.version)).await;
    }

    async fn change_date(self: Rc<Self>) {
        let chosen: Vec<NodeSummary> = self.chosen().into_iter().filter(belongs).collect();
        let Some(first) = chosen.first() else { return };
        let taken = file_dialogs::ask_date(&self.ui.window, chosen.len(), first.dated_at).await;
        let Some(taken) = taken else { return };
        let ids = chosen.into_iter().map(|photo| photo.node_id).collect();
        let worked = self
            .change_each(ids, move |drive, id| drive.set_taken_at(id.to_string(), Some(taken)).map(drop))
            .await;
        if !worked.is_empty() {
            self.ui.say(if worked.len() == 1 { "Date changed" } else { "Dates changed" });
        }
    }

    // --- Links for people without an account ---

    fn share(self: &Rc<Self>) {
        let (chosen, drive) = (self.chosen(), self.state.borrow().drive.clone());
        if let ([node], Some(drive)) = (chosen.as_slice(), drive) {
            let this = self.for_now(&drive);
            share_dialogs::share(&self.ui.window, drive, node.clone(), move || {
                if let Some(this) = this() {
                    this.refresh();
                }
            });
        }
    }

    fn request_files(self: &Rc<Self>) {
        let (chosen, drive) = (self.chosen(), self.state.borrow().drive.clone());
        if let ([folder], Some(drive)) = (chosen.as_slice(), drive) {
            let this = self.for_now(&drive);
            share_dialogs::request(&self.ui.window, drive, folder.clone(), move || {
                if let Some(this) = this() {
                    this.refresh();
                }
            });
        }
    }

    fn change_link_end(self: &Rc<Self>, link: Link) {
        let (Some(node), Some(drive)) = (link.node.clone(), self.state.borrow().drive.clone()) else { return };
        let this = self.for_now(&drive);
        share_dialogs::change_end(&self.ui.window, drive, link, &node.name, move |said| {
            if let Some(this) = this() {
                this.ui.say(&said);
                this.refresh();
            }
        });
    }

    fn change_link_password(self: &Rc<Self>, link: Link) {
        let (Some(node), Some(drive)) = (link.node.clone(), self.state.borrow().drive.clone()) else { return };
        let this = self.for_now(&drive);
        share_dialogs::change_password(&self.ui.window, drive, link, &node.name, move || {
            if let Some(this) = this() {
                this.refresh();
            }
        });
    }

    async fn turn_link_off(self: Rc<Self>, link: Link) {
        let what = called(&link.node);
        let text = format!("Whoever has it can't open {what} any more. Nothing is deleted from your drive.");
        if dialogs::confirm(&self.ui.window, "Turn Off This Link?", &text, "Turn Off").await {
            self.change(Some("Link turned off"), move |drive| drive.revoke_share(link.id)).await;
        }
    }

    /// Puts what others sent into the folder. Tells whether that worked for all of it.
    async fn collect(self: &Rc<Self>, request: &Request) -> bool {
        self.shared.set_busy(&request.id, true);
        let id = request.id.clone();
        let collected = self.change(None, move |drive| drive.fetch_file_request_uploads(id)).await;
        self.shared.set_busy(&request.id, false);
        let Some(collected) = collected else { return false };
        let damaged = collected.unreadable;
        let Some(first) = collected.files.first() else {
            if damaged.is_empty() {
                self.ui.say("No new files yet");
            }
            return self.remove_damaged(request, damaged).await;
        };
        let count = files(collected.files.len());
        // Without a folder they are at the top, as nobody would find them in the trash.
        let folder = Some(first.folder_id.clone()).filter(|id| !id.is_empty());
        let text = match &request.folder {
            Some(into) if folder.is_some() => format!("Put {count} into \"{}\"", into.name),
            _ => format!("Put {count} into Files, as the folder is gone"),
        };
        let (this, node) = (Rc::downgrade(self), first.node_id.clone());
        self.ui.say_with(&text, "Show", move || {
            if let Some(this) = this.upgrade() {
                this.files.select_later(node.clone());
                this.go(Place::Files, folder.clone());
            }
        });
        self.remove_damaged(request, damaged).await
    }

    /// Damaged files would stay in the list for ever, and the request with them. Tells whether none are left.
    async fn remove_damaged(self: &Rc<Self>, request: &Request, damaged: Vec<String>) -> bool {
        if damaged.is_empty() {
            return true;
        }
        let one = damaged.len() == 1;
        let title = format!("{} Can't Be Opened", if one { "1 File".to_string() } else { format!("{} Files", damaged.len()) });
        let text = if one {
            "It is damaged, so nothing in it can be read. Ask whoever sent it to send it again. Until you remove \
             it, it waits in this list."
        } else {
            "They are damaged, so nothing in them can be read. Ask whoever sent them to send them again. Until you \
             remove them, they wait in this list."
        };
        if !dialogs::confirm(&self.ui.window, &title, text, "Remove").await {
            return false;
        }
        let (id, done) = (request.id.clone(), if one { "Damaged file removed" } else { "Damaged files removed" });
        self.change(Some(done), move |drive| drive.remove_unreadable_uploads(id, damaged)).await.is_some()
    }

    async fn copy_link(self: Rc<Self>, request: Request) {
        if let Some(link) = self.change(Some("Link copied"), move |drive| drive.file_request_link(request.id)).await {
            self.ui.window.clipboard().set_text(&link);
        }
    }

    async fn show_request_code(self: Rc<Self>, request: Request) {
        let Some(link) = self.change(None, move |drive| drive.file_request_link(request.id)).await else { return };
        let into = called(&request.folder);
        share_dialogs::show_code(&self.ui.window, &link, &format!("Whoever scans this can send files for {into}."));
    }

    /// A server from before 1.0.1 does not list it any more then, with what still waits there. So that comes
    /// first.
    async fn stop_request(self: Rc<Self>, request: Request) {
        let text = match request.waiting {
            0 => "Nobody can send files with it any more. What you collected stays in your drive.",
            _ => "Nobody can send files with it any more. What arrived already is put into the folder first.",
        };
        if !dialogs::confirm(&self.ui.window, "Turn Off This Request?", text, "Turn Off").await {
            return;
        }
        if request.waiting > 0 && !self.collect(&request).await {
            let text = "Not everything that others sent could be put into the folder, as it is damaged or the server \
                        did not answer. If you turn the request off now, the rest may be lost.";
            if !dialogs::confirm(&self.ui.window, "Turn It Off Anyway?", text, "Turn Off Anyway").await {
                return;
            }
        }
        self.change(Some("Request turned off"), move |drive| drive.disable_file_request(request.id)).await;
    }

    // --- The account ---

    fn open_preferences(self: &Rc<Self>) {
        let (drive, session, usage) = {
            let state = self.state.borrow();
            (state.drive.clone(), state.session.clone(), state.usage.clone())
        };
        let (Some(drive), Some(session), None) = (drive, session, self.preferences.borrow().as_ref()) else { return };
        let (this, transferring) = (Rc::downgrade(self), Rc::downgrade(&self.transfers));
        let preferences = Preferences::open(
            &self.ui,
            drive,
            session,
            usage.as_ref(),
            self.sync().page(),
            move || transferring.upgrade().is_some_and(|transfers| transfers.is_busy()),
            move |wish| {
                let Some(this) = this.upgrade() else { return };
                match wish {
                    preferences::Wish::Renewed(session) => {
                        this.spawn(|this| async move { this.go_on_with(session).await });
                    }
                    preferences::Wish::Left(why) => this.leave(Some(why)),
                    preferences::Wish::Changed => this.refresh(),
                }
            },
        );
        preferences.dialog.connect_closed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| drop(this.preferences.take())
        ));
        self.preferences.replace(Some(preferences));
    }

    fn is_renewing(&self) -> bool {
        self.preferences.borrow().as_ref().is_some_and(|preferences| preferences.is_renewing())
    }

    /// The same drive, with another password or other keys.
    async fn go_on_with(self: Rc<Self>, session: Session) {
        if let Some(renewed) = self.renewed.get() {
            renewed(session.clone());
        }
        self.sync().renewed(&session);
        let (places, connecting) = (self.ui.places.clone(), session.clone());
        let connected = work::run(move || {
            let drive = connecting.connect(&places)?;
            // Other keys do not open the name that was there.
            say_name(&drive);
            Ok::<_, DriveError>(drive)
        });
        let Ok(drive) = connected.await else {
            return self.leave(Some("Sign in again with your new password."));
        };
        {
            let mut state = self.state.borrow_mut();
            // What the one before still asks for is not waited for any more.
            (state.refreshing, state.again) = (false, false);
            state.drive = Some(drive.clone());
            state.session = Some(session.clone());
        }
        self.previews.set_drive(Some(drive.clone()));
        // An open shared folder still has the sign-in from before, which may have ended.
        let was_inside = self.state.borrow().place.is_inside();
        if self.state.borrow_mut().inside.take().is_some() && was_inside {
            self.close_folder();
        }
        let preferences = self.preferences.borrow().clone();
        if let Some(preferences) = preferences {
            preferences.renewed(session, drive);
        }
        self.refresh();
    }

    // --- Uploads, copies and downloads ---

    /// Next to each file, a second one.
    fn copy(self: &Rc<Self>) {
        let files = self.chosen();
        let Some(drive) = self.state.borrow().drive_now() else { return };
        if files.is_empty() || files.iter().any(|node| node.is_dir) {
            return;
        }
        let this = self.for_now(&drive);
        let only = only_one(files.iter().map(|file| &file.name));
        let made: Arc<Mutex<Option<String>>> = Arc::default();
        self.transfers.add(Batch {
            doing: "Copying",
            files: files.iter().map(|file| (file.name.clone(), file.size_bytes)).collect(),
            work: Box::new({
                let made = made.clone();
                move |meter| {
                    transfers::run_copy(&drive, &files, meter, |id| {
                        *made.lock().unwrap_or_else(PoisonError::into_inner) = Some(id.to_string());
                    })
                }
            }),
            then: Box::new(move |outcome, stopped| {
                let Some(this) = this() else { return };
                if let (Some(copy), 1) = (made.lock().unwrap_or_else(PoisonError::into_inner).take(), outcome.done) {
                    this.files.select_later(copy);
                }
                this.tell(&outcome, stopped, "copied", only.as_deref());
                this.refresh();
            }),
        });
    }

    pub fn is_transferring(&self) -> bool {
        self.transfers.is_busy()
    }

    pub fn stop_transfers(&self) {
        self.transfers.stop();
    }

    async fn choose_uploads(self: Rc<Self>, folders: bool) {
        let title = if folders { "Upload a Folder" } else { "Upload Files" };
        let dialog = gtk::FileDialog::builder().title(title).accept_label("Upload").modal(true).build();
        let window = Some(&self.ui.window);
        let chosen = if folders {
            dialog.select_multiple_folders_future(window).await
        } else {
            dialog.open_multiple_future(window).await
        };
        // Closing it without a choice counts as an error there.
        let Ok(chosen) = chosen else { return };
        let all = chosen.n_items();
        let files: Vec<PathBuf> = chosen.iter::<gio::File>().flatten().filter_map(|file| file.path()).collect();
        let unreadable = usize::try_from(all).unwrap_or(files.len()) - files.len();
        self.upload(files, unreadable).await;
    }

    async fn upload(self: Rc<Self>, files: Vec<PathBuf>, unreadable: usize) {
        let Some(drive) = self.state.borrow().drive_now().filter(|_| self.state.borrow().may_change()) else {
            return self.ui.say("You can look at what is in this folder. Its owner can let you add files, too.");
        };
        let into = self.folder();
        let there: Vec<String> =
            self.state.borrow().library_now().inside(into.as_deref()).map(|node| node.name.clone()).collect();
        let plan = work::run(move || plan_upload(&files, &there)).await;
        let skipped = plan.skipped + unreadable;
        if skipped > 0 {
            let items = if skipped == 1 { "1 item".to_string() } else { format!("{skipped} items") };
            self.ui.say(&format!("{items} could not be read and will be missing"));
        }
        if plan.files.is_empty() && plan.folders.is_empty() || !self.is_here(&drive) {
            return;
        }
        let this = self.for_now(&drive);
        let only = only_one(plan.files.iter().map(|file| &file.name));
        self.transfers.add(Batch {
            doing: "Uploading",
            files: plan.files.iter().map(|file| (file.name.clone(), file.bytes)).collect(),
            work: Box::new(move |meter| {
                let pictures = SmallPictures::default();
                let outcome = transfers::run_upload(&drive, &plan, into, meter, |file, id| {
                    if let Some(picture) = small_picture(file) {
                        pictures.add(&drive, id, picture);
                    }
                });
                pictures.store(&drive);
                outcome
            }),
            then: Box::new(move |outcome, stopped| {
                if let Some(this) = this() {
                    this.tell(&outcome, stopped, "uploaded", only.as_deref());
                    this.refresh();
                }
            }),
        });
    }

    fn open(self: &Rc<Self>, node: &NodeSummary) {
        if node.is_dir {
            let place = if self.state.borrow().place.is_inside() { Place::Folder } else { Place::Files };
            return self.go(place, Some(node.node_id.clone()));
        }
        if belongs(node) {
            // With those around it, in the order on screen.
            let list: Vec<Photo> = if self.state.borrow().place == Place::Photos {
                self.photos.selected()
            } else {
                self.files.listed().into_iter().filter(belongs).map(Arc::new).collect()
            };
            let at = list.iter().position(|photo| photo.node_id == node.node_id).unwrap_or(0);
            return self.look_at(list, at);
        }
        self.open_elsewhere(node);
    }

    fn open_elsewhere(self: &Rc<Self>, node: &NodeSummary) {
        let node = node.clone();
        self.spawn(move |this| async move {
            let places = this.ui.places.clone();
            let about = node.clone();
            let copy = work::run(move || copies::place_for(&places, &about).map(|copy| (copy.is_file(), copy))).await;
            match copy {
                Ok((true, copy)) => this.launch(copy).await,
                Ok((false, copy)) => this.fetch_to_open(&node, copy),
                Err(error) => this.ui.say(&plain(&error.into())),
            }
        });
    }

    fn fetch_to_open(self: &Rc<Self>, node: &NodeSummary, copy: PathBuf) {
        let Some(drive) = self.state.borrow().drive_now() else { return };
        let file = Download {
            node_id: node.node_id.clone(),
            name: node.name.clone(),
            to: copy.clone(),
            bytes: node.size_bytes,
        };
        let this = self.for_now(&drive);
        self.transfers.add(Batch {
            doing: "Opening",
            files: vec![(file.name.clone(), file.bytes)],
            work: Box::new({
                let copy = copy.clone();
                move |meter| {
                    let plan = DownloadPlan { files: vec![file], folders: Vec::new() };
                    let outcome = transfers::run_download(&drive, &plan, meter);
                    // Without this it can be changed, but the changes go nowhere.
                    let _ = copies::protect(&copy);
                    outcome
                }
            }),
            then: Box::new(move |outcome, _| {
                let Some(this) = this() else { return };
                match outcome.problems.first() {
                    Some((name, error)) => this.ui.say(&format!("{name}: {}", plain(error))),
                    None if outcome.done == 1 => this.spawn(|this| async move { this.launch(copy).await }),
                    None => {}
                }
            }),
        });
    }

    async fn launch(self: Rc<Self>, copy: PathBuf) {
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(copy)));
        if let Err(error) = launcher.launch_future(Some(&self.ui.window)).await
            && !error.matches(gtk::DialogError::Dismissed)
        {
            self.ui.say("No app on this computer opens this kind of file. You can still download it.");
        }
    }

    async fn save(self: Rc<Self>) {
        let selected = self.chosen();
        let Some(drive) = self.state.borrow().drive_now() else { return };
        let library = self.state.borrow().library_now();
        let dialog = gtk::FileDialog::builder().title("Download").accept_label("Download").modal(true).build();
        if let Some(downloads) = glib::user_special_dir(glib::UserDirectory::Downloads) {
            dialog.set_initial_folder(Some(&gio::File::for_path(downloads)));
        }
        let window = Some(&self.ui.window);
        let (plan, shown) = match selected.as_slice() {
            [] => return,
            // The person sees the name and is asked before anything is replaced.
            [node] if !node.is_dir => {
                dialog.set_initial_name(Some(&transfers::safe_name(&node.name)));
                let Some(to) = dialog.save_future(window).await.ok().and_then(|file| file.path()) else { return };
                let (node_id, name, bytes) = (node.node_id.clone(), node.name.clone(), node.size_bytes);
                let file = Download { node_id, name, to: to.clone(), bytes };
                (DownloadPlan { files: vec![file], folders: Vec::new() }, to)
            }
            _ => {
                dialog.set_title("Download To");
                let into = dialog.select_folder_future(window).await.ok().and_then(|folder| folder.path());
                let Some(into) = into else { return };
                let ids: Vec<String> = selected.iter().map(|node| node.node_id.clone()).collect();
                work::run(move || {
                    let plan = plan_download(&library, &ids, &into);
                    let first = plan.folders.first().or(plan.files.first().map(|file| &file.to)).cloned();
                    (plan, first.unwrap_or(into))
                })
                .await
            }
        };
        let this = self.for_now(&drive);
        let only = only_one(plan.files.iter().map(|file| &file.name));
        self.transfers.add(Batch {
            doing: "Downloading",
            files: plan.files.iter().map(|file| (file.name.clone(), file.bytes)).collect(),
            work: Box::new(move |meter| transfers::run_download(&drive, &plan, meter)),
            then: Box::new(move |outcome, stopped| {
                let Some(this) = this() else { return };
                if stopped || !outcome.problems.is_empty() {
                    return this.tell(&outcome, stopped, "downloaded", None);
                }
                let window = this.ui.window.clone();
                this.ui.say_with(&said(outcome.done, "downloaded", only.as_deref()), "Show", move || {
                    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&shown)));
                    launcher.open_containing_folder(Some(&window), gio::Cancellable::NONE, |_| {});
                });
            }),
        });
    }

    /// How a batch went.
    fn tell(&self, outcome: &Outcome, stopped: bool, done: &str, only: Option<&str>) {
        match outcome.problems.first() {
            Some((name, error)) if outcome.problems.len() == 1 => {
                self.ui.say(&format!("{name}: {}", plain(error)));
            }
            Some((_, error)) => {
                let (failed, all) = (outcome.problems.len(), outcome.problems.len() + outcome.done);
                self.ui.say(&format!("{failed} of {all} were not {done}. {}", plain(error)));
            }
            None if stopped => self.ui.say(&format!("Stopped. {}", said(outcome.done, done, None))),
            None if outcome.replaced == 1 && outcome.done == 1 => {
                self.ui.say(&format!("{}. The one that was there is under Earlier Versions.", said(1, done, only)));
            }
            None if outcome.replaced > 0 => {
                let text = "of them replaced others, which are under Earlier Versions";
                self.ui.say(&format!("{}. {} {text}.", said(outcome.done, done, None), outcome.replaced));
            }
            None => self.ui.say(&said(outcome.done, done, only)),
        }
    }
}

/// "\"Plan.pdf\"", or a word for something that is gone.
fn called(node: &Option<NodeSummary>) -> String {
    node.as_ref().map_or("this".to_string(), |node| format!("\"{}\"", node.name))
}

/// Only for the list of devices, so it does not matter if it fails.
fn say_name(drive: &DriveClient) {
    let _ = drive.register_device(glib::host_name().to_string(), "Linux".to_string());
}

/// The device that has the original makes the small picture, so that no other has to fetch all of it.
fn small_picture(file: &Upload) -> Option<Vec<u8>> {
    const LARGEST: u64 = 50 * 1024 * 1024;
    let (kind, _) = gio::content_type_guess(Some(&file.name), None::<&[u8]>);
    if !kind.starts_with("image/") || kind.starts_with("image/svg") || file.bytes > LARGEST {
        return None;
    }
    preview_of(&decode(&std::fs::read(&file.from).ok()?, PREVIEW)?)
}

/// The name of a file that is on its own.
fn only_one<'a>(mut names: impl Iterator<Item = &'a String>) -> Option<String> {
    names.next().filter(|_| names.next().is_none()).cloned()
}

fn said(count: usize, done: &str, only: Option<&str>) -> String {
    match (count, only) {
        (0, _) => format!("Nothing was {done}"),
        (1, Some(name)) => format!("\"{name}\" {done}"),
        (1, None) => format!("1 item {done}"),
        _ => format!("{count} items {done}"),
    }
}

fn sort_name(sort: Sort) -> &'static str {
    match sort {
        Sort::Name => "name",
        Sort::Changed => "changed",
        Sort::Size => "size",
    }
}

fn name_problem(
    library: &Library,
    folder: Option<&str>,
    name: &str,
    except: Option<&str>,
) -> Option<&'static str> {
    if name.contains('/') {
        Some("A name can't have a / in it")
    } else if library.is_taken(folder, name, except) {
        Some("There is something with this name already")
    } else {
        None
    }
}
