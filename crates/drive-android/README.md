# drive-android

The app uses Slint for all screens and `android-activity` for the Android entry point. Rust calls `drive-ffi`
for authentication, browsing, encryption, uploads and downloads. The Java bridge
`java/com/opsdesk/drive/OpsDeskDriveBridge.java` provides the system file picker, a file
view/share intent, and Android Keystore encryption for the saved session token and KEK.
The Android Storage Access Framework provider in `OpsDeskDocumentsProvider` exposes the encrypted
drive through the system Files app.
`java/com/opsdesk/drive/ShareReceiverActivity.java` safely stages files received from other apps.

## Desktop quick check

```bash
cargo run -p drive-android
```

## Android build

Install the Android SDK/NDK and Rust target, then use `cargo-apk2`:

```bash
rustup target add aarch64-linux-android
cargo install cargo-apk2
cargo apk2 build -p drive-android --target aarch64-linux-android --release
```

The crate metadata and Android manifest are sufficient for an APK build; no Gradle project is needed.
Before building, ensure the Java sources and `res/xml/file_paths.xml` are included by your APK tool.
