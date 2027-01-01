//! Questions and small windows.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use adw::prelude::*;
use drive_desktop::library::Library;
use gtk::glib::{self, clone};

use crate::{APP_ID, APP_NAME, WEBSITE};

/// Whether the person is sure about something that cannot be taken back.
pub async fn confirm(parent: &impl IsA<gtk::Widget>, title: &str, text: &str, go: &str) -> bool {
    confirm_with(parent, title, text, go, None::<&gtk::Widget>).await
}

/// [`confirm`] with something to choose below the text.
pub async fn confirm_with(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    text: &str,
    go: &str,
    choice: Option<&impl IsA<gtk::Widget>>,
) -> bool {
    let dialog = adw::AlertDialog::new(Some(title), Some(text));
    dialog.set_extra_child(choice);
    dialog.add_responses(&[("cancel", "Cancel"), ("go", go)]);
    dialog.set_response_appearance("go", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.choose_future(Some(parent)).await == "go"
}

/// For what is too long to pass by at the bottom of the window.
pub fn tell(parent: &impl IsA<gtk::Widget>, title: &str, text: &str) {
    let dialog = adw::AlertDialog::new(Some(title), Some(text));
    dialog.add_response("close", "Close");
    dialog.present(Some(parent));
}

/// Asks for a name. `problem` says what is wrong with one, if anything.
pub async fn ask_name(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    before: &str,
    go: &str,
    problem: impl Fn(&str) -> Option<&'static str> + 'static,
) -> Option<String> {
    let entry = adw::EntryRow::builder().title("Name").text(before).activates_default(true).build();
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");
    list.append(&entry);
    let note = gtk::Label::builder().xalign(0.0).wrap(true).build();
    note.add_css_class("error");
    note.add_css_class("caption");
    let hint = gtk::Revealer::builder().child(&note).build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.append(&list);
    content.append(&hint);

    let dialog = adw::AlertDialog::new(Some(title), None);
    dialog.set_extra_child(Some(&content));
    dialog.add_responses(&[("cancel", "Cancel"), ("go", go)]);
    dialog.set_response_appearance("go", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("go"));
    dialog.set_close_response("cancel");

    let before = before.to_string();
    let check = clone!(
        #[weak]
        dialog,
        #[weak]
        note,
        #[weak]
        hint,
        move |entry: &adw::EntryRow| {
            let name = entry.text();
            let name = name.trim();
            let wrong = if name.is_empty() || name == before { None } else { problem(name) };
            if let Some(wrong) = wrong {
                note.set_text(wrong);
            }
            hint.set_reveal_child(wrong.is_some());
            dialog.set_response_enabled("go", !name.is_empty() && name != before && wrong.is_none());
        }
    );
    check(&entry);
    entry.connect_changed(check);

    // The part before the ending is what people change.
    let text = entry.text();
    let stem = match text.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.chars().count(),
        _ => text.chars().count(),
    };
    dialog.set_focus(Some(&entry));
    let focus = gtk::EventControllerFocus::new();
    let first = Cell::new(true);
    focus.connect_enter(clone!(
        #[weak]
        entry,
        move |_| {
            if first.replace(false) {
                // Later, as an entry marks everything when somebody gets to it.
                glib::idle_add_local_once(move || entry.select_region(0, i32::try_from(stem).unwrap_or(-1)));
            }
        }
    ));
    entry.add_controller(focus);

    let chosen = dialog.choose_future(Some(parent)).await;
    (chosen == "go").then(|| entry.text().trim().to_string())
}

