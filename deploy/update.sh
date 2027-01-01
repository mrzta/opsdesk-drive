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
# The Caddy and PostgreSQL that did not work here. Those in one line were tried together.
TRIED="${INSTALL_DIR}/images-tried"
WORK=""

get_env_value() {
  sed -n "s/^$1=//p" "$ENV_FILE" | tail -n 1
}

is_newer() {
  [ "$1" != "$2" ] && [ "$(printf '%s\n' "$1" "$2" | sort -V | tail -n 1)" = "$1" ]
}

server() {
  docker ps -q --filter label=com.docker.compose.project=opsdesk-drive \
    --filter label=com.docker.compose.service=drive-server | head -n 1
}

# For the apps and the mail of whoever manages the server.
tell_owner() {
  echo "$1" >&2
  docker exec "$(server)" drive-server update-failed "$1" > /dev/null 2>&1 || true
}

# The container of Caddy or PostgreSQL.
other() {
  docker ps -aq --filter label=com.docker.compose.project=opsdesk-drive \
    --filter "label=com.docker.compose.service=$1" | head -n 1
}

was_tried() {
  grep -qxF -- "$1" "$TRIED" 2> /dev/null
}

# Caddy and PostgreSQL get fixes more often than there is a new version of the drive. They are tried like one: the
# same install.sh saves the database first, and goes back to the ones from before if something does not run.
renew_others() {
  local current="$1" name id image old new at code=0 reason what="Caddy and PostgreSQL" names=() ids=() newest=() missing=()
  for name in postgres caddy; do
    id="$(other "$name")"
    if [ -z "$id" ]; then return 0; fi
    read -r image old <<< "$(docker inspect -f '{{.Config.Image}} {{.Image}}' "$id")"
    if ! docker pull -q "$image" > /dev/null; then
      echo "The newest ${image} could not be downloaded. It is tried again tomorrow."
      return 0
    fi
    new="$(docker image inspect -f '{{.Id}}' "$image")"
    newest+=("$new")
    if [ "$new" = "$old" ]; then continue; fi
    names+=("$name")
    ids+=("$new")
    # Until it is its turn, the name stays with the one that runs.
    docker tag "$old" "$image" || return 0
  done
  # Those that did not work and have newer ones by now. Docker keeps those that run.
  # shellcheck disable=SC2013
  for old in $(cat "$TRIED" 2> /dev/null); do
    if [[ " ${ids[*]} " == *" ${old} "* ]]; then continue; fi
    docker image rm "$old" > /dev/null 2>&1 || true
    sed -i "/${old}/d" "$TRIED"
  done

  if [ -f "${INSTALL_DIR}/before-update/images" ]; then
    # Cut off, such as by a power cut. It is done again, also if what runs now counts as the newest.
    names=(postgres caddy)
    ids=("${newest[@]}")
  elif [ "${#ids[@]}" = 0 ]; then
    echo "Caddy and PostgreSQL are the newest ones."
    # So nothing is open any more of what the owner was told.
    if [ ! -s "$FAILED" ]; then docker exec "$(server)" drive-server update-worked > /dev/null 2>&1 || true; fi
    return 0
  elif was_tried "${ids[*]}"; then
    # Each by itself in the nights after, as only one of them may be to blame.
    for at in "${!ids[@]}"; do
      if ! was_tried "${ids[at]}"; then break; fi
      at=""
    done
    if [ -z "$at" ]; then
      echo "The newest Caddy and PostgreSQL were tried here before, so it stays as it is until there are newer ones."
      return 0
    fi
    names=("${names[at]}")
    ids=("${ids[at]}")
  fi
  case "${names[*]}" in postgres) what=PostgreSQL ;; caddy) what=Caddy ;; esac

  echo "==> Getting the newest ${what}..."
  WORK="$(mktemp -d)"
  trap 'rm -rf "$WORK"' EXIT
  if ! curl -fsSL --retry 3 "${RELEASES}/download/${current}/install.sh" -o "${WORK}/install.sh"; then
    echo "The setup of ${current} could not be downloaded. It is tried again tomorrow."
    return 0
  fi
  trap '' TERM HUP INT
  VERSION="$current" SAME_VERSION="${names[*]}" SKIP_DNS_CHECK=1 bash "${WORK}/install.sh" "$(get_env_value DOMAIN)" --automatic 2>&1 |
    tee "${INSTALL_DIR}/update.log" || code="${PIPESTATUS[0]}"
  if [ "$code" = 0 ]; then return 0; fi
  reason="$(sed -n 's/^ERROR: //p' "${INSTALL_DIR}/update.log" | head -n 1)"
  for at in "${!ids[@]}"; do
    if [ "$(docker inspect -f '{{.Image}}' "$(other "${names[at]}")")" != "${ids[at]}" ]; then missing+=("${ids[at]}"); fi
  done
  if [ "${#missing[@]}" = 0 ]; then
    tell_owner "The newest ${what} is installed, but something is wrong. ${reason}"
  elif [ "$code" = 3 ]; then
    echo "${missing[*]}" >> "$TRIED"
    tell_owner "The newest ${what} did not work here, so what was there before runs on. ${reason}"
  else
    # Something else was wrong before they were tried.
    tell_owner "The newest ${what} could not be installed. ${reason}"
  fi
  return 1
}

main() {
  umask 077
  [ "$(id -u)" = 0 ] || { echo "Run this with sudo." >&2; exit 1; }
  [ -f "$ENV_FILE" ] || { echo "OpsDesk Drive is not in ${INSTALL_DIR}." >&2; exit 1; }
  local current newest code=0 reason
  # See install.sh, which puts it back or does without it, once somebody has said so.
  if [ -f "${INSTALL_DIR}/restore-not-finished" ]; then
    echo "A backup still has to be put back here, so nothing is updated."
    exit 0
  fi
  # After an update that was cut off, such as by a power cut, the settings already name the new version.
  if [ -f "${INSTALL_DIR}/before-update/images" ]; then ENV_FILE="${INSTALL_DIR}/before-update/.env"; fi
  current="$(get_env_value DRIVE_VERSION)"
  ENV_FILE="${INSTALL_DIR}/.env"
  # By hand, as it starts again by itself otherwise. An update that was cut off only leaves the server off, and
  # is done again.
  if [ ! -f "${INSTALL_DIR}/before-update/images" ] && [ "$(docker ps -a --filter label=com.docker.compose.project=opsdesk-drive \
    --filter label=com.docker.compose.service=caddy --format '{{.State}}' | head -n 1)" = exited ]; then
    echo "The drive is turned off, so it stays as it is."
    exit 0
  fi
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
    renew_others "$current" || exit 1
    exit 0
  fi
  if [ "$(cat "$FAILED" 2> /dev/null)" = "$newest" ]; then
    echo "${newest} did not work here before, so ${current} stays until there is a newer one."
    renew_others "$current" || exit 1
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
