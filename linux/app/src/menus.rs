use gtk::{gdk, gio, glib, prelude::*};

/// Shows a menu at a place in `from`, or at all of it. It belongs to `page` and not to a line or a tile,
/// which can go away while the menu is open. `back` gets the focus when it closes.
pub fn pop_up(
    page: &gtk::Widget,
    menu: &gio::Menu,
    from: &gtk::Widget,
    place: Option<(f64, f64)>,
    back: impl Fn() + 'static,
) {
    let popover = gtk::PopoverMenu::from_model(Some(menu));
    popover.set_parent(page);
    let (x, y, width, height) = match place {
        Some((x, y)) => (x, y, 1, 1),
        None => (0.0, 0.0, from.width(), from.height()),
    };
    #[allow(clippy::cast_possible_truncation)]
    let point = gtk::graphene::Point::new(x as f32, y as f32);
    let point = from.compute_point(page, &point).unwrap_or(point);
    #[allow(clippy::cast_possible_truncation)]
    let rectangle = gdk::Rectangle::new(point.x() as i32, point.y() as i32, width, height);
    popover.set_pointing_to(Some(&rectangle));
    if place.is_some() {
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);
    }
    popover.connect_closed(move |popover| {
        // Before any question that the chosen action asks, which gives it back here when it is answered.
        back();
        // Later, as the chosen action still needs the menu's place in the window.
        let popover = popover.clone();
        glib::idle_add_local_once(move || popover.unparent());
    });
    // It counts the lines between its parts a little later, and would be too short for its last one.
    glib::idle_add_local_once(move || popover.popup());
}