/// Asks for a folder to move `moving` to. `Some(None)` is the top of the drive.
pub async fn ask_folder(
    parent: &impl IsA<gtk::Widget>,
    library: Arc<Library>,
    moving: Vec<String>,
    from: Option<String>,
    // What the top is called.
    top: String,
) -> Option<Option<String>> {
    let (send, answer) = futures_channel::oneshot::channel();
    let send = Rc::new(RefCell::new(Some(send)));

    let back = gtk::Button::from_icon_name("go-previous-symbolic");
    back.set_tooltip_text(Some("Back"));
    let title = adw::WindowTitle::new("Move To", "");
    let cancel = gtk::Button::with_label("Cancel");
    let go = gtk::Button::with_label("Move Here");
    go.add_css_class("suggested-action");
    let header = adw::HeaderBar::builder()
        .title_widget(&title)
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_start(&back);
    header.pack_end(&go);

    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");
    list.set_valign(gtk::Align::Start);
    let clamp = adw::Clamp::builder().child(&list).maximum_size(500).build();
    for set in [gtk::Widget::set_margin_top, gtk::Widget::set_margin_bottom] {
        set(clamp.upcast_ref(), 18);
    }
    for set in [gtk::Widget::set_margin_start, gtk::Widget::set_margin_end] {
        set(clamp.upcast_ref(), 12);
    }
    let scroll = gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).build();
    let empty = adw::StatusPage::builder()
        .icon_name("folder-symbolic")
        .title("No Folders Here")
        .description("Choose Move Here, or go back.")
        .build();
    empty.add_css_class("compact");
    let pages = gtk::Stack::new();
    pages.add_named(&scroll, Some("list"));
    pages.add_named(&empty, Some("empty"));
    let view = adw::ToolbarView::builder().content(&pages).build();
    view.add_top_bar(&header);
    let dialog = adw::Dialog::builder()
        .title("Move")
        .content_width(420)
        .content_height(460)
        .child(&view)
        .build();

    let at: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(from));
    let shown: Rc<RefCell<Vec<String>>> = Rc::default();
    let show: Rc<dyn Fn()> = Rc::new(clone!(
        #[weak]
        list,
        #[weak]
        pages,
        #[weak]
        back,
        #[weak]
        title,
        #[weak]
        go,
        #[strong]
        at,
        #[strong]
        shown,
        #[strong]
        library,
        #[strong]
        moving,
        move || {
            let at = at.borrow();
            let mut folders = library.folders_for(&moving, at.as_deref());
            folders.sort_by_cached_key(|folder| glib::FilenameCollationKey::from(&folder.name));
            list.remove_all();
            for folder in &folders {
                let row = adw::ActionRow::builder()
                    .title(&folder.name)
                    .activatable(true)
                    .use_markup(false)
                    .build();
                row.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
                row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                list.append(&row);
            }
            *shown.borrow_mut() = folders.iter().map(|folder| folder.node_id.clone()).collect();
            pages.set_visible_child_name(if folders.is_empty() { "empty" } else { "list" });
            back.set_sensitive(at.is_some());
            let name = at.as_deref().and_then(|id| library.get(id)).map_or(top.as_str(), |node| &node.name);
            title.set_subtitle(name);
            go.set_sensitive(library.can_move(&moving, at.as_deref()));
        }
    ));
    show();

    list.connect_row_activated(clone!(
        #[strong]
        at,
        #[strong]
        shown,
        #[strong]
        show,
        move |_, row| {
            let chosen = usize::try_from(row.index()).ok().and_then(|row| shown.borrow().get(row).cloned());
            if let Some(chosen) = chosen {
                at.replace(Some(chosen));
                show();
            }
        }
    ));
    back.connect_clicked(clone!(
        #[strong]
        at,
        #[strong]
        library,
        #[strong]
        show,
        move |_| {
            let way = library.path(at.borrow().as_deref());
            let above = way.iter().rev().nth(1).map(|folder| folder.node_id.clone());
            at.replace(above);
            show();
        }
    ));
    cancel.connect_clicked(clone!(
        #[weak]
        dialog,
        move |_| {
            dialog.close();
        }
    ));
    go.connect_clicked(clone!(
        #[weak]
        dialog,
        #[strong]
        send,
        #[strong]
        at,
        move |_| {
            if let Some(send) = send.take() {
                let _ = send.send(at.borrow().clone());
            }
            dialog.close();
        }
    ));
    // Closing without a choice ends the wait.
    dialog.connect_closed(move |_| drop(send.take()));
    dialog.present(Some(parent));
    answer.await.ok()
}

