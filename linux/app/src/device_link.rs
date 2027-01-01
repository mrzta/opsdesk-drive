//! Signing in a device with a QR code. This computer only ever shows one, as it is the phone that scans.

use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use drive_desktop::{
    session::Session,
    sign_in::{self, ends_link, may_pass, plain_link},
    words::plain,
};
use drive_ffi::{device_link::NewDeviceLink, DriveClient, DriveError};
use gtk::glib;

use crate::{pictures, work};

const ASK_EVERY: Duration = Duration::from_secs(2);
/// The list of devices is on screen by then.
const MAYBE_IN: &str = "The device may be signed in already. If you do not want it, sign it out here.";

/// The code or the digits, in the middle of a dialog.
struct Shown {
    dialog: adw::AlertDialog,
    inside: gtk::Box,
    is_open: Rc<Cell<bool>>,
}

impl Shown {
    fn new(title: &str, text: &str) -> Self {
        let inside = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
        let dialog = adw::AlertDialog::builder().heading(title).body(text).extra_child(&inside).build();
        dialog.add_response("cancel", "Cancel");
        dialog.set_close_response("cancel");
        let is_open = Rc::new(Cell::new(true));
        let open = is_open.clone();
        dialog.connect_closed(move |_| open.set(false));
        Self { dialog, inside, is_open }
    }

    fn code(&self, text: &str) {
        match pictures::to_scan(text, "QR code for signing in a device") {
            Some(code) => self.inside.append(&code),
            None => self.problem("The code cannot be drawn."),
        }
    }

    fn digits(&self, about: &str, digits: &str) {
        let about = gtk::Label::builder().label(about).wrap(true).justify(gtk::Justification::Center).build();
        let digits = gtk::Label::builder().label(digits).css_classes(["title-1", "numeric"]).build();
        self.inside.append(&about);
        self.inside.append(&digits);
    }

    fn clear(&self) {
        while let Some(child) = self.inside.first_child() {
            self.inside.remove(&child);
        }
    }

    fn problem(&self, why: &str) {
        self.clear();
        self.dialog.set_body(why);
        self.dialog.set_response_label("cancel", "Close");
    }
}

/// This computer is new. Calls `then` once a device that is signed in has said yes.
pub fn wait(
    parent: &impl IsA<gtk::Widget>,
    server: String,
    waiting: Arc<NewDeviceLink>,
    then: impl FnOnce(Session) + 'static,
) {
    let shown = Shown::new(
        "Sign In With Your Phone",
        "On a phone that is signed in, open OpsDesk Drive, choose Devices and then Add a Computer. Hold it up to this code.",
    );
    if let Some(offer) = waiting.shown() {
        shown.code(&offer.text);
    }
    shown.digits("Your phone has to show the same digits:", &waiting.digits());
    shown.dialog.present(Some(parent));
    let parent = parent.clone().upcast::<gtk::Widget>();
    let end = end_of(waiting.good_for_seconds());
    glib::spawn_future_local(async move {
        while shown.is_open.get() {
            glib::timeout_future(ASK_EVERY).await;
            let asked = waiting.clone();
            let server = server.clone();
            match work::run(move || sign_in::collect_with_code(&server, &asked, end)).await {
                Ok(Some(session)) => {
                    let wanted = shown.is_open.get();
                    shown.dialog.force_close();
                    if wanted && is_mine(&parent, &session).await {
                        return then(session);
                    }
                    return work::run(move || waiting.turn_down()).await;
                }
                Ok(None) => {}
                Err(why) => return shown.problem(&why),
            }
        }
    });
}

fn end_of(good_for_seconds: u32) -> Instant {
    Instant::now() + Duration::from_secs(good_for_seconds.into())
}

