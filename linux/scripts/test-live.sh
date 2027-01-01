#!/usr/bin/env bash
# Starts a new OpsDesk Drive server with an empty database on this computer, and either runs the tests of
# the Linux app against it or, with "keep", leaves it running to try the app by hand.
#
# usage: scripts/test-live.sh [keep]
# needs: PostgreSQL's programs (PG_BIN, or in the PATH), Node 20 or newer, and cargo
set -euo pipefail
cd "$(dirname "$0")/.."

PG_BIN="${PG_BIN:-$(dirname "$(command -v postgres || ls -d /usr/lib/postgresql/*/bin/postgres | tail -1)")}"
PG_PORT="${PG_PORT:-55439}"
PORT="${PORT:-18439}"
TOP="${WORK:-$(mktemp -d)}"
if command -v cygpath >/dev/null; then TOP="$(cygpath -m "$TOP")"; fi
WORK="$TOP"

stop() {
  [ -n "${SERVER:-}" ] && kill "$SERVER" 2>/dev/null || true
  "$PG_BIN/pg_ctl" -D "$WORK/pg" -m immediate stop >/dev/null 2>&1 || true
}
trap stop EXIT

SERVER_BIN="${SERVER_BIN:-}"
if [ -z "$SERVER_BIN" ]; then
  cargo build --release --manifest-path ../Cargo.toml -p drive-server
  SERVER_BIN=../target/release/drive-server
fi

# A server of its own for each name
start() {
  WORK="$TOP/$1"
  mkdir -p "$WORK"
  if [ ! -d "$WORK/pg" ]; then
    "$PG_BIN/initdb" -D "$WORK/pg" -U drive -A trust -E UTF8 --locale=C >"$WORK/initdb.log"
  fi
  "$PG_BIN/pg_ctl" -D "$WORK/pg" -l "$WORK/pg.log" -w \
    -o "-p $PG_PORT -c listen_addresses=127.0.0.1 -c unix_socket_directories=" start >/dev/null
  export DATABASE_URL="postgres://drive@127.0.0.1:$PG_PORT/postgres"
  export DATA_DIR="$WORK/data" BIND_ADDR="127.0.0.1:$PORT" API_TOKEN="only-for-this-test-$RANDOM$RANDOM"
  OPSDESK_TEST_STARTING_PASSWORD="$("$SERVER_BIN" new-admin-login 2>/dev/null | tail -1 | tr -d '\r')"
  "$SERVER_BIN" >"$WORK/server.log" 2>&1 &
  SERVER=$!
  for _ in $(seq 50); do
    curl -fs "http://127.0.0.1:$PORT/healthz" >/dev/null && break
    sleep 0.1
  done
  export OPSDESK_TEST_SERVER="http://127.0.0.1:$PORT" OPSDESK_TEST_STARTING_PASSWORD
}

if [ "${1:-}" = keep ]; then
  start .
  # Into a file, so that it does not end up in anybody's terminal history.
  printf '%s\n' "$OPSDESK_TEST_STARTING_PASSWORD" >"$WORK/starting-password"
  echo "The server runs at $OPSDESK_TEST_SERVER. Its starting password is in $WORK/starting-password"
  wait "$SERVER"
else
  start app
  cargo test -p drive-desktop --test live -- --ignored
  stop
  start leaving
  cargo test -p opsdesk-drive-sync --test leave -- --ignored
  stop
  start sharing
  cargo test -p opsdesk-drive-sync --bin opsdesk-drive-sync -- --ignored
fi
