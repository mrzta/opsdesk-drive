use gtk::gdk;

/// Only what the desktop's own style does not have. Colours come from the desktop, so light, dark and
/// high contrast work by themselves.
const CSS: &str = "
.path-bar { background: alpha(currentColor, 0.07); border-radius: 9px; padding: 2px; }
.path-bar button { padding: 2px 8px; min-height: 26px; border-radius: 7px; font-weight: normal; }
.path-bar button.here { font-weight: bold; }
.files > listview > row { border-radius: 9px; }
.files > header > button { font-weight: bold; }
.files cell { padding-top: 6px; padding-bottom: 6px; }
.files, .files > listview, .trash { background: transparent; }
.files > listview { padding: 0 6px 12px 6px; }
.files > header { padding: 0 6px; }
.trash { padding: 6px; }
.trash > row { border-radius: 9px; padding: 6px; }
.dropping { background: alpha(@accent_bg_color, 0.12); box-shadow: inset 0 0 0 2px @accent_bg_color; border-radius: 12px; }
.starred { color: @yellow_5; }
.small-picture { border-radius: 4px; }
.photos { background: transparent; }
.photos > row { padding: 0; background: transparent; }
.photos > row:hover, .photos > row:active { background: transparent; }
.photos .month { padding: 21px 9px 3px 9px; }
.photos .days { padding: 6px 6px 3px 6px; }
.photos .day { padding: 0 3px; min-height: 34px; }
.photos .tiles { padding: 0 6px 3px 6px; }
.photos .memories { padding: 9px; }
.photos .day checkbutton { opacity: 0; }
.photos.selecting .day checkbutton, .photos .day:hover checkbutton, .photos .day checkbutton:focus-within { opacity: 1; }
.tile button { padding: 0; min-width: 0; min-height: 0; border-radius: 5px; background: alpha(currentColor, 0.06); }
.tile button:focus-visible { outline: 3px solid @accent_color; outline-offset: -3px; }
.tile button:hover picture { filter: brightness(1.07); }
.tile checkbutton { margin: 5px; opacity: 0; }
.tile:hover checkbutton, .selecting .tile checkbutton, .tile checkbutton:checked { opacity: 1; }
.tile checkbutton:not(:checked) check { background: rgba(0,0,0,0.28); box-shadow: inset 0 0 0 2px white; border-color: white; }
.tile.selected button { padding: 8px; background: alpha(@accent_bg_color, 0.35); }
.tile .sign { color: #f8e45c; margin: 6px; -gtk-icon-shadow: 0 1px 3px rgba(0,0,0,0.7); }
.tile .play { color: white; opacity: 1; -gtk-icon-shadow: 0 1px 5px rgba(0,0,0,0.8); }
.chips { padding: 6px 12px; }
.chip { border-radius: 99px; padding: 4px 14px; min-height: 24px; font-weight: normal; }
.years { padding: 0 3px; }
.years button { min-height: 22px; padding: 1px 6px; font-weight: normal; }
.albums { padding: 3px 12px 24px 12px; }
.albums .month { padding: 15px 3px 9px 3px; }
.albums .day { padding: 0 3px; }
.picture-card { padding: 0; min-width: 0; min-height: 0; border-radius: 12px; background: alpha(currentColor, 0.06); }
.on-picture { color: white; padding: 30px 12px 9px 12px; background: linear-gradient(to top, rgba(0,0,0,0.7), transparent); }
.viewer { background: #111; color: white; }
.viewer headerbar { background: transparent; box-shadow: none; color: white; }
.viewer .stage { background: #111; }
.viewer .play-button { min-width: 72px; min-height: 72px; -gtk-icon-size: 32px; }
.photo-details { padding: 12px; }
.photo-details > * { margin-bottom: 12px; }
.to-keep { font-size: 1.1em; padding: 18px; }
.link-line { padding: 12px 15px; }
.to-scan { border-radius: 12px; }
.trash-top { padding: 6px 12px 0 15px; }
.waiting { background: @accent_bg_color; color: @accent_fg_color; border-radius: 99px; padding: 1px 8px; font-weight: bold; }
.transfers { padding: 9px 12px; }
";

pub fn load() {
    let Some(display) = gdk::Display::default() else { return };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    // The app's own icon, when it runs without being installed.
    if cfg!(debug_assertions) {
        let icons = concat!(env!("CARGO_MANIFEST_DIR"), "/../data/icons");
        gtk::IconTheme::for_display(&display).add_search_path(icons);
    }
}
