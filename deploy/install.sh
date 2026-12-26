#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: deploy/install.sh <domain>

Installs or updates OpsDesk Drive on Debian or Ubuntu using Docker Compose
(PostgreSQL, drive-server, and Caddy with automatic HTTPS on port 443).

- Creates deploy/.env with mode 600 on first run (POSTGRES_PASSWORD and API_TOKEN).
- Re-running updates the server and preserves existing secrets and stored data.
- Waits until https://<domain>/healthz responds over valid TLS.

Optional environment variables used only when creating deploy/.env for the first time:
  POSTGRES_USER       (default: drive)
  POSTGRES_DB         (default: opsdesk_drive)
  BLOBS_PATH          (default: drive_blobs named volume; or host path like /mnt/tank/opsdesk-drive)
  MAX_BLOB_BYTES      (default: 2097152)
  GC_INTERVAL_SECS    (default: 3600)
  GC_GRACE_SECS       (default: 604800)
  RUST_LOG            (default: drive_server=info,tower_http=info)
EOF
}

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  usage
  exit 0
fi

if [ "$#" -ne 1 ]; then
  usage >&2
  exit 1
fi

RAW_DOMAIN="$1"
DOMAIN="${RAW_DOMAIN,,}"
DOMAIN="${DOMAIN%.}"

if [ -z "$DOMAIN" ] || [ "${#DOMAIN}" -gt 253 ]; then
  echo "ERROR: invalid domain '${RAW_DOMAIN}'." >&2
  exit 1
fi
if [[ "$DOMAIN" != *.* ]]; then
  echo "ERROR: '${DOMAIN}' must be a fully qualified domain name (e.g. drive.example.com) for TLS." >&2
  exit 1
fi
if ! [[ "$DOMAIN" =~ ^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$ ]]; then
  echo "ERROR: invalid domain '${RAW_DOMAIN}'. Pass only the hostname, e.g. drive.example.com." >&2
  exit 1
fi
if [[ "$DOMAIN" =~ ^[0-9]+(\.[0-9]+){3}$ ]]; then
  echo "ERROR: '${DOMAIN}' looks like an IP address. Use a DNS domain name pointing to this server." >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT_PATH="${SCRIPT_DIR}/$(basename "${BASH_SOURCE[0]}")"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
COMPOSE_FILE="${SCRIPT_DIR}/docker-compose.yml"
CADDYFILE="${SCRIPT_DIR}/Caddyfile"
ENV_FILE="${SCRIPT_DIR}/.env"

for required_file in "$COMPOSE_FILE" "$CADDYFILE" "${ROOT_DIR}/Dockerfile"; do
  if [ ! -f "$required_file" ]; then
    echo "ERROR: missing required file: ${required_file}" >&2
    exit 1
  fi
done

if [ "${EUID}" -ne 0 ]; then
  if command -v sudo >/dev/null 2>&1; then
    exec sudo \
      --preserve-env=POSTGRES_USER,POSTGRES_DB,BLOBS_PATH,MAX_BLOB_BYTES,GC_INTERVAL_SECS,GC_GRACE_SECS,RUST_LOG \
      -- bash "$SCRIPT_PATH" "$DOMAIN"
  fi
  echo "ERROR: please run as root or install sudo." >&2
  exit 1
fi

if [ ! -r /etc/os-release ]; then
  echo "ERROR: cannot read /etc/os-release; this installer supports Debian and Ubuntu." >&2
  exit 1
fi

# shellcheck source=/dev/null
. /etc/os-release
DISTRO_ID="${ID:-}"
CODENAME="${VERSION_CODENAME:-${UBUNTU_CODENAME:-}}"

if [ "$DISTRO_ID" != "debian" ] && [ "$DISTRO_ID" != "ubuntu" ]; then
  echo "ERROR: unsupported OS '${DISTRO_ID:-unknown}'. This installer supports Debian and Ubuntu." >&2
  exit 1
fi
if [ -z "$CODENAME" ]; then
  echo "ERROR: could not determine OS codename from /etc/os-release." >&2
  exit 1
fi

TMP_ENV=""
cleanup() {
  if [ -n "$TMP_ENV" ] && [ -e "$TMP_ENV" ]; then
    rm -f "$TMP_ENV"
  fi
}
trap cleanup EXIT

ensure_packages() {
  local need_base=0
  local need_docker=0

  if ! command -v curl >/dev/null 2>&1 || ! command -v openssl >/dev/null 2>&1; then
    need_base=1
  fi
  if ! command -v docker >/dev/null 2>&1 || ! docker compose version >/dev/null 2>&1; then
    need_docker=1
  fi

  if [ "$need_base" -eq 0 ] && [ "$need_docker" -eq 0 ]; then
    return 0
  fi

  export DEBIAN_FRONTEND=noninteractive
  echo "==> Installing required packages via apt..."
  apt-get update -qq
  apt-get install -y -qq ca-certificates curl openssl

  if [ "$need_docker" -eq 1 ]; then
    echo "==> Installing Docker Engine and Compose plugin for ${DISTRO_ID} (${CODENAME})..."
    install -m 0755 -d /etc/apt/keyrings
    curl -fsSL "https://download.docker.com/linux/${DISTRO_ID}/gpg" -o /etc/apt/keyrings/docker.asc
    chmod a+r /etc/apt/keyrings/docker.asc
    printf 'deb [arch=%s signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/%s %s stable\n' \
      "$(dpkg --print-architecture)" "$DISTRO_ID" "$CODENAME" \
      > /etc/apt/sources.list.d/docker.list
    apt-get update -qq
    apt-get install -y -qq docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin
    if command -v systemctl >/dev/null 2>&1; then
      systemctl enable --now docker
    fi
  fi
}