/// Whoever has the code could be somebody else, who wants this computer to store its files in an account of theirs.
async fn is_mine(parent: &gtk::Widget, session: &Session) -> bool {
    let name = if session.username.is_empty() { "No username" } else { &session.username };
    let question = Shown::new(
        "Is This Your Account?",
        &format!("{name}\non {}\n\nWhatever you store on this computer goes into it.", drive_ffi::trust::shown_address(session.server.clone())),
    );
    question.dialog.set_response_label("cancel", "No");
    question.dialog.add_response("yes", "Yes, Sign In");
    question.dialog.clone().choose_future(Some(parent)).await == "yes"
}

/// This computer is signed in and lets a new device in. Calls `then` with what to say once it did, or may have.
pub fn let_in(
    parent: &impl IsA<gtk::Widget>,
    drive: Arc<DriveClient>,
    username: String,
    then: impl FnOnce(&str) + 'static,
) {
    let shown = Shown::new(
        "Add a Device",
        "Install OpsDesk Drive on the new phone and open it. There, choose Scan a code instead, and hold it up to \
         this. A new computer shows a code itself: choose Sign In With Your Phone there.",
    );
    shown.dialog.present(Some(parent));
    let parent = parent.clone().upcast::<gtk::Widget>();
    glib::spawn_future_local(async move {
        let asking = drive.clone();
        let (code, end) = match work::run(move || asking.offer_device_link()).await {
            Ok(offer) => {
                shown.code(&offer.text);
                (offer.code, end_of(offer.good_for_seconds))
            }
            Err(error) => return shown.problem(&plain_link(&error)),
        };
        let digits = loop {
            glib::timeout_future(ASK_EVERY).await;
            if !shown.is_open.get() {
                // It runs out by itself too.
                let _ = refuse(drive, code).await;
                return;
            }
            let (asking, of) = (drive.clone(), code.clone());
            match work::run(move || asking.device_link_digits(of)).await {
                Ok(Some(digits)) => break digits,
                Ok(None) => {}
                Err(error) if may_pass(&error) && Instant::now() < end => {}
                Err(error) => return shown.problem(&plain_link(&error)),
            }
        };
        shown.is_open.set(false);
        shown.dialog.force_close();

        let (mut problem, mut unanswered) = (None, false);
        loop {
            let question = Shown::new(
                "Let This Device In?",
                "Only say yes if it is in front of you. It then sees all of your files. You can sign it out at any time.",
            );
            question.digits("The new device has to show the same digits:", &digits);
            let password = adw::PasswordEntryRow::builder().title("Your password").build();
            let group = adw::PreferencesGroup::new();
            group.add(&password);
            question.inside.append(&group);
            if let Some(problem) = problem.take() {
                question.inside.append(&gtk::Label::builder().label(problem).wrap(true).css_classes(["error"]).build());
            }
            question.dialog.set_response_label("cancel", "No");
            question.dialog.add_response("yes", "Yes, Let It In");
            question.dialog.set_response_enabled("yes", false);
            let dialog = question.dialog.downgrade();
            password.connect_changed(move |password| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.set_response_enabled("yes", !password.text().is_empty());
                }
            });
            if question.dialog.clone().choose_future(Some(&parent)).await != "yes" {
                // A yes that got no answer may have let the device in, unless it is taken back in time.
                if refuse(drive, code).await.is_err() && unanswered {
                    then(MAYBE_IN);
                }
                return;
            }
            // The server checks it, as whoever gets in sees everything.
            let password = password.text().to_string();
            let (asking, of, same, name) = (drive.clone(), code.clone(), digits.clone(), username.clone());
            match work::run(move || asking.approve_device_link(of, same, name, password)).await {
                Ok(()) => return then("The new device is signed in"),
                Err(error) if ends_link(&error) && unanswered => return then(MAYBE_IN),
                Err(error) if ends_link(&error) => {
                    let over = Shown::new("Add a Device", "");
                    over.problem(&plain_link(&error));
                    return over.dialog.present(Some(&parent));
                }
                Err(error) => {
                    unanswered |= may_pass(&error);
                    problem = Some(plain(&error));
                }
            }
        }
    });
}

async fn refuse(drive: Arc<DriveClient>, code: String) -> Result<(), DriveError> {
    work::run(move || drive.refuse_device_link(code)).await
}
