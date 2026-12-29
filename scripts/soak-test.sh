#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

export PATH="${HOME}/.cargo/bin:${PATH}"

SIZE_MB="${SIZE_MB:-256}"
CHAOS_MB="${CHAOS_MB:-$(( SIZE_MB < 32 ? SIZE_MB : 32 ))}"
if [ "$CHAOS_MB" -lt 4 ]; then
  CHAOS_MB=4
fi
SERVER_URL="${SERVER_URL:-http://127.0.0.1:8080}"
API_TOKEN="${API_TOKEN:-}"
DATA_DIR="${DATA_DIR:-./data}"
VAULT_PASSWORD="${VAULT_PASSWORD:-opsdesk-soak-passphrase}"
PG_CONTAINER="${PG_CONTAINER:-opsdesk-drive-postgres}"
POSTGRES_USER="${POSTGRES_USER:-drive}"
POSTGRES_DB="${POSTGRES_DB:-opsdesk_drive}"
DATABASE_URL="${DATABASE_URL:-postgres://drive:drive@127.0.0.1:5432/opsdesk_drive}"
SERVER_CONTAINER="${SERVER_CONTAINER:-opsdesk-drive-server}"

TMP_DIR="$(mktemp -d -t opsdesk-drive-soak-XXXXXX)"
CHAOS_PID=""

