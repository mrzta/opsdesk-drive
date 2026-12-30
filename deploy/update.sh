#!/usr/bin/env bash
# Updates this OpsDesk Drive server if there is a newer version. A timer starts it every night, which
# install.sh sets up. Start it by hand to update now: sudo bash /opt/opsdesk-drive/update.sh
#
# It gets the install.sh of the new version, which does the work and undoes it if the new version does not run.
set -euo pipefail

REPO="mrzta/opsdesk-drive"
# Only tests set these.
RELEASES="${OPSDESK_RELEASES:-https://github.com/${REPO}/releases}"
IMAGE="${OPSDESK_IMAGE:-ghcr.io/mrzta/opsdesk-drive-server}"
INSTALL_DIR="${INSTALL_DIR:-/opt/opsdesk-drive}"
ENV_FILE="${INSTALL_DIR}/.env"
# The version that did not run here. Only a newer one is tried by itself.
FAILED="${INSTALL_DIR}/update-failed"
WORK=""

get_env_value() {
  sed -n "s/^$1=//p" "$ENV_FILE" | tail -n 1
}

is_newer() {
  [ "$1" != "$2" ] && [ "$(printf '%s\n' "$1" "$2" | sort -V | tail -n 1)" = "$1" ]
}

# For the apps and the mail of whoever manages the server.
tell_owner() {
  echo "$1" >&2
  local id
  id="$(docker ps -q --filter label=com.docker.compose.project=opsdesk-drive \
    --filter label=com.docker.compose.service=drive-server | head -n 1)"
  docker exec "$id" drive-server update-failed "$1" > /dev/null 2>&1 || true
}

main() {
  umask 077
  [ "$(id -u)" = 0 ] || { echo "Run this with sudo." >&2; exit 1; }
  [ -f "$ENV_FILE" ] || { echo "OpsDesk Drive is not in ${INSTALL_DIR}." >&2; exit 1; }
  local current newest code=0 reason
  # After an update that was cut off, such as by a power cut, the settings already name the new version.
  if [ -f "${INSTALL_DIR}/before-update/images" ]; then ENV_FILE="${INSTALL_DIR}/before-update/.env"; fi
  current="$(get_env_value DRIVE_VERSION)"
  ENV_FILE="${INSTALL_DIR}/.env"
  if [ -z "$current" ]; then
    echo "The server runs an image that was chosen by hand, so it stays."
    exit 0
  fi
  newest="$(curl -fsSI --retry 3 "${RELEASES}/latest" | tr -d '\r' | sed -n 's#^[Ll]ocation: .*/tag/##p' || true)"
  if ! [[ "$newest" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "Could not ask GitHub for the newest version. It is asked again tomorrow."
    exit 0
  fi
  if ! is_newer "$newest" "$current"; then
    echo "${current} is the newest version."
    exit 0
  fi
  if [ "$(cat "$FAILED" 2> /dev/null)" = "$newest" ]; then
    echo "${newest} did not work here before, so ${current} stays until there is a newer one."
    exit 0
  fi

  echo "==> Updating from ${current} to ${newest}..."
  WORK="$(mktemp -d)"
  trap 'rm -rf "$WORK"' EXIT
  # Everything is there before anything changes. A release needs some minutes to be complete.
  if ! curl -fsSL --retry 3 "${RELEASES}/download/${newest}/install.sh" -o "${WORK}/install.sh" ||
    ! docker pull -q "${IMAGE}:${newest}" > /dev/null; then
    echo "${newest} could not be downloaded yet. It is tried again tomorrow."
    exit 0
  fi
  # From here on it is finished, also when the machine is being shut down.
  trap '' TERM HUP INT
  # The name led here when the server was set up, and may be behind something else by now.
  VERSION="$newest" SKIP_DNS_CHECK=1 bash "${WORK}/install.sh" "$(get_env_value DOMAIN)" --automatic 2>&1 |
    tee "${INSTALL_DIR}/update.log" || code="${PIPESTATUS[0]}"
  if [ "$code" = 0 ]; then exit 0; fi

  reason="$(sed -n 's/^ERROR: //p' "${INSTALL_DIR}/update.log" | head -n 1)"
  if [ "$code" = 3 ]; then
    echo "$newest" > "$FAILED"
    tell_owner "${newest} did not work here, so ${current} runs as before. ${reason}"
  elif [ "$(get_env_value DRIVE_VERSION)" = "$newest" ]; then
    tell_owner "${newest} is installed, but something is wrong. ${reason}"
  else
    tell_owner "${newest} could not be installed. ${reason}"
  fi
  exit 1
}

# Read as one piece, as an update writes a new version of this file while it runs.
# shellcheck disable=SC2317
{ main "$@" < /dev/null; exit; }
