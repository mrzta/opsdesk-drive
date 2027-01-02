#!/usr/bin/env bash
# Makes the encryption for the page in the browser from crates/drive-web: two files in crates/drive-server/static,
# which are kept in git. Run it after each change in drive-core or drive-web. It builds in a container of a fixed
# version, so that the files are the same wherever they are made. GitHub makes them anew and compares.
#
# usage: scripts/build-web.sh
# needs: Docker. DOCKER says how to call it, and CACHE names a volume that keeps what was downloaded.
set -euo pipefail
cd "$(dirname "$0")/.."
rust="rust:1.101.0-slim-trixie@sha256:80ef3a39857119e38e07dec5b547e64e0834a0454a94786fd3b4addf82d18f97"
# The same as the library in Cargo.lock, or the two do not understand each other.
bindgen="$(grep -A1 '^name = "wasm-bindgen"' Cargo.lock | sed -n 's/^version = "\([0-9.]*\)".*/\1/p')"
out="$PWD/crates/drive-server/static"
# The command is for the shell in there, not for this one.
# shellcheck disable=SC2016,SC2086
MSYS_NO_PATHCONV=1 ${DOCKER:-docker} run --rm ${DOCKER_OPTIONS:-} -v "$PWD:/drive:ro" -v "$out:/out" \
  -v "${CACHE:-opsdesk-build-web}:/cache" -e BINDGEN="$bindgen" -e OWNER="$(id -u):$(id -g)" "$rust" bash -euc '
  export CARGO_TARGET_DIR=/cache/target CARGO_INSTALL_ROOT=/cache/tools
  export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=/usr/local/cargo=/cargo"
  if ! command -v gcc > /dev/null; then
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends gcc libc6-dev > /dev/null 2>&1
  fi
  rustup target add wasm32-unknown-unknown 2> /dev/null
  cargo install --quiet --locked wasm-bindgen-cli --version "$BINDGEN"
  cd /drive
  cargo build --quiet --locked --profile web --target wasm32-unknown-unknown -p drive-web
  /cache/tools/bin/wasm-bindgen --target no-modules --no-typescript --out-dir /tmp/out --out-name drive-core \
    /cache/target/wasm32-unknown-unknown/web/drive_web.wasm
  cp /tmp/out/drive-core_bg.wasm /out/drive-core.wasm
  cp /tmp/out/drive-core.js /out/drive-core.js
  chown "$OWNER" /out/drive-core.wasm /out/drive-core.js
'
sha256sum "$out/drive-core.wasm" "$out/drive-core.js"
