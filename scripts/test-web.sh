#!/usr/bin/env bash
# Tries the page that opens a drive in the browser, in Chromium, Firefox and WebKit, against a real server.
#
# usage: scripts/test-web.sh [BROWSER...]
# needs: Docker, and a built server: SERVER_BIN (default: target/debug/drive-server)
set -euo pipefail
cd "$(dirname "$0")/.."
server="$(realpath "${SERVER_BIN:-target/debug/drive-server}")"
[ "$#" -gt 0 ] || set -- chromium firefox webkit
version=1.66.1
d="${DOCKER:-docker}"
work="$(mktemp -d)"
stop() { $d rm -fv test-web-db test-web-1 test-web-2 test-web-3 > /dev/null 2>&1 || true; rm -rf "$work"; }
trap stop EXIT
stop; mkdir -p "$work"
cp scripts/test-web.mjs "$work/"
$d run -d --name test-web-db -p 127.0.0.1:55439:5432 -e POSTGRES_PASSWORD=test postgres:19-alpine > /dev/null
for _ in $(seq 60); do $d exec test-web-db psql -h 127.0.0.1 -U postgres -qc 'SELECT 1' > /dev/null 2>&1 && break; sleep 0.5; done
at=0
pids=()
for browser in "$@"; do
  at=$((at + 1))
  $d exec test-web-db psql -U postgres -qc "CREATE DATABASE web$at"
  # A server and a folder of its own for each, so that they run side by side.
  export DATABASE_URL="postgres://postgres:test@127.0.0.1:55439/web$at" DATA_DIR="$work/data$at" API_TOKEN=only-for-this-test
  export BIND_ADDR="127.0.0.1:$((18500 + at))" WEB_INTERFACE=on
  code="$("$server" new-admin-login 2> /dev/null | tail -n 1)"
  "$server" > "$work/server$at.log" 2>&1 &
  pids+=($!)
  for _ in $(seq 50); do curl -fs "http://$BIND_ADDR/healthz" > /dev/null && break; sleep 0.2; done
  $d run --rm --name "test-web-$at" --network host --ipc host -e CODE="$code" -v "$work/test-web.mjs:/work/test-web.mjs:ro" -w /work \
    "mcr.microsoft.com/playwright:v$version-noble" \
    sh -c "npm install --silent --no-save playwright@$version > /dev/null 2>&1; node test-web.mjs http://$BIND_ADDR \"\$CODE\" $browser" > "$work/$browser.txt" 2>&1 &
  echo "$!" > "$work/$browser.pid"
done
bad=0
for browser in "$@"; do
  wait "$(cat "$work/$browser.pid")" || bad=1
  echo "== $browser"
  cat "$work/$browser.txt"
done
kill "${pids[@]}" 2> /dev/null || true
exit "$bad"