/// Asks for an album to put photos into: one that is there, or a new one.
pub async fn ask_album(parent: &impl IsA<gtk::Widget>, albums: Vec<(String, usize)>) -> Option<String> {
    let (send, answer) = futures_channel::oneshot::channel();
    let send = Rc::new(RefCell::new(Some(send)));
    let header = adw::HeaderBar::builder().title_widget(&adw::WindowTitle::new("Add to Album", "")).build();

    let new = adw::EntryRow::builder().title("New album").show_apply_button(true).build();
    let first = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    first.append(&new);
    let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(18).build();
    column.append(&first);
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    for (name, count) in &albums {
        let row = adw::ActionRow::builder()
            .title(name)
            .subtitle(crate::photos_page::photos(*count))
            .activatable(true)
            .use_markup(false)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("folder-pictures-symbolic"));
        list.append(&row);
    }
    if !albums.is_empty() {
        column.append(&list);
    }
    let clamp = adw::Clamp::builder().child(&column).maximum_size(500).build();
    clamp.set_margin_top(12);
    clamp.set_margin_bottom(18);
    clamp.set_margin_start(12);
    clamp.set_margin_end(12);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&clamp)
        .build();
    let view = adw::ToolbarView::builder().content(&scroll).build();
    view.add_top_bar(&header);
    let dialog = adw::Dialog::builder().title("Add to Album").content_width(400).child(&view).build();
    dialog.set_focus(Some(&new));

    let choose: Rc<dyn Fn(&str)> = Rc::new(clone!(
        #[weak]
        dialog,
        #[strong]
        send,
        move |name: &str| {
            let name = name.trim();
            if name.is_empty() {
                return;
            }
            if let Some(send) = send.take() {
                let _ = send.send(name.to_string());
            }
            dialog.close();
        }
    ));
    let add = choose.clone();
    new.connect_apply(move |entry| add(&entry.text()));
    list.connect_row_activated(move |_, row| {
        if let Some((name, _)) = usize::try_from(row.index()).ok().and_then(|at| albums.get(at)) {
            choose(name);
        }
    });
    // Closing without a choice ends the wait.
    dialog.connect_closed(move |_| drop(send.take()));
    dialog.present(Some(parent));
    answer.await.ok()
}

pub fn about(parent: &impl IsA<gtk::Widget>) {
    let about = adw::AboutDialog::builder()
        .application_name(APP_NAME)
        .application_icon(APP_ID)
        .developer_name("OpsDesk")
        .version(crate::VERSION)
        .comments(
            "Your own encrypted cloud. Everything is encrypted on this computer before it is sent. The app \
             connects to your own server and to nothing else.",
        )
        .website(WEBSITE)
        .issue_url(format!("{WEBSITE}/issues"))
        .copyright("© 2026 OpsDesk")
        .license_type(gtk::License::Agpl30Only)
        .build();
    about.add_legal_section(
        "GTK, GLib, Pango, GdkPixbuf and libadwaita",
        Some("© The GNOME Project and others. Used as shared libraries of the system."),
        gtk::License::Lgpl21,
        None,
    );
    about.add_legal_section(
        "gtk-rs, libadwaita-rs and oo7",
        Some("© Their contributors"),
        gtk::License::MitX11,
        None,
    );
    about.present(Some(parent));
}

pub fn shortcuts(parent: &impl IsA<gtk::Window>) {
    let section = gtk::ShortcutsSection::builder().visible(true).section_name("all").max_height(12).build();
    let groups: [(&str, &[(&str, &str)]); 4] = [
        (
            "Files",
            &[
                ("Upload files", "<Control>u"),
                ("New folder", "<Shift><Control>n"),
                ("Open", "Return"),
                ("Download", "<Control>s"),
                ("Rename", "F2"),
                ("Move to Trash", "Delete"),
                ("Select all", "<Control>a"),
            ],
        ),
        (
            "Going around",
            &[
                ("Search", "<Control>f"),
                ("Back", "<Alt>Left"),
                ("To the folder above", "<Alt>Up"),
                ("Files", "<Alt>1"),
                ("Photos", "<Alt>2"),
                ("Starred", "<Alt>3"),
                ("Shared", "<Alt>4"),
                ("Trash", "<Alt>5"),
                ("Shared folders", "<Alt>6"),
            ],
        ),
        (
            "Photos",
            &[
                ("Select or deselect", "space"),
                ("Larger or smaller", "<Control>plus"),
                ("Next photo", "Right"),
                ("Zoom in", "plus"),
                ("Details", "i"),
                ("Full screen", "F11"),
            ],
        ),
        (
            "The app",
            &[
                ("Refresh", "F5"),
                ("Preferences", "<Control>comma"),
                ("Menu for what is selected", "<Shift>F10"),
                ("Keyboard shortcuts", "<Control>question"),
                ("Close", "<Control>q"),
            ],
        ),
    ];
    for (title, all) in groups {
        let group = gtk::ShortcutsGroup::builder().title(title).build();
        for (title, keys) in all {
            let shortcut = gtk::ShortcutsShortcut::builder().title(*title).accelerator(*keys).build();
            group.add_shortcut(&shortcut);
        }
        section.add_group(&group);
    }
    let window = gtk::ShortcutsWindow::builder().transient_for(parent).modal(true).build();
    window.add_section(&section);
    window.present();
}
