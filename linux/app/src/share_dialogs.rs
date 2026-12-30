//! Making links: one that opens something, and one that lets others send files.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use adw::prelude::*;
use drive_desktop::{
    links::{self, end_of, LARGEST, LASTING},
    words::plain,
    DriveClient, NodeSummary,
};
use gtk::glib::{self, clone};

use crate::{
    form::{choice, chosen, copy_button, page_of, to_keep, Form},
    when::now,
};

/// A week is long enough for most, and does not stay open for ever.
const USUAL: usize = 1;

/// `made` runs when there is a new link.
pub fn share(parent: &impl IsA<gtk::Widget>, drive: Arc<DriveClient>, node: NodeSummary, made: impl Fn() + 'static) {
    let lasting = choice("Works for", LASTING.map(|one| one.1), USUAL);
    let password = adw::PasswordEntryRow::builder().title("Password (optional)").build();
    let what = if node.is_dir { "everything in it" } else { "it" };
    let form = Form::new(
        "Share a Link",
        &format!("Whoever has the link can open \"{}\" and save {what}, without an account.", node.name),
        "Make a Link",
        &[lasting.upcast_ref(), password.upcast_ref()],
    );
    let dialog = dialog_of(&form);
    form.button.connect_clicked(clone!(
        #[weak]
        form,
        #[weak]
        dialog,
        #[weak]
        lasting,
        #[weak]
        password,
        #[strong(rename_to = made)]
        Rc::new(made),
        move |_| {
            let (days, secret) = (LASTING[chosen(&lasting)].0, password.text().to_string());
            let has_password = !secret.is_empty();
            let (drive, node, made) = (drive.clone(), node.clone(), made.clone());
            form.ask(
                move || links::share(&drive, &node, days, &secret, now()).map_err(|error| plain(&error)),
                move |link: String| {
                    made();
                    let more = if has_password { " It asks for the password, so send that in another way." } else { "" };
                    let about = format!("You find it again under Shared, where you can also turn it off.{more}");
                    here_it_is(&dialog, &link, &about);
                },
            );
        }
    ));
    show(&dialog, parent, form, &lasting);
}

/// The same for a link that brings files into `folder`.
pub fn request(parent: &impl IsA<gtk::Widget>, drive: Arc<DriveClient>, folder: NodeSummary, made: impl Fn() + 'static) {
    let lasting = choice("Works for", LASTING.map(|one| one.1), USUAL);
    let most = adw::SpinRow::with_range(1.0, 10_000.0, 1.0);
    most.set_title("Most files");
    most.set_value(20.0);
    let largest = choice("Largest file", LARGEST.map(|one| one.1), 1);
    let form = Form::new(
        "Ask for Files",
        &format!(
            "Whoever has the link can send you files, without an account. They wait under Shared until you \
             collect them into \"{}\". Nobody can see what is in the folder.",
            folder.name
        ),
        "Make a Link",
        &[lasting.upcast_ref(), most.upcast_ref(), largest.upcast_ref()],
    );
    let dialog = dialog_of(&form);
    form.button.connect_clicked(clone!(
        #[weak]
        form,
        #[weak]
        dialog,
        #[weak]
        lasting,
        #[weak]
        most,
        #[weak]
        largest,
        #[strong(rename_to = made)]
        Rc::new(made),
        move |_| {
            most.update();
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let files = most.value() as u32;
            let (until, bytes) = (end_of(LASTING[chosen(&lasting)].0, now()), LARGEST[chosen(&largest)].0);
            let (drive, id, made) = (drive.clone(), folder.node_id.clone(), made.clone());
            form.ask(
                move || drive.create_file_request(id, bytes, files, until).map_err(|error| plain(&error)),
                move |request| {
                    made();
                    let about = "Send it to those who should send you files. You find it again under Shared, where you \
                                 can also turn it off.";
                    here_it_is(&dialog, &request.url, about);
                },
            );
        }
    ));
    show(&dialog, parent, form, &lasting);
}

fn dialog_of(form: &Form) -> adw::Dialog {
    let pages = gtk::Stack::builder()
        .vhomogeneous(false)
        .interpolate_size(true)
        .transition_type(gtk::StackTransitionType::Crossfade)
        .build();
    pages.add_child(&form.page);
    adw::Dialog::builder().title(form.page.title()).follows_content_size(true).child(&pages).build()
}

/// The dialog keeps the form, as nothing else does.
fn show(dialog: &adw::Dialog, parent: &impl IsA<gtk::Widget>, form: Rc<Form>, first: &adw::ComboRow) {
    let form = RefCell::new(Some(form));
    dialog.connect_closed(move |_| drop(form.take()));
    dialog.present(Some(parent));
    first.grab_focus();
}

/// Takes the place of the form.
fn here_it_is(dialog: &adw::Dialog, link: &str, about: &str) {
    let detail = gtk::Label::builder().label(about).wrap(true).justify(gtk::Justification::Center).build();
    let copy = copy_button("Copy the Link", {
        let link = link.to_string();
        move || link.clone()
    });
    copy.add_css_class("suggested-action");
    let done = gtk::Button::builder().label("Done").halign(gtk::Align::Center).css_classes(["flat"]).build();
    done.connect_clicked(clone!(
        #[weak]
        dialog,
        move |_| {
            dialog.close();
        }
    ));
    let column = gtk::Box::new(gtk::Orientation::Vertical, 12);
    column.append(&detail);
    let shown = to_keep(link);
    // Without words, it would break wherever there is a sign.
    shown.set_wrap_mode(gtk::pango::WrapMode::Char);
    column.append(&shown);
    column.append(&copy);
    column.append(&done);
    let page = adw::NavigationPage::builder().title("Your Link").child(&page_of(&adw::HeaderBar::new(), &column)).build();
    if let Some(pages) = dialog.child().and_downcast::<gtk::Stack>() {
        pages.add_child(&page);
        pages.set_visible_child(&page);
        copy.grab_focus();
    }
}
