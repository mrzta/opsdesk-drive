#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

export PATH="${HOME}/.cargo/bin:${PATH}"

DATABASE_URL="${DATABASE_URL:-postgres://drive:drive@127.0.0.1:5432/opsdesk_drive}"
E2E_PORT="${E2E_PORT:-18088}"
API_TOKEN="${E2E_API_TOKEN:-opsdesk-e2e-token-$(date +%s)}"
VAULT_PASSWORD="${E2E_PASSWORD:-opsdesk-e2e-passphrase}"

# Parse host and port from DATABASE_URL for TCP reachability check.
PG_HOSTPORT="${DATABASE_URL#*@}"
PG_HOSTPORT="${PG_HOSTPORT%%/*}"
PG_HOST="${PG_HOSTPORT%%:*}"
PG_PORT="${PG_HOSTPORT##*:}"
if [ "$PG_HOST" = "$PG_PORT" ] || [ -z "$PG_PORT" ]; then
  PG_PORT="5432"
fi

echo "==> [1/10] Checking PostgreSQL reachability at ${PG_HOST}:${PG_PORT}"
if ! (exec 3<>"/dev/tcp/${PG_HOST}/${PG_PORT}") 2>/dev/null; then
  echo "ERROR: PostgreSQL is not reachable at ${PG_HOST}:${PG_PORT} (DATABASE_URL=${DATABASE_URL})."
  echo "Start a local PostgreSQL instance first with:"
  echo "  docker compose up -d postgres"
  exit 1
fi
exec 3>&- 3<&- || true

# Run in a throwaway database on that PostgreSQL server, never in the one DATABASE_URL names: this
# suite creates a keystore, and replacing a real one would make every stored file unreadable.
PG_CONTAINER="${PG_CONTAINER:-opsdesk-drive-postgres}"
URL_BASE="${DATABASE_URL%%\?*}"
URL_QUERY="${DATABASE_URL#"$URL_BASE"}"
MAIN_DB="${URL_BASE##*/}"
PG_USER="${URL_BASE#*://}"
PG_USER="${PG_USER%%[:@]*}"
E2E_DB="opsdesk_e2e_$(date +%s)_$$"
E2E_DATABASE_URL="${URL_BASE%/*}/${E2E_DB}${URL_QUERY}"

admin_sql() {
  if command -v psql >/dev/null 2>&1; then
    psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -qc "$1"
  else
    docker exec "$PG_CONTAINER" psql -U "$PG_USER" -d "$MAIN_DB" -v ON_ERROR_STOP=1 -qc "$1"
  fi
}

TMP_DIR="$(mktemp -d -t opsdesk-drive-e2e-XXXXXX)"
DB_CREATED=0
SERVER_PID=""

cleanup() {
  local exit_code=$?
  if [ -n "$SERVER_PID" ] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill -TERM "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  if [ "$exit_code" -ne 0 ] && [ -f "$TMP_DIR/server.log" ]; then
    echo "--- drive-server log ---"
    cat "$TMP_DIR/server.log"
  fi
  if [ "$DB_CREATED" -eq 1 ]; then
    admin_sql "DROP DATABASE IF EXISTS ${E2E_DB} WITH (FORCE)" \
      || echo "WARNING: could not drop temporary database ${E2E_DB}"
  fi
  rm -rf "$TMP_DIR"
  exit "$exit_code"
}
trap cleanup EXIT

echo "==> [2/10] Building drive-server and drive-cli"
cargo build -p drive-server -p drive-cli --quiet

SERVER_BIN="$ROOT_DIR/target/debug/drive-server"
CLI_BIN="$ROOT_DIR/target/debug/drive-cli"

if ! admin_sql "CREATE DATABASE ${E2E_DB}"; then
  echo "ERROR: could not create temporary database ${E2E_DB}."
  echo "Install psql, or set PG_CONTAINER to the PostgreSQL container DATABASE_URL points to."
  exit 1
fi
DB_CREATED=1

echo "==> [3/10] Starting drive-server on 127.0.0.1:${E2E_PORT} with temporary DATA_DIR=${TMP_DIR}/data"
DATABASE_URL="$E2E_DATABASE_URL" \
DATA_DIR="${TMP_DIR}/data" \
BIND_ADDR="127.0.0.1:${E2E_PORT}" \
API_TOKEN="$API_TOKEN" \
GC_INTERVAL_SECS=0 \
  "$SERVER_BIN" >"${TMP_DIR}/server.log" 2>&1 &
SERVER_PID=$!

READY=0
for _ in $(seq 1 40); do
  if curl -sf "http://127.0.0.1:${E2E_PORT}/healthz" >/dev/null; then
    READY=1
    break
  fi
  if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    echo "ERROR: drive-server exited prematurely."
    exit 1
  fi
  sleep 0.25
done

if [ "$READY" -ne 1 ]; then
  echo "ERROR: drive-server failed to pass /healthz within timeout."
  exit 1
fi

export OPS_DRIVE_SERVER="http://127.0.0.1:${E2E_PORT}"
export OPS_DRIVE_TOKEN="$API_TOKEN"
export OPS_DRIVE_PASSWORD="$VAULT_PASSWORD"

