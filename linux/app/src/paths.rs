use drive_desktop::places::Places;

/// Where the desktop wants an app's files, such as `~/.config/opsdesk-drive`.
#[cfg(unix)]
pub fn places() -> Places {
    Places::of_this_person().expect("a person has a home")
}

#[cfg(not(unix))]
pub fn places() -> Places {
    use gtk::glib;

    const NAME: &str = "opsdesk-drive";
    Places {
        config: glib::user_config_dir().join(NAME),
        data: glib::user_data_dir().join(NAME),
        cache: glib::user_cache_dir().join(NAME),
        runtime: glib::user_runtime_dir().join(NAME),
        home: glib::home_dir(),
    }
}
