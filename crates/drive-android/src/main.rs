fn main() {
    drive_android::run();
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    slint::android::init(app);
    drive_android::run();
}