INITIAL_SEQ="$("$CLI_BIN" changes --since 0 | awk '/^latest_seq:/ {print $2}')"
INITIAL_SEQ="${INITIAL_SEQ:-0}"

echo "==> [4/10] Initializing zero-knowledge post-quantum keystore"
"$CLI_BIN" init-key

CANARY_NAME="canary-secret-report-2026.pdf"
CANARY_MARKER="OPSDESK_ZK_CANARY_PLAINTEXT_MUST_NEVER_APPEAR_ON_DISK"
INPUT_FILE="${TMP_DIR}/${CANARY_NAME}"
OUTPUT_FILE="${TMP_DIR}/restored.pdf"

echo "==> [5/10] Generating 3.5 MiB synthetic test file with embedded canary header & string"
printf '%%PDF-1.7\n%s\n%s\n' "$CANARY_NAME" "$CANARY_MARKER" >"$INPUT_FILE"
dd if=/dev/urandom bs=1024 count=3584 status=none >>"$INPUT_FILE"
ORIG_SHA256="$(sha256sum "$INPUT_FILE" | awk '{print $1}')"

echo "==> [6/10] Uploading test file via drive-cli"
UPLOAD_OUT="$("$CLI_BIN" upload "$INPUT_FILE")"
echo "$UPLOAD_OUT"
NODE_ID="$(echo "$UPLOAD_OUT" | awk '/^node_id:/ {print $2}')"
if [ -z "$NODE_ID" ]; then
  echo "ERROR: failed to extract node_id from upload output"
  exit 1
fi

echo "==> [7/10] Auditing raw on-disk blobs via drive-cli verify-zk & raw grep scan"
"$CLI_BIN" verify-zk --node-id "$NODE_ID" --data-dir "${TMP_DIR}/data"
if grep -rnF "$CANARY_MARKER" "${TMP_DIR}/data/blobs" >/dev/null 2>&1; then
  echo "FAIL: canary plaintext string found on disk!"
  exit 1
fi
if grep -rnF "$CANARY_NAME" "${TMP_DIR}/data/blobs" >/dev/null 2>&1; then
  echo "FAIL: plaintext filename found on disk!"
  exit 1
fi

echo "==> [8/10] Downloading & verifying byte-for-byte SHA-256 and BLAKE3 integrity"
"$CLI_BIN" download --node-id "$NODE_ID" --out "$OUTPUT_FILE"
cmp "$INPUT_FILE" "$OUTPUT_FILE"
RESTORED_SHA256="$(sha256sum "$OUTPUT_FILE" | awk '{print $1}')"
if [ "$ORIG_SHA256" != "$RESTORED_SHA256" ]; then
  echo "ERROR: SHA-256 mismatch: orig=${ORIG_SHA256}, restored=${RESTORED_SHA256}"
  exit 1
fi
echo "SHA-256 verified: ${RESTORED_SHA256}"

echo "==> [9/10] Checking UPSERT event in delta sync feed"
CHANGES_AFTER_UP="$("$CLI_BIN" changes --since "$INITIAL_SEQ")"
echo "$CHANGES_AFTER_UP"
echo "$CHANGES_AFTER_UP" | grep -q "UPSERT | ${NODE_ID}"

echo "==> [10/10] Deleting node via API and verifying DELETE event in delta sync feed"
DEL_STATUS="$(curl -s -o /dev/null -w '%{http_code}' -X DELETE \
  -H "Authorization: Bearer ${API_TOKEN}" \
  "${OPS_DRIVE_SERVER}/api/v1/nodes/${NODE_ID}")"
if [ "$DEL_STATUS" != "204" ]; then
  echo "ERROR: expected HTTP 204 from DELETE, got ${DEL_STATUS}"
  exit 1
fi

CHANGES_AFTER_DEL="$("$CLI_BIN" changes --since "$INITIAL_SEQ")"
echo "$CHANGES_AFTER_DEL"
echo "$CHANGES_AFTER_DEL" | grep -q "DELETE | ${NODE_ID}"

echo "==> Restoring the file from the trash, then deleting it for good"
"$CLI_BIN" trash | grep "$NODE_ID" | grep -qF "/${CANARY_NAME}"
"$CLI_BIN" restore --node-id "$NODE_ID"
rm "$OUTPUT_FILE"
"$CLI_BIN" download --node-id "$NODE_ID" --out "$OUTPUT_FILE"
cmp "$INPUT_FILE" "$OUTPUT_FILE"
"$CLI_BIN" versions --node-id "$NODE_ID"
curl -sf -X DELETE -H "Authorization: Bearer ${API_TOKEN}" \
  "${OPS_DRIVE_SERVER}/api/v1/nodes/${NODE_ID}"
"$CLI_BIN" purge --node-id "$NODE_ID"
if "$CLI_BIN" restore --node-id "$NODE_ID" 2>/dev/null; then
  echo "FAIL: restored a file that was deleted for good"
  exit 1
fi

echo "ALL E2E CHECKS PASSED (node_id=${NODE_ID})"
