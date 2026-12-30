//! Times in words, as people here would say them.

use gtk::glib;

pub fn now() -> i64 {
    glib::DateTime::now_utc().map_or(0, |now| now.to_unix())
}

fn text(date: &glib::DateTime, format: &str) -> String {
    date.format(format).map(Into::into).unwrap_or_default()
}

/// How many midnights ago that was. Below zero for a day to come.
fn days_ago(then: &glib::DateTime, now: &glib::DateTime) -> i64 {
    let day = |date: &glib::DateTime| (date.to_unix() + date.utc_offset().as_seconds()).div_euclid(86_400);
    day(now) - day(then)
}

fn here(unix: i64) -> Option<(glib::DateTime, glib::DateTime)> {
    Some((glib::DateTime::from_unix_local(unix).ok()?, glib::DateTime::now_local().ok()?))
}

/// "14:32", "Yesterday", "3 Dec" or "3 Dec 2025", for a list.
pub fn short(unix: i64) -> String {
    let Some((then, now)) = here(unix) else { return String::new() };
    match days_ago(&then, &now) {
        0 => text(&then, "%H:%M"),
        1 => "Yesterday".to_string(),
        _ if then.year() == now.year() => text(&then, "%-d %b"),
        _ => text(&then, "%-d %b %Y"),
    }
}

/// "3 December" or "3 December 2025".
pub fn day(unix: i64) -> String {
    let Some((then, now)) = here(unix) else { return String::new() };
    text(&then, if then.year() == now.year() { "%-d %B" } else { "%-d %B %Y" })
}

/// "today at 14:32", "yesterday at 14:32" or "3 December at 14:32".
pub fn moment(unix: i64) -> String {
    let Some((then, now)) = here(unix) else { return String::new() };
    let time = text(&then, "%H:%M");
    match days_ago(&then, &now) {
        0 => format!("today at {time}"),
        1 => format!("yesterday at {time}"),
        _ => format!("{} at {time}", day(unix)),
    }
}
