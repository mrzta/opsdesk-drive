#!/usr/bin/env bash
# Takes an OpsDesk Drive server off this machine. See usage() below.
#
# Everything is inside functions and the last line starts it, so that a download that breaks off
# halfway runs nothing.
set -euo pipefail

INSTALL_DIR="${INSTALL_DIR:-/opt/opsdesk-drive}"
ENV_FILE="${INSTALL_DIR}/.env"
UNIT_DIR="${UNIT_DIR:-/etc/systemd/system}"
LOCK="${LOCK:-/run/opsdesk-drive.lock}"
# Where the answers come from. This script itself often comes in through standard input.
TERMINAL="${TERMINAL:-/dev/tty}"

usage() {
  cat <<'EOF'
Takes an OpsDesk Drive server off this machine, and its lines out of a Caddy in a container. Docker, your
web server and everything else on the machine stay as they are.

  curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/uninstall.sh | sudo bash

It asks whether to keep the files. With them, the setup line brings everything back as it was. Without
them, the setup line starts from nothing, with a new admin login.

Options, instead of being asked:
  --keep-files     Keep the files.
  --delete-files   Delete the files too. This cannot be undone.

INSTALL_DIR says where the settings are, if not in /opt/opsdesk-drive.
EOF
}

fail() {
  echo "ERROR: $1" >&2
  shift
  for line in "$@"; do echo "  $line" >&2; done
  exit 1
}

# The person decided so, which is not an error.
stop_here() {
  echo ""
  echo "Stopped. Nothing was changed."
  exit 1
}

ask() {
  printf '%s ' "$1"
  ANSWER=""
  IFS= read -r ANSWER <&3 || fail "No answer. Nothing was changed."
  ANSWER="$(tr -d '\r' <<< "$ANSWER" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')"
}

# Read a KEY=value line without running the file as shell code.
get_env_value() {
  local line
  line="$(grep -E "^$1=" "$ENV_FILE" | tail -n 1 || true)"
  line="${line#*=}"
  if [[ "$line" =~ ^\"(.*)\"$ || "$line" =~ ^\'(.*)\'$ ]]; then line="${BASH_REMATCH[1]}"; fi
  printf '%s' "$line"
}

compose() {
  local files=(-f "${INSTALL_DIR}/docker-compose.yml")
  if [ -f "${INSTALL_DIR}/docker-compose.proxy.yml" ]; then files+=(-f "${INSTALL_DIR}/docker-compose.proxy.yml"); fi
  if [ -f "${INSTALL_DIR}/docker-compose.data.yml" ]; then files+=(-f "${INSTALL_DIR}/docker-compose.data.yml"); fi
  docker compose -p opsdesk-drive --project-directory "$INSTALL_DIR" --env-file "$ENV_FILE" "${files[@]}" "$@"
}

# Everybody's files together: people besides the admin have tables of their own, and so do shared folders, which have
# no account.
everybody() {
  cat <<'EOF'
SELECT SUM((xpath('/row/n/text()', query_to_xml(format(
         'SELECT COUNT(*) AS n FROM %I.nodes WHERE NOT is_dir AND purged_at IS NULL', schemaname), false, true, '')))[1]::text::BIGINT),
       SUM((xpath('/row/n/text()', query_to_xml(format(
         'SELECT COALESCE(SUM(size_bytes), 0)::BIGINT AS n FROM %I.file_chunks', schemaname), false, true, '')))[1]::text::BIGINT),
       SUM((xpath('/row/n/text()', query_to_xml(format(
         'SELECT COUNT(*) AS n FROM %I.users', schemaname), false, true, '')))[1]::text::BIGINT)
FROM pg_tables WHERE tablename = 'nodes' AND (schemaname = 'public' OR schemaname LIKE 'person\_%')
EOF
}

# "12 files, 3.4 GB", or nothing if the database does not run.
contents() {
  local found files bytes people
  found="$(compose exec -T postgres psql -U "$(get_env_value POSTGRES_USER)" -d "$(get_env_value POSTGRES_DB)" -At -F ' ' -c \
    "$(everybody)" \
    2> /dev/null || true)"
  read -r files bytes people <<< "$found" || true
  if [[ "$files" =~ ^[0-9]+$ && "$bytes" =~ ^[0-9]+$ ]]; then
    local word="files"
    if [ "$files" = 1 ]; then word="file"; fi
    local whose=""
    if [[ "$people" =~ ^[0-9]+$ ]] && [ "$people" -gt 1 ]; then whose=", of ${people} people"; fi
    echo "${files} ${word}, $(numfmt --to=si --suffix=B "$bytes")${whose}"
  fi
}

choose() {
  local found
  found="$(contents)"
  cat <<EOF

This takes OpsDesk Drive (${DOMAIN}) off this server. Docker, your web server and everything else on
the machine stay as they are.

What shall happen to the files on it${found:+ (${found})}?

  1  Keep them. The setup line brings everything back as it is now.
  2  Delete them for good. The setup line then starts from nothing, with a new admin login.

EOF
  while true; do
    ask "Type 1 or 2, or q to stop:"
    case "${ANSWER,,}" in
      1) FILES=keep; return 0 ;;
      2) break ;;
      q) stop_here ;;
    esac
  done
  # Without any files there is nothing to lose, unless others would lose their accounts.
  if [[ "$found" != "0 files,"* || "$found" == *" people" ]]; then
    echo ""
    echo "Nobody can bring the files back after this, not even with the recovery key."
    ask "Type DELETE in capital letters to go on:"
    [ "$ANSWER" = DELETE ] || stop_here
  fi
  FILES=delete
}

