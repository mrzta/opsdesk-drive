//! OpsDesk Drive for Ubuntu and other Linux desktops.
//!
//! `drive-desktop` has everything that is not a window, and `drive-ffi` everything about the server and
//! the encryption. Both wait, so they only ever run through [`work::run`], never on the main thread.

mod device_link;
mod dialogs;
mod drive_page;
mod file_dialogs;
mod files_page;
mod folder_dialogs;
mod folders_page;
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
#[cfg(unix)]
use drive_desktop::{
    only_one::{self, Only, Start},
    service,
    snap::{Snap, SYNC},
};
#[cfg(unix)]
use futures_channel::mpsc::{unbounded, UnboundedReceiver};
#[cfg(unix)]
use futures_util::StreamExt;
use gtk::{
    gio,
    glib::{self, clone},
};

pub use drive_desktop::{APP_ID, APP_NAME, VERSION};

/// With the guide and the source code. Only opened in the browser, never by the app itself.
const WEBSITE: &str = "https://github.com/mrzta/opsdesk-drive";

fn main() -> glib::ExitCode {
    #[cfg(unix)]
    if Snap::here().is_some() && std::env::args_os().nth(1).is_some_and(|word| word == SYNC) {
        eprintln!("could not start the program that syncs: {}", service::become_it());
        return glib::ExitCode::FAILURE;
    }
    glib::set_application_name(APP_NAME);
    // On X11, the desktop goes by this to find the icon.
    glib::set_prgname(Some(APP_ID));
    // Not `HANDLES_OPEN`: a `GFile` keeps only the place of a link, and may drop all that comes after it.
    let mut flags = gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    #[cfg(unix)]
    let further = match Snap::here().map(|_| first_in_snap()) {
        Some(None) => return glib::ExitCode::SUCCESS,
        first => first.flatten(),
    };
    #[cfg(not(unix))]
    let further = None::<()>;
    // Without a name on the desktop's bus.
    flags.set(gio::ApplicationFlags::NON_UNIQUE, further.is_some());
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
    #[cfg(unix)]
    if let Some((only, mut further)) = further {
        let main = main.clone();
        glib::spawn_future_local(async move {
            let _only = only;
            while let Some(start) = further.next().await {
                let Some(main) = main.borrow().upgrade() else { continue };
                main.present_for(start.token.as_deref());
                if let Some(link) = start.link {
                    main.open_invitation(&link);
                }
            }
        });
    }
    // Also for a second start, which hands over what it was asked for and ends.
    app.connect_command_line(move |app, line| {
        app.activate();
        let arguments = line.arguments().into_iter().filter_map(|argument| argument.into_string().ok());
        if let (Some(link), Some(main)) = (link_in(arguments), main.borrow().upgrade()) {
            main.open_invitation(&link);
        }
        glib::ExitCode::SUCCESS
    });
    app.run()
}

fn link_in(arguments: impl Iterator<Item = String>) -> Option<String> {
    arguments.skip(1).find(|argument| Invitation::is_link(argument))
}

/// `None` if the app is open already, and has got what this start was for. Otherwise, further starts come in
/// at the other end for as long as the first part is kept.
#[cfg(unix)]
fn first_in_snap() -> Option<(Option<Only>, UnboundedReceiver<Start>)> {
    let token = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"].into_iter().find_map(|name| std::env::var(name).ok());
    let now = Start { token, link: link_in(std::env::args_os().filter_map(|argument| argument.into_string().ok())) };
    let (tell, further) = unbounded();
    match only_one::start(&paths::places(), &now, move |start| drop(tell.unbounded_send(start))) {
        Ok(Only::HandedOver) => None,
        Ok(first) => Some((Some(first), further)),
        Err(error) => {
            eprintln!("a second start will open a second window: {error}");
            Some((None, further))
        }
    }
}
