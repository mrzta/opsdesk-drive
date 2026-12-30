# OpsDesk Drive for Android

Kotlin and Jetpack Compose for the screens, Rust for everything underneath. Encryption, sign-in and
the server connection are in `crates/drive-core` and `crates/drive-ffi`, the same as on Windows, and
nothing leaves the phone unencrypted.

## Build

Needs JDK 17 or newer, the Android SDK and NDK, Rust with the targets `aarch64-linux-android` and
`x86_64-linux-android`, and `cargo-ndk`. `.github/workflows/android.yml` names the versions.

```bash
bash android/core.sh                                      # the Rust core, and again after changing it
bash android/gradlew -p android :app:assembleGithubDebug  # or :app:installGithubDebug
```

There are two kinds. `github` looks for new versions of itself on GitHub. `play` does not, as Google
Play updates the app and does not let apps do so themselves.

A release is signed when `OPS_DESK_KEYSTORE`, `KEYSTORE_PASSWORD` and `KEY_ALIAS` are set. The
application id `com.opsdesk.drive` and the key have to stay the same, or it does not install as an
update.

## Test

`bash android/gradlew -p android :app:testGithubDebugUnitTest` runs on the PC, without a phone: the rules for
what counts as backed up, what "Free up space" may offer, and which names are free. GitHub does not run it yet.

`android/try-on-emulator.sh APP.apk` signs in on a running emulator and makes a folder. GitHub runs it
for each push. It needs a server on port 18080 with the account that the script names.
