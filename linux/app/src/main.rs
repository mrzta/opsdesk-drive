//! OpsDesk Drive for Ubuntu and other Linux desktops.
//!
//! `drive-desktop` has everything that is not a window, and `drive-ffi` everything about the server and
//! the encryption. Both wait, so they only ever run through [`work::run`], never on the main thread.

mod dialogs;
mod drive_page;
mod file_dialogs;
mod files_page;
mod form;
mod menus;
mod paths;
mod photos_page;
mod pictures;
mod preferences;
mod previews;
mod server_pages;
mod share_dialogs;
mod shared_page;
mod sign_in_pages;
mod style;
mod sync_folder;
mod tile;
mod transfer_bar;
mod trash_page;
mod viewer;
mod when;
mod window;
mod work;

use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

use adw::prelude::*;
use drive_desktop::sign_in::Invitation;
use gtk::{
    gio,
    glib::{self, clone},
};

pub use drive_desktop::{APP_ID, APP_NAME, VERSION};

fn main() -> glib::ExitCode {
    glib::set_application_name(APP_NAME);
    // Not `HANDLES_OPEN`: a `GFile` keeps only the place of a link, and may drop all that comes after it.
    let flags = gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    let app = adw::Application::builder().application_id(APP_ID).flags(flags).build();
    app.connect_startup(|app| {
        style::load();
        window::set_shortcuts(app);
    });
    let main: Rc<RefCell<Weak<window::Main>>> = Rc::default();
    app.connect_activate(clone!(
        #[strong]
        main,
        move |app| {
            let open = main.borrow().upgrade();
            match open {
                Some(open) => open.present(),
                None => drop(main.replace(Rc::downgrade(&window::open(app)))),
            }
        }
    ));
    // Also for a second start, which hands over what it was asked for and ends.
    app.connect_command_line(move |app, line| {
        app.activate();
        let arguments = line.arguments().into_iter().skip(1).filter_map(|argument| argument.into_string().ok());
        let link = arguments.into_iter().find(|argument| Invitation::is_link(argument));
        if let (Some(link), Some(main)) = (link, main.borrow().upgrade()) {
            main.open_invitation(&link);
        }
        glib::ExitCode::SUCCESS
    });
    app.run()
}