# Where a file of a container is on this machine, or nothing.
host_path() {
  local inside outside best="" found=""
  while read -r inside outside; do
    if [ -z "$inside" ] || [ "${#inside}" -le "${#best}" ]; then continue; fi
    case "$2" in
      "$inside") best="$inside" found="$outside" ;;
      "$inside"/*) best="$inside" found="${outside}${2#"$inside"}" ;;
    esac
  done <<< "$(docker inspect -f '{{range .Mounts}}{{println .Destination .Source}}{{end}}' "$1" 2> /dev/null || true)"
  echo "$found"
}

# The file without the lines that install.sh added, and without the empty line before them.
without_our_lines() {
  awk -v start="${DOMAIN} {" '
    function flush() { while (blank > 0) { print ""; blank-- } }
    !inside && $0 == start { inside = 1; ours = 0; text = $0; next }
    inside {
      text = text "\n" $0
      if (index($0, "https://opsdesk-drive:")) ours = 1
      if ($0 != "}") next
      inside = 0
      if (ours) { if (blank > 0) blank-- } else { flush(); print text }
      next
    }
    $0 == "" { blank++; next }
    { flush(); print }
    END { if (inside) { flush(); print text } else flush() }
  ' "$1"
}

remove_from_proxy() {
  local proxy container inside=/etc/caddy/Caddyfile file copy
  proxy="$(get_env_value BEHIND_PROXY)"
  if [ -z "$proxy" ]; then return 0; fi
  container="${proxy#docker:}"
  file="$(host_path "$container" "$inside")"
  if [[ "$proxy" != docker:* ]] || [ ! -f "$file" ] || ! grep -qF "https://opsdesk-drive:" "$file"; then
    NOTES+=("Your web server may still pass on ${DOMAIN}. Take those lines out of its settings.")
    return 0
  fi
  echo "==> Taking the lines for ${DOMAIN} out of ${file}..."
  copy="${file}.before-uninstall-$(date +%Y%m%d-%H%M%S)"
  cp -p "$file" "$copy"
  # Written into the same file, since the container would not notice a new one in its place.
  without_our_lines "$copy" > "$file"
  if docker exec "$container" caddy validate --config "$inside" > /dev/null 2>&1 &&
    docker exec "$container" caddy reload --config "$inside" > /dev/null 2>&1; then
    NOTES+=("The earlier settings of Caddy are in ${copy}.")
    return 0
  fi
  cat "$copy" > "$file"
  docker exec "$container" caddy reload --config "$inside" > /dev/null 2>&1 || true
  NOTES+=("Caddy did not accept its settings without the lines for ${DOMAIN}, so they are still in ${file}.")
}

# First, so that no update brings it back.
remove_timer() {
  exec 9> "$LOCK"
  flock -n 9 || fail "The server is being updated right now. Try again in a few minutes."
  local unit="${UNIT_DIR}/opsdesk-drive-update"
  if [ ! -f "${unit}.timer" ]; then return 0; fi
  systemctl disable -q --now opsdesk-drive-update.timer || true
  rm -f "${unit}.timer" "${unit}.service"
  systemctl daemon-reload || true
}

remove_server() {
  local blobs images bucket
  blobs="$(get_env_value BLOBS_PATH)"
  bucket="$(get_env_value S3_BUCKET)"
  images="$(compose config --images 2> /dev/null | sort -u || true)"
  echo "==> Stopping and removing it..."
  if [ "$FILES" = keep ]; then
    compose --progress quiet down --remove-orphans
    NOTES+=("Your files, passwords and settings are kept. The setup line brings everything back.")
    return 0
  fi
  compose --progress quiet down --remove-orphans --volumes
  # In a folder of their own only what the server made there.
  if [[ "$blobs" == /* ]] && [ -d "$blobs" ]; then
    rm -rf "${blobs:?}/blobs" "${blobs:?}/photo-model" "${blobs:?}/people" "${blobs:?}/database.txt" "${blobs:?}"/before-[0-9]*-[0-9]*
    rmdir "$blobs" 2> /dev/null || true
  fi
  # Docker keeps those that something else uses.
  while read -r image; do
    if [ -n "$image" ]; then docker image rm "$image" > /dev/null 2>&1 || true; fi
  done <<< "$images"
  rm -rf "${INSTALL_DIR:?}"
  if [ -n "$bucket" ]; then
    NOTES+=("The database is deleted. The encrypted pieces of the files in the bucket ${bucket} stay, and take room there until you delete them yourself.")
  else
    NOTES+=("The files are deleted.")
  fi
  NOTES+=("Sign out in the apps on your phone and PC, too.")
}

main() {
  umask 077
  FILES=""
  NOTES=()
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -h | --help) usage; exit 0 ;;
      --keep-files) FILES=keep ;;
      --delete-files) FILES=delete ;;
      *) fail "Unknown option $1. Use --help to see what there is." ;;
    esac
    shift
  done
  [ "$(id -u)" = 0 ] || fail "Run this as root, for example with sudo."
  if [ ! -f "$ENV_FILE" ] || [ ! -f "${INSTALL_DIR}/docker-compose.yml" ]; then
    fail "OpsDesk Drive is not in ${INSTALL_DIR}." "Nothing was changed. If it is elsewhere, set INSTALL_DIR."
  fi
  docker compose version > /dev/null 2>&1 || fail "Docker does not answer. Nothing was changed."
  DOMAIN="$(get_env_value DOMAIN)"
  local backups bucket
  backups="$(get_env_value BACKUP_PATH)"
  bucket="$(get_env_value BACKUP_S3_BUCKET)"
  if [ -z "$FILES" ]; then
    { exec 3< "$TERMINAL"; } 2> /dev/null ||
      fail "There is nobody to ask. Nothing was changed." "Add --keep-files or --delete-files."
    choose
  fi

  echo ""
  remove_timer
  remove_from_proxy
  remove_server
  if [ -n "$bucket" ]; then NOTES+=("The backups in the bucket ${bucket} stay. Delete them yourself if you do not want them."); fi
  if [ -n "$backups" ]; then NOTES+=("The backups in ${backups} stay. Delete them yourself if you do not want them."); fi
  if [ -f /etc/systemd/resolved.conf.d/opsdesk-drive.conf ]; then
    NOTES+=("The DNS lookups of this machine stay encrypted, as --private-dns set them up.")
  fi
  echo ""
  echo "OpsDesk Drive is off this server."
  local note
  for note in "${NOTES[@]}"; do echo "  - ${note}"; done
  echo ""
  echo "To set it up again:"
  echo "  curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash"
}

main "$@" < /dev/null
