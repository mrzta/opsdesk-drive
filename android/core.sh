#!/bin/bash
# Builds the Rust core for the app and the Kotlin code that calls it. Run it before Gradle, and again
# after changing crates/drive-core or crates/drive-ffi. Needs cargo-ndk and ANDROID_NDK_HOME.
set -euo pipefail
cd "$(dirname "$0")/.."
main=android/app/src/main
target=${CARGO_TARGET_DIR:-target}
rm -rf "$main/jniLibs" "$main/kotlin-ffi"

# Devices with 16 KB memory pages need this alignment.
RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384" cargo ndk --platform 26 -t arm64-v8a -t x86_64 \
  -o "$main/jniLibs" build --release --locked -p drive-ffi --lib

cargo build --locked -p drive-ffi
for library in "$target"/debug/{libdrive_ffi.so,libdrive_ffi.dylib,drive_ffi.dll}; do
  [ -f "$library" ] && break
done
cargo run --locked -p drive-ffi --bin uniffi-bindgen -- generate --library "$library" \
  --language kotlin --no-format --out-dir "$main/kotlin-ffi"
# Errors in Kotlin already have a "message", so the core's own needs another name.
sed -i 's/`message`/`detail`/g' "$main/kotlin-ffi/com/opsdesk/drive/ffi/drive_ffi.kt"