# Read a literal KEY=value entry without sourcing deploy/.env as shell code.
get_env_value() {
  local key="$1"
  local line
  line="$(grep -E "^${key}=" "$ENV_FILE" | tail -n 1 || true)"
  line="${line#*=}"
  if [ "${#line}" -ge 2 ] && [ "${line:0:1}" = '"' ] && [ "${line: -1}" = '"' ]; then
    line="${line:1:${#line}-2}"
  elif [ "${#line}" -ge 2 ] && [ "${line:0:1}" = "'" ] && [ "${line: -1}" = "'" ]; then
    line="${line:1:${#line}-2}"
  fi
  printf '%s' "$line"
}

# Update or append a single key while preserving every other line and mode 600.
set_env_value() {
  local key="$1"
  local value="$2"
  umask 077
  TMP_ENV="$(mktemp "${SCRIPT_DIR}/.env.XXXXXX")"
  chmod 600 "$TMP_ENV"
  SET_ENV_KEY="$key" SET_ENV_VAL="$value" awk '
    BEGIN { k = ENVIRON["SET_ENV_KEY"]; v = ENVIRON["SET_ENV_VAL"]; updated = 0 }
    index($0, k "=") == 1 {
      if (!updated) {
        print k "=" v
        updated = 1
      }
      next
    }
    { print }
    END {
      if (!updated) {
        print k "=" v
      }
    }
  ' "$ENV_FILE" > "$TMP_ENV"
  chmod 600 "$TMP_ENV"
  mv "$TMP_ENV" "$ENV_FILE"
  TMP_ENV=""
}

validate_pg_ident() {
  local name="$1"
  local val="$2"
  if ! [[ "$val" =~ ^[a-zA-Z_][a-zA-Z0-9_-]*$ ]]; then
    echo "ERROR: invalid ${name} '${val}'. Use only letters, digits, underscores, or hyphens." >&2
    exit 1
  fi
}

ensure_packages

if ! docker info >/dev/null 2>&1; then
  echo "ERROR: Docker daemon is not running or not reachable." >&2
  exit 1
fi

IS_UPDATE=0
if [ -f "$ENV_FILE" ]; then
  IS_UPDATE=1
  chmod 600 "$ENV_FILE"
  echo "==> Existing ${ENV_FILE} found; keeping existing secrets and data."

  if [ -z "$(get_env_value POSTGRES_PASSWORD)" ]; then
    echo "ERROR: POSTGRES_PASSWORD is missing or empty in ${ENV_FILE}. Refusing to overwrite it." >&2
    exit 1
  fi
  if [ -z "$(get_env_value API_TOKEN)" ]; then
    echo "ERROR: API_TOKEN is missing or empty in ${ENV_FILE}. Refusing to overwrite it." >&2
    exit 1
  fi

  EXISTING_DOMAIN="$(get_env_value DOMAIN)"
  if [ -z "$EXISTING_DOMAIN" ]; then
    echo "==> Setting DOMAIN=${DOMAIN} in ${ENV_FILE}"
    set_env_value DOMAIN "$DOMAIN"
  elif [ "$EXISTING_DOMAIN" != "$DOMAIN" ]; then
    echo "==> Updating DOMAIN from ${EXISTING_DOMAIN} to ${DOMAIN} in ${ENV_FILE}"
    set_env_value DOMAIN "$DOMAIN"
  fi
else
  PG_USER_VAL="${POSTGRES_USER:-drive}"
  PG_DB_VAL="${POSTGRES_DB:-opsdesk_drive}"
  validate_pg_ident POSTGRES_USER "$PG_USER_VAL"
  validate_pg_ident POSTGRES_DB "$PG_DB_VAL"

  # Hex secrets stay URL-safe for DATABASE_URL and need no quoting in .env.
  pg_password="$(openssl rand -hex 32)"
  api_token="$(openssl rand -hex 32)"

  echo "==> Creating ${ENV_FILE} with mode 600"
  umask 077
  TMP_ENV="$(mktemp "${SCRIPT_DIR}/.env.XXXXXX")"
  chmod 600 "$TMP_ENV"
  cat > "$TMP_ENV" <<EOF