cleanup() {
  if [ -n "$CHAOS_PID" ] && kill -0 "$CHAOS_PID" 2>/dev/null; then
    kill -9 "$CHAOS_PID" 2>/dev/null || true
    wait "$CHAOS_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

measure_server_ram() {
  if command -v docker >/dev/null 2>&1 && docker ps --format '{{.Names}}' | grep -qx "$SERVER_CONTAINER"; then
    docker stats --no-stream --format "{{.Name}}: mem={{.MemUsage}} ({{.MemPerc}})" "$SERVER_CONTAINER"
  else
    local pid
    pid="$(pgrep -xo drive-server || true)"
    if [ -n "$pid" ] && [ -r "/proc/${pid}/status" ]; then
      local hwm rss
      hwm="$(awk '/^VmHWM:/ {print $2, $3}' "/proc/${pid}/status")"
      rss="$(awk '/^VmRSS:/ {print $2, $3}' "/proc/${pid}/status")"
      echo "drive-server (pid=${pid}): peak_rss(VmHWM)=${hwm}, current_rss(VmRSS)=${rss}"
    else
      echo "server RAM: unavailable (neither Docker container '${SERVER_CONTAINER}' nor local drive-server process found)"
    fi
  fi
}

count_stored_blobs() {
  if [ -d "${DATA_DIR}/blobs" ]; then
    find "${DATA_DIR}/blobs" -mindepth 2 -maxdepth 2 -type f ! -path "${DATA_DIR}/blobs/tmp/*" 2>/dev/null | wc -l | tr -d ' '
  else
    echo "0"
  fi
}

echo "==> [1/7] Checking drive-server health at ${SERVER_URL}/healthz"
curl -sf "${SERVER_URL%/}/healthz" >/dev/null
echo "Server healthy. Baseline RAM: $(measure_server_ram)"

echo "==> [2/7] Building drive-cli (--release)"
cargo build --release -p drive-cli --quiet
CLI_BIN="$ROOT_DIR/target/release/drive-cli"

export OPS_DRIVE_SERVER="$SERVER_URL"
export OPS_DRIVE_TOKEN="$API_TOKEN"
export OPS_DRIVE_PASSWORD="$VAULT_PASSWORD"

# Ensure keystore exists without overwriting an already-initialized production vault.
AUTH_ARGS=()
if [ -n "$API_TOKEN" ]; then
  AUTH_ARGS=(-H "Authorization: Bearer ${API_TOKEN}")
fi
KS_CODE="$(curl -s -o /dev/null -w '%{http_code}' "${AUTH_ARGS[@]}" "${SERVER_URL%/}/api/v1/keystore/default")"
if [ "$KS_CODE" = "404" ]; then
  echo "Keystore not initialized yet; running drive-cli init-key..."
  "$CLI_BIN" init-key
elif [ "$KS_CODE" != "200" ]; then
  echo "ERROR: unexpected HTTP ${KS_CODE} checking /api/v1/keystore/default"
  exit 1
fi

echo "==> [3/7] Generating ${SIZE_MB} MiB synthetic file and running primary upload (--resume)"
PRIMARY_FILE="${TMP_DIR}/soak-primary-${SIZE_MB}mb.bin"
dd if=/dev/urandom of="$PRIMARY_FILE" bs=1048576 count="$SIZE_MB" status=none
PRIMARY_SHA256="$(sha256sum "$PRIMARY_FILE" | awk '{print $1}')"

T_START="$(date +%s%3N)"
UP_PRIMARY="$("$CLI_BIN" upload --resume --session "soak-primary-$(date +%s)" "$PRIMARY_FILE")"
T_END="$(date +%s%3N)"
echo "$UP_PRIMARY"
PRIMARY_NODE_ID="$(echo "$UP_PRIMARY" | awk '/^node_id:/ {print $2}')"
ELAPSED_MS=$(( T_END - T_START ))
echo "Primary upload wall time: ${ELAPSED_MS} ms | Server RAM: $(measure_server_ram)"

echo "==> [4/7] Running chaos resume test (${CHAOS_MB} MiB mid-stream SIGKILL + --resume)"
CHAOS_FILE="${TMP_DIR}/soak-chaos-${CHAOS_MB}mb.bin"
dd if=/dev/urandom of="$CHAOS_FILE" bs=1048576 count="$CHAOS_MB" status=none
CHAOS_SHA256="$(sha256sum "$CHAOS_FILE" | awk '{print $1}')"
CHAOS_SESSION="chaos-$(date +%s)-$$"

BLOBS_BEFORE="$(count_stored_blobs)"
"$CLI_BIN" upload --resume --session "$CHAOS_SESSION" "$CHAOS_FILE" >"${TMP_DIR}/chaos-run1.log" 2>&1 &
CHAOS_PID=$!

KILLED=0
for _ in $(seq 1 400); do
  if ! kill -0 "$CHAOS_PID" 2>/dev/null; then
    break
  fi
  NOW_BLOBS="$(count_stored_blobs)"
  if [ $(( NOW_BLOBS - BLOBS_BEFORE )) -ge 2 ]; then
    echo "Observed $(( NOW_BLOBS - BLOBS_BEFORE )) new blobs on disk; sending SIGKILL to pid ${CHAOS_PID}"
    kill -9 "$CHAOS_PID" 2>/dev/null || true
    wait "$CHAOS_PID" 2>/dev/null || true
    CHAOS_PID=""
    KILLED=1
    break
  fi
  sleep 0.01
done

if [ -n "$CHAOS_PID" ]; then
  wait "$CHAOS_PID" 2>/dev/null || true
  CHAOS_PID=""
fi

if [ "$KILLED" -eq 0 ]; then
  echo "Note: first chaos pass finished before SIGKILL threshold; re-running --resume will still verify HEAD skipping across all chunks."
fi

UP_CHAOS="$("$CLI_BIN" upload --resume --session "$CHAOS_SESSION" "$CHAOS_FILE")"
echo "$UP_CHAOS"
CHAOS_NODE_ID="$(echo "$UP_CHAOS" | awk '/^node_id:/ {print $2}')"
SKIPPED="$(echo "$UP_CHAOS" | awk '/^resumed_skipped_chunks:/ {print $2}')"
if [ "${SKIPPED:-0}" -lt 1 ]; then
  echo "ERROR: expected resumed_skipped_chunks >= 1 on resumed upload, got '${SKIPPED:-0}'"
  exit 1
fi
echo "Chaos resume verified: skipped ${SKIPPED} chunk(s) via HEAD and completed cleanly."

echo "==> [5/7] Listing decrypted nodes via drive-cli ls & verifying downloads byte-for-byte"
LS_OUT="$("$CLI_BIN" ls)"
echo "$LS_OUT"
echo "$LS_OUT" | grep -q "$PRIMARY_NODE_ID"
echo "$LS_OUT" | grep -q "$CHAOS_NODE_ID"

"$CLI_BIN" download --node-id "$PRIMARY_NODE_ID" --out "${TMP_DIR}/restored-primary.bin"
cmp "$PRIMARY_FILE" "${TMP_DIR}/restored-primary.bin"
[ "$(sha256sum "${TMP_DIR}/restored-primary.bin" | awk '{print $1}')" = "$PRIMARY_SHA256" ]

"$CLI_BIN" download --node-id "$CHAOS_NODE_ID" --out "${TMP_DIR}/restored-chaos.bin"
cmp "$CHAOS_FILE" "${TMP_DIR}/restored-chaos.bin"
[ "$(sha256sum "${TMP_DIR}/restored-chaos.bin" | awk '{print $1}')" = "$CHAOS_SHA256" ]
echo "Both downloads matched originals byte-for-byte (BLAKE3 + SHA-256 verified)."

echo "==> [6/7] Running zero-knowledge disk audit (drive-cli verify-zk)"
"$CLI_BIN" verify-zk --node-id "$PRIMARY_NODE_ID" --data-dir "$DATA_DIR"
"$CLI_BIN" verify-zk --node-id "$CHAOS_NODE_ID" --data-dir "$DATA_DIR"

echo "==> [7/7] Backup & sharded disk sanity check (pg_dump + <DATA_DIR>/blobs)"
DUMP_FILE="${TMP_DIR}/pg_backup.sql"
if command -v docker >/dev/null 2>&1 && docker ps --format '{{.Names}}' | grep -qx "$PG_CONTAINER"; then
  docker exec "$PG_CONTAINER" pg_dump -U "$POSTGRES_USER" "$POSTGRES_DB" >"$DUMP_FILE"
elif command -v pg_dump >/dev/null 2>&1; then
  pg_dump "$DATABASE_URL" >"$DUMP_FILE"
else
  echo "ERROR: neither running container '${PG_CONTAINER}' nor local 'pg_dump' is available"
  exit 1
fi

DUMP_BYTES="$(wc -c <"$DUMP_FILE" | tr -d ' ')"
grep -q "CREATE TABLE public.nodes" "$DUMP_FILE"
grep -q "CREATE TABLE public.file_chunks" "$DUMP_FILE"
SHARD_DIRS="$(find "${DATA_DIR}/blobs" -mindepth 1 -maxdepth 1 -type d ! -name tmp | wc -l | tr -d ' ')"
TOTAL_BLOBS="$(count_stored_blobs)"
echo "pg_dump ok (${DUMP_BYTES} bytes) | sharded blob dirs=${SHARD_DIRS}, blobs=${TOTAL_BLOBS}"
echo "Peak/current server RAM: $(measure_server_ram)"
echo "SOAK TEST PASSED (primary=${PRIMARY_NODE_ID}, chaos=${CHAOS_NODE_ID})"
