//! Questions about one file: which of its earlier versions, and when a photo was taken.

use std::{
    cell::RefCell,
    rc::Rc,
    sync::Arc,
};

use adw::prelude::*;
use drive_desktop::{library::time_left, words::plain, DriveClient, FileVersion, NodeSummary};
use gtk::glib::{self, clone};

use crate::{
    form::{boxed_list, page_of},
    when, work,
};

/// Asks which earlier version to go back to.
pub async fn ask_version(
    parent: &impl IsA<gtk::Widget>,
    drive: Arc<DriveClient>,
    file: &NodeSummary,
) -> Option<FileVersion> {
    let (send, answer) = futures_channel::oneshot::channel();
    let send = Rc::new(RefCell::new(Some(send)));
    let spinner = gtk::Spinner::builder().spinning(true).width_request(32).height_request(32).build();
    spinner.set_halign(gtk::Align::Center);
    spinner.set_margin_top(48);
    spinner.set_margin_bottom(48);
    let nothing = adw::StatusPage::builder().icon_name("document-open-recent-symbolic").build();
    nothing.add_css_class("compact");
    let list = boxed_list();
    // As wide as it will be, before there is anything in it.
    let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).width_request(300).build();
    let about = gtk::Label::builder()
        .label(format!("Go back to how \"{}\" was. How it is now is kept too.", file.name))
        .wrap(true)
        .justify(gtk::Justification::Center)
        .build();
    column.append(&about);
    column.append(&list);
    let pages = gtk::Stack::builder().vhomogeneous(false).build();
    pages.add_named(&spinner, Some("loading"));
    pages.add_named(&nothing, Some("nothing"));
    pages.add_named(&column, Some("list"));
    let all = gtk::Box::new(gtk::Orientation::Vertical, 0);
    all.append(&pages);
    let dialog = adw::Dialog::builder()
        .title("Earlier Versions")
        .follows_content_size(true)
        .child(&page_of(&adw::HeaderBar::new(), &all))
        .build();

    let id = file.node_id.clone();
    glib::spawn_future_local(clone!(
        #[weak]
        dialog,
        #[strong]
        send,
        async move {
            match work::run(move || drive.list_versions(id)).await {
                Ok(versions) if versions.is_empty() => {
                    nothing.set_title("No Earlier Versions");
                    nothing.set_description(Some("When a file is replaced with a newer one, the one before shows up here."));
                    pages.set_visible_child_name("nothing");
                }
                Ok(versions) => {
                    for version in versions {
                        list.append(&version_row(&dialog, version, &send));
                    }
                    pages.set_visible_child_name("list");
                }
                Err(error) => {
                    nothing.set_title("Can't Show the Versions");
                    nothing.set_description(Some(&glib::markup_escape_text(&plain(&error))));
                    pages.set_visible_child_name("nothing");
                }
            }
        }
    ));
    // Closing without a choice ends the wait.
    dialog.connect_closed(move |_| drop(send.take()));
    dialog.present(Some(parent));
    answer.await.ok()
}

type Answer = Rc<RefCell<Option<futures_channel::oneshot::Sender<FileVersion>>>>;

fn version_row(dialog: &adw::Dialog, version: FileVersion, send: &Answer) -> adw::ActionRow {
    let moment = when::moment(version.created_at);
    let left = time_left(version.expires_at, when::now());
    let row = adw::ActionRow::builder()
        .title(sentence(&moment))
        .subtitle(format!("{} · {left}", glib::format_size(version.size_bytes)))
        .use_markup(false)
        .build();
    let back = gtk::Button::builder()
        .label("Restore")
        .tooltip_text(format!("Go back to how it was {moment}"))
        .valign(gtk::Align::Center)
        .build();
    back.connect_clicked(clone!(
        #[weak]
        dialog,
        #[strong]
        send,
        move |_| {
            if let Some(send) = send.take() {
                let _ = send.send(version.clone());
            }
            dialog.close();
        }
    ));
    row.add_suffix(&back);
    row
}

fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
}

/// Asks when photos were taken. The time is that of the clock where it was, in seconds since 1970, as
/// cameras write it.
pub async fn ask_date(parent: &impl IsA<gtk::Widget>, count: usize, before: Option<i64>) -> Option<i64> {
    let start = before.and_then(|at| glib::DateTime::from_unix_utc(at).ok());
    let start = start.or_else(|| glib::DateTime::now_local().ok())?;
    let calendar = gtk::Calendar::builder().css_classes(["card"]).build();
    calendar.select_day(&start);
    let part = |name: &str, most: f64, value: i32| {
        let part = gtk::SpinButton::with_range(0.0, most, 1.0);
        part.set_wrap(true);
        part.set_orientation(gtk::Orientation::Horizontal);
        part.set_width_chars(2);
        part.set_numeric(true);
        part.connect_output(|part| {
            part.set_text(&format!("{:02}", part.value_as_int()));
            glib::Propagation::Stop
        });
        part.set_value(value.into());
        part.update_property(&[gtk::accessible::Property::Label(name)]);
        part
    };
    let hour = part("Hour", 23.0, start.hour());
    let minute = part("Minute", 59.0, start.minute());
    let time = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    time.set_halign(gtk::Align::Center);
    time.append(&hour);
    time.append(&gtk::Label::new(Some(":")));
    time.append(&minute);
    let column = gtk::Box::new(gtk::Orientation::Vertical, 12);
    column.append(&calendar);
    column.append(&time);

    let dialog = if count == 1 {
        adw::AlertDialog::new(Some("When Was This Taken?"), None)
    } else {
        adw::AlertDialog::new(Some("When Were These Taken?"), Some("All of them get the same date."))
    };
    dialog.set_extra_child(Some(&column));
    dialog.add_responses(&[("cancel", "Cancel"), ("save", "Save")]);
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("save"));
    dialog.set_close_response("cancel");
    if dialog.choose_future(Some(parent)).await != "save" {
        return None;
    }
    hour.update();
    minute.update();
    let day = calendar.date();
    // Two of the same minute stay in their order.
    let (year, month, day, seconds) = (day.year(), day.month(), day.day_of_month(), start.seconds());
    let taken = glib::DateTime::from_utc(year, month, day, hour.value_as_int(), minute.value_as_int(), seconds);
    Some(taken.ok()?.to_unix())
}