# Generated by deploy/install.sh. Do not commit or share this file.
DOMAIN=${DOMAIN}
POSTGRES_USER=${PG_USER_VAL}
POSTGRES_PASSWORD=${pg_password}
POSTGRES_DB=${PG_DB_VAL}
API_TOKEN=${api_token}
BLOBS_PATH=${BLOBS_PATH:-drive_blobs}
MAX_BLOB_BYTES=${MAX_BLOB_BYTES:-2097152}
GC_INTERVAL_SECS=${GC_INTERVAL_SECS:-3600}
GC_GRACE_SECS=${GC_GRACE_SECS:-604800}
RUST_LOG=${RUST_LOG:-drive_server=info,tower_http=info}
EOF
  unset pg_password api_token
  chmod 600 "$TMP_ENV"
  mv "$TMP_ENV" "$ENV_FILE"
  TMP_ENV=""
fi

BLOBS_PATH_VAL="$(get_env_value BLOBS_PATH)"
if [[ "$BLOBS_PATH_VAL" == /* || "$BLOBS_PATH_VAL" == ./* || "$BLOBS_PATH_VAL" == ../* ]]; then
  if [[ "$BLOBS_PATH_VAL" == /* ]]; then
    blobs_dir="$BLOBS_PATH_VAL"
  else
    blobs_dir="${SCRIPT_DIR}/${BLOBS_PATH_VAL}"
  fi
  mkdir -p "${blobs_dir}/blobs/tmp"
  # drive-server runs as UID/GID 10001; only chown top-level dirs when needed to avoid
  # walking a large 2 TB storage directory on every update.
  for d in "$blobs_dir" "${blobs_dir}/blobs" "${blobs_dir}/blobs/tmp"; do
    if [ "$(stat -c '%u:%g' "$d")" != "10001:10001" ]; then
      chown 10001:10001 "$d"
    fi
  done
fi

compose() {
  docker compose -p opsdesk-drive --env-file "$ENV_FILE" -f "$COMPOSE_FILE" "$@"
}

echo "==> Validating Docker Compose configuration..."
compose config --quiet

echo "==> Pulling postgres and caddy images..."
compose pull postgres caddy

echo "==> Building drive-server image..."
compose build --pull drive-server

CADDY_ID_BEFORE="$(compose ps --status running -q caddy 2>/dev/null || true)"

echo "==> Starting services..."
compose up -d --no-build

CADDY_ID_AFTER="$(compose ps --status running -q caddy 2>/dev/null || true)"
if [ -n "$CADDY_ID_BEFORE" ] && [ "$CADDY_ID_BEFORE" = "$CADDY_ID_AFTER" ]; then
  echo "==> Reloading Caddy configuration..."
  compose exec -T caddy caddy validate --config /etc/caddy/Caddyfile
  compose exec -T caddy caddy reload --config /etc/caddy/Caddyfile
fi

HEALTH_URL="https://${DOMAIN}/healthz"
MAX_ATTEMPTS=60
SLEEP_SECS=3
HEALTHY=0
LAST_ERR=""

echo "==> Waiting for ${HEALTH_URL} to answer over valid HTTPS..."
for attempt in $(seq 1 "$MAX_ATTEMPTS"); do
  if LAST_ERR="$(curl -sfS --connect-timeout 5 --max-time 10 "$HEALTH_URL" 2>&1)"; then
    if printf '%s' "$LAST_ERR" | grep -q '"ok"'; then
      HEALTHY=1
      break
    fi
    LAST_ERR="unexpected response body: ${LAST_ERR}"
  fi
  if [ "$attempt" -lt "$MAX_ATTEMPTS" ]; then
    sleep "$SLEEP_SECS"
  fi
done

if [ "$HEALTHY" -ne 1 ]; then
  echo "ERROR: ${HEALTH_URL} did not become healthy within $((MAX_ATTEMPTS * SLEEP_SECS)) seconds." >&2
  echo "Last error: ${LAST_ERR}" >&2
  echo "" >&2
  compose ps >&2 || true
  echo "" >&2
  echo "--- Recent caddy logs ---" >&2
  compose logs --tail=40 caddy >&2 || true
  echo "" >&2
  echo "--- Recent drive-server logs ---" >&2
  compose logs --tail=40 drive-server >&2 || true
  echo "" >&2
  echo "Check that DNS for ${DOMAIN} points to this server and inbound TCP ports 80 and 443 are open." >&2
  exit 1
fi

echo ""
if [ "$IS_UPDATE" -eq 1 ]; then
  echo "OpsDesk Drive updated and healthy at https://${DOMAIN}"
  echo "Existing secrets (${ENV_FILE}) and data were preserved."
else
  echo "OpsDesk Drive installed and healthy at https://${DOMAIN}"
  echo "Secrets created in ${ENV_FILE} (mode 600)."
fi

cat <<EOF

Next steps:
  1. Ensure your firewall allows only inbound TCP ports 80 and 443 (and SSH as needed).
     PostgreSQL (5432) and drive-server (8080) are not published externally.
  2. Create your account now: open the OpsDesk Drive app, enter https://${DOMAIN} and choose
     Create Account. The first person to sign up owns this server.
  3. Create a recovery key and keep it off this server. Without it, a lost password means that
     nobody can open your files again.
  4. Back up both PostgreSQL (pg_dump) and your blob storage (${BLOBS_PATH_VAL:-drive_blobs}).
  5. To update later, pull the latest code and re-run:
       deploy/install.sh ${DOMAIN}
EOF
