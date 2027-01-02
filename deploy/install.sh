#!/usr/bin/env bash
# Installs or updates an OpsDesk Drive server. See usage() below.
#
# Everything is inside functions and the last line starts it, so that a download that breaks off
# halfway runs nothing.
set -euo pipefail

REPO="mrzta/opsdesk-drive"
# Where releases, their files and the server's image come from. Only tests set these.
RELEASES="${OPSDESK_RELEASES:-https://github.com/${REPO}/releases}"
SOURCE="${OPSDESK_SOURCE:-https://raw.githubusercontent.com/${REPO}}"
IMAGE="${OPSDESK_IMAGE:-ghcr.io/mrzta/opsdesk-drive-server}"
INSTALL_DIR="${INSTALL_DIR:-/opt/opsdesk-drive}"
ENV_FILE="${INSTALL_DIR}/.env"
TMP_ENV=""
# Set while the server is off, to be started again if something goes wrong.
OFF=""
# What of an update can be undone now: nothing, the "files" with the settings, or "all".
UNDO=""
# Set once something new is being started. What goes wrong before that is not its fault.
STARTED=""
# The settings, certificates and images from before an update, until the new version answers.
BEFORE="${INSTALL_DIR}/before-update"
CHANGED_FILES=(.env docker-compose.yml docker-compose.proxy.yml docker-compose.data.yml Caddyfile
  uninstall.sh upgrade-postgres.sh update.sh)
UNIT_DIR="${UNIT_DIR:-/etc/systemd/system}"
LOCK="${LOCK:-/run/opsdesk-drive.lock}"
BACKUP_MARKER=opsdesk-backup.txt
# In a folder that the files are being copied to, until all of them are there.
COPY_MARKER=opsdesk-copy-not-finished.txt
# There until a new server answers for the first time. What was chosen for it does not bind the next try.
SETUP_MARK="${INSTALL_DIR}/setup-not-finished"
# There until a backup is back, or somebody does without it: the place that it comes from.
RESTORE_MARK="${INSTALL_DIR}/restore-not-finished"
# The recognition model that the apps get from the server, with the SHA-256 of each file. The apps check
# them once more.
MODEL_VERSION=1
MODEL_URL="${MODEL_URL:-https://github.com/${REPO}/releases/download/photo-model-${MODEL_VERSION}}"
MODEL_FILES="${MODEL_FILES:-a702dee4b53ac2f8544a12bf0358d3be06738896bcdeab7fa213124b54700eaf pieces.bin
c5d781a02eb5cedff35c389dd9fa1cb577372062f565f080957988167dd68ffb pictures.onnx
2568e4bad53a7034c6b4d0e4c0bcf20f0703edf4b938a089b488a81debc8aea2 pictures.data
33832da5648044fb46ef1c3179cdaf918f742d960ac1c656382db6d406a18abf words.onnx
2d408b3eb76e2d400462430ad8f9a0c19c0bf6facb92a1d4aa88aa05292c6e77 words.data}"
# Where the answers come from. This script itself often comes in through standard input.
TERMINAL="${TERMINAL:-/dev/tty}"

usage() {
  cat <<'EOF'
Installs or updates an OpsDesk Drive server on Debian or Ubuntu.

The easy way asks for everything it needs, and changes nothing before you agree:

  curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash

The same on a page in the browser, which also looks after the server later:

  curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh \
    | sudo bash -s -- --browser

Or without questions. First point a DNS name at this machine and open ports 80 and 443. Then:

  curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh \
    | sudo bash -s -- drive.example.com

This installs Docker if it is missing, starts the server and gets its certificate. Run the same
command again to update: passwords, keys and files are kept. After that it updates itself at night. An
update that does not work is undone, and the version from before goes on.

All traffic is encrypted. The server is only reachable over HTTPS, and the installer stops with an
error when there is no valid certificate. It never falls back to plain HTTP.

Options, after the name:
  --port 9443              Use another port than 443. Port 80 is still needed to get and renew the
                           certificate, unless one of the next two is used.
  --self-signed            Make a certificate here, for a server the internet cannot reach. No DNS
                           name is needed: an address such as 192.168.1.20 will do. The apps show the
                           certificate's fingerprint once, to compare with the one printed here.
  --cert FILE --key FILE   Use your own certificate, from an authority that phones and PCs trust.
                           Run this again with the new files before it expires.
  --behind-proxy ADDRESS   When a reverse proxy already serves the name to the public over HTTPS.
                           ADDRESS is where it connects from: 127.0.0.1 when it runs on this machine,
                           else its address or range, several with commas. Only these are believed
                           about who the visitor is. The proxy connects to this server over HTTPS
                           too, with --port (default 9443) and a certificate made here.
                           For a proxy in a Docker container on this machine: docker:NAME, with the
                           name that "docker ps" shows. Nothing is opened to the outside then.
                           "off" goes back to a server of its own.
  --data-dir FOLDER        Keep the encrypted files in this folder, such as /mnt/data/opsdesk-drive. On a
                           server that runs already, they are copied there first. Without this, a new
                           server has them in Docker's own folder.
  --backup-to FOLDER       Copy the database and the encrypted files there once a day, and keep 30 days.
                           Use an empty folder on another disk, or one that another machine shares.
                           "off" stops it.
  --backup-to s3://BUCKET  The same, to a bucket in S3 storage somewhere else, bought or your own. The
                           address and the key are asked for once and kept.
  --restore-from FOLDER    Fill this new, empty server from such a backup, the newest one. Everybody
                           has to sign in again afterwards. s3://BUCKET works here too. If one could not be
                           put back, "same" takes the same place again.
  --without-restore        If a backup could not be put back: give that up, and go on with what is there, or
                           with an empty drive. The backup itself stays as it is.
  --no-auto-update         Do not update by itself. Otherwise the server looks for a new version every
                           night. --auto-update turns it on again.
  --no-photo-search        Leave out the files with which the apps find photos by what they show (390 MB).
                           --photo-search gets them later.
  --web-interface          Let people open their drive in a browser too, such as on a Mac or an iPhone. The page
                           comes from this server each time: somebody who breaks in here could change it
                           and read the files of everybody who signs in there, and the folders that
                           others share with them. --no-web-interface turns it off again.
  --accept-docker-terms    Install Docker if it is missing, without asking. Its terms are shown when
                           you are asked: Docker Engine is under the Apache License 2.0.
  --private-dns            Encrypt the DNS lookups of this whole machine (DNS over TLS, to Quad9 and
                           Cloudflare), so that the provider and the network do not see them.
IPv6 is used when the machine has it. Add an AAAA record with its address next to the A record.
The choices are kept for updates. --auto-cert goes back to a server of its own with an automatic
certificate.

Optional settings, as environment variables:
  INSTALL_DIR              Where the settings go (default: /opt/opsdesk-drive)
  VERSION                  The release to install, such as v1.1.5 (default: the newest). Add
                           --no-auto-update to stay on it.
  SKIP_DNS_CHECK=1         Do not check that the name points here
Used by the first install only:
  BLOBS_PATH               The same as --data-dir
  POSTGRES_USER, POSTGRES_DB, MAX_BLOB_BYTES, GC_INTERVAL_SECS, GC_GRACE_SECS,
  UNFINISHED_UPLOAD_HOURS, RUST_LOG
BACKUP_KEEP_DAYS changes the 30 days, whenever it is given.
For a bucket, instead of being asked: BACKUP_S3_ENDPOINT, BACKUP_S3_REGION, BACKUP_S3_ACCESS_KEY,
BACKUP_S3_SECRET_KEY
EOF
}

fail() {
  echo "ERROR: $1" >&2
  shift
  for line in "$@"; do echo "  $line" >&2; done
  exit 1
}

has_terminal() {
  { : < "$TERMINAL"; } 2> /dev/null
}

# Ask something, and put the answer in ANSWER. Nothing more to read means that nobody is there.
ask() {
  printf '%s ' "$1"
  ANSWER=""
  IFS= read -r ANSWER <&3 || fail "No answer. Nothing more was changed."
  ANSWER="$(tr -d '\r' <<< "$ANSWER" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')"
}

# The same for something that nobody should see on the screen.
ask_secret() {
  stty -echo < "$TERMINAL" 2> /dev/null || true
  # Whatever happens, typing has to be seen again.
  trap 'stty echo < "$TERMINAL" 2> /dev/null || true; cleanup' EXIT
  ask "$1"
  stty echo < "$TERMINAL" 2> /dev/null || true
  trap cleanup EXIT
  echo ""
}

# A question to answer with yes or no. The second argument is what just pressing Enter means.
agree() {
  local hint="[y/n]"
  case "${2:-}" in
    yes) hint="[Y/n]" ;;
    no) hint="[y/N]" ;;
  esac
  while true; do
    ask "$1 ${hint}"
    case "${ANSWER,,}" in
      y | yes) return 0 ;;
      n | no) return 1 ;;
      "") case "${2:-}" in yes) return 0 ;; no) return 1 ;; esac ;;
    esac
    echo "Please type y for yes or n for no, and press Enter."
  done
}

# The person decided so, which is not an error.
stop_here() {
  echo ""
  echo "$1"
  exit 1
}

# Exits with 3 if what is new was started and undone. update.sh does not try that again, other than what failed before.
cleanup() {
  local code=$?
  if [ -n "$TMP_ENV" ]; then rm -f "$TMP_ENV"; fi
  if [ -n "$UNDO" ]; then
    # Whoever stopped it, or closed the window, does not stop this too.
    trap '' INT TERM HUP PIPE
    if go_back && [ -n "$STARTED" ]; then code=3; else code=1; fi
  elif [ -n "$OFF" ] && [ ! -f "$RESTORE_MARK" ]; then
    echo "==> Starting the drive again, as it was..." >&2
    compose --progress quiet start drive-server > /dev/null 2>&1 || true
  fi
  exit "$code"
}

# Not while another one is at work, such as the update at night.
only_one() {
  exec 9> "$LOCK"
  flock -n 9 || fail "The server is being updated right now. Try again in a few minutes."
}

is_dns_name() {
  [ "${#1}" -le 253 ] &&
    [[ "$1" =~ ^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$ ]] &&
    ! [[ "$1" =~ ^[0-9.]+$ ]]
}

check_domain() {
  DOMAIN="${1,,}"
  DOMAIN="${DOMAIN%.}"
  if [[ "$DOMAIN" =~ ^[0-9]+(\.[0-9]+){3}$ ]]; then
    if [ "$TLS" != self-signed ] || [ -n "$PROXY" ]; then
      fail "'$1' is an IP address. Use a DNS name that points to this machine, or add --self-signed."
    fi
    return 0
  fi
  is_dns_name "$DOMAIN" ||
    fail "'$1' is not a full DNS name. Pass only the name, such as drive.example.com."
}

check_system() {
  [ "$EUID" -eq 0 ] || fail "This needs root. Put sudo in front of bash."
  [ -r /etc/os-release ] || fail "This works on Debian and Ubuntu only."
  # shellcheck source=/dev/null
  DISTRO_ID="$(. /etc/os-release && echo "${ID:-}")"
  # shellcheck source=/dev/null
  CODENAME="$(. /etc/os-release && echo "${VERSION_CODENAME:-${UBUNTU_CODENAME:-}}")"
  case "$DISTRO_ID" in
    debian | ubuntu) ;;
    *) fail "This works on Debian and Ubuntu only, not on '${DISTRO_ID:-this system}'." ;;
  esac
  [ -n "$CODENAME" ] || fail "Could not find out the version of ${DISTRO_ID}."
  # Another way of installing, whose settings this would overwrite.
  if [ -f "${INSTALL_DIR}/docker-compose.yml" ] && [ ! -f "$ENV_FILE" ]; then
    fail "${INSTALL_DIR} holds an install that was not made with this script." \
      "Nothing was changed. Set INSTALL_DIR to use another folder."
  fi
  check_elsewhere
}

# A machine has one OpsDesk Drive. With settings of its own, a second one would take over the containers of the first
# and lock them out of their database.
check_elsewhere() {
  if [ -f "$ENV_FILE" ]; then return 0; fi
  local id dir
  id="$(docker ps -aq --filter label=com.docker.compose.project=opsdesk-drive 2> /dev/null | head -n 1 || true)"
  if [ -z "$id" ]; then return 0; fi
  dir="$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$id" 2> /dev/null || true)"
  if [ -z "$dir" ] || [ "$dir" = "$INSTALL_DIR" ]; then
    fail "OpsDesk Drive is on this server already, but its settings are gone: ${ENV_FILE}" \
      "Nothing was changed. Put that file back first. Only it has the password of the database."
  fi
  fail "OpsDesk Drive is on this server already, with its settings in ${dir}." \
    "Nothing was changed. Run the same line again with INSTALL_DIR=${dir} right after 'sudo'," \
    "or with '-e INSTALL_DIR=${dir}' right after 'docker run'."
}

install_basics() {
  if command -v curl > /dev/null && command -v openssl > /dev/null && [ -d /etc/ssl/certs ]; then
    return 0
  fi
  echo "==> Installing curl and openssl..."
  export DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1
  apt-get update -qq
  apt-get install -y -qq ca-certificates curl openssl > /dev/null
}

has_docker() {
  command -v docker > /dev/null && docker compose version > /dev/null 2>&1
}

# Docker's terms are for the person to accept, not for this script.
accept_docker() {
  if has_docker; then return 0; fi
  # Docker brings its own containerd, which would take the place of the one that the cluster runs on.
  if has_kubernetes; then
    fail "This machine belongs to a Kubernetes cluster, and installing Docker could break that." \
      "Set the drive up on a machine of its own."
  fi
  if [ -n "$DOCKER_ACCEPTED" ]; then return 0; fi
  has_terminal || fail "Docker is missing, and there is nobody to ask whether to install it." \
    "Run this again with --accept-docker-terms, or install Docker first."
  [ -n "$GUIDED" ] || exec 3< "$TERMINAL"
  cat <<'EOF'

Docker is not installed on this server yet. It is the program that runs OpsDesk Drive.

  - What will be installed: Docker Engine, from Docker's own download site (download.docker.com)
  - What it costs: nothing
  - Its terms: the Apache License 2.0, https://www.apache.org/licenses/LICENSE-2.0
    More about them: https://docs.docker.com/engine/#licensing

EOF
  agree "Do you accept Docker's terms, and shall it be installed now?" ||
    stop_here "Without Docker the server cannot run. Nothing was changed."
  DOCKER_ACCEPTED=1
}

install_docker() {
  if ! has_docker; then
    echo "==> Installing Docker..."
    export DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1
    install -m 0755 -d /etc/apt/keyrings
    curl -fsSL "https://download.docker.com/linux/${DISTRO_ID}/gpg" -o /etc/apt/keyrings/docker.asc
    chmod a+r /etc/apt/keyrings/docker.asc
    printf 'deb [arch=%s signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/%s %s stable\n' \
      "$(dpkg --print-architecture)" "$DISTRO_ID" "$CODENAME" > /etc/apt/sources.list.d/docker.list
    apt-get update -qq
    apt-get install -y -qq docker-ce docker-ce-cli containerd.io docker-buildx-plugin \
      docker-compose-plugin > /dev/null
    if [ -d /run/systemd/system ]; then systemctl enable -q --now docker; fi
  fi
  docker info > /dev/null 2>&1 || fail "Docker is installed but not running."
}

# Send every DNS lookup of this machine and of the server's containers over TLS, with the name of the
# resolver checked. When that does not work the first time, everything is put back.
private_dns() {
  local settings=/etc/systemd/resolved.conf.d/opsdesk-drive.conf
  local before=/etc/resolv.conf.before-opsdesk first="" had_resolved=""
  echo "==> Encrypting the DNS lookups of this machine..."
  [ -d /run/systemd/system ] || fail "--private-dns needs systemd."
  if [ ! -f "$settings" ]; then
    first=1
    # Installing the resolver changes this file already.
    rm -f "$before"
    cp -a /etc/resolv.conf "$before"
    if systemctl is-active -q systemd-resolved; then had_resolved=1; fi
  fi
  if ! command -v resolvectl > /dev/null || ! systemctl cat systemd-resolved > /dev/null 2>&1; then
    export DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1
    apt-get update -qq
    apt-get install -y -qq systemd-resolved > /dev/null
  fi
  install -m 755 -d /etc/systemd/resolved.conf.d
  cat > "$settings" <<'EOF'
# Made by OpsDesk Drive's install.sh --private-dns.
[Resolve]
DNS=9.9.9.9#dns.quad9.net 2620:fe::fe#dns.quad9.net 1.1.1.1#cloudflare-dns.com 2606:4700:4700::1111#cloudflare-dns.com
FallbackDNS=
# All names, instead of asking the resolver that the provider announces.
Domains=~.
DNSOverTLS=yes
LLMNR=no
MulticastDNS=no
EOF
  chmod 644 "$settings"
  # .54 and not the usual .53: for that one, Docker looks up the resolvers behind it and has containers
  # ask those directly, unencrypted.
  rm -f /etc/resolv.conf
  printf '# Made by OpsDesk Drive. The earlier one is resolv.conf.before-opsdesk.\nnameserver 127.0.0.54\noptions edns0\n' > /etc/resolv.conf
  chmod 644 /etc/resolv.conf
  systemctl enable -q systemd-resolved
  systemctl restart systemd-resolved
  local _
  for _ in 1 2 3 4 5; do
    if getent ahosts github.com > /dev/null; then return 0; fi
    sleep 2
  done
  # Set up earlier, so going back to unencrypted lookups is not for this script to decide.
  [ -n "$first" ] || fail "The encrypted DNS of this machine does not answer." \
    "Check that outgoing TCP port 853 is open. Nothing was changed."
  rm -f "$settings" /etc/resolv.conf
  mv "$before" /etc/resolv.conf
  if [ -n "$had_resolved" ]; then
    systemctl restart systemd-resolved
  else
    systemctl disable -q --now systemd-resolved
  fi
  fail "Encrypted DNS does not work here, so the earlier settings are back." \
    "Outgoing TCP port 853 is probably blocked by your provider or a firewall."
}

own_ipv6() {
  hostname -I 2> /dev/null | tr ' ' '\n' | grep ':' | grep -vi '^fe80' || true
}

# Before version 27, Docker has no IPv6 addresses of its own to give to containers, and the network could
# not be made. A Docker that is still to be installed is a newer one.
docker_has_ipv6() {
  local version
  has_docker || return 0
  version="$(docker version -f '{{.Server.Version}}' 2> /dev/null || true)"
  [[ ! "$version" =~ ^([0-9]+)\. ]] || [ "${BASH_REMATCH[1]}" -ge 27 ]
}

setup_ipv6() {
  IPV6="$(own_ipv6 | head -n 1)"
  [ -n "$IPV6" ] || return 0
  if ! docker_has_ipv6 || proxy_is_here; then return 0; fi
  # Docker forwards IPv6 for its containers. Linux then stops listening to the router that told it the
  # way out, unless asked to do both, and IPv6 would die some time after the installation.
  local via
  via="$(sed -nE 's/^0{32} 00 .* ([^ ]+)$/\1/p' /proc/net/ipv6_route 2> /dev/null | grep -v '^lo$' | head -n 1 || true)"
  if [ -n "$via" ] && [ "$(cat "/proc/sys/net/ipv6/conf/${via}/accept_ra" 2> /dev/null)" = 1 ]; then
    install -m 755 -d /etc/sysctl.d
    echo "net.ipv6.conf.${via}.accept_ra = 2" > /etc/sysctl.d/90-opsdesk-drive-ipv6.conf
    chmod 644 /etc/sysctl.d/90-opsdesk-drive-ipv6.conf
    echo 2 > "/proc/sys/net/ipv6/conf/${via}/accept_ra"
  fi
}

# The addresses the rest of the world gets for the name. Asked over HTTPS, because this machine's own
# hosts file often lists its name as 127.0.1.1.
public_addresses() {
  local type answer
  for type in A AAAA; do
    answer="$(curl -fsS --max-time 10 -H 'accept: application/dns-json' \
      "https://cloudflare-dns.com/dns-query?name=${DOMAIN}&type=${type}")" || return 1
    # Only addresses: names that the answer passes through contain other letters.
    grep -oE '"data": *"[0-9a-fA-F:.]+"' <<< "$answer" | cut -d'"' -f4 | grep -E '^[0-9.]+$|:' || true
  done
}

# The address under which the rest of the world sees this machine. Behind a router or in many clouds it
# does not know that itself.
public_ip() {
  curl -4 -fsS --max-time 10 https://www.cloudflare.com/cdn-cgi/trace 2> /dev/null | sed -n 's/^ip=//p' || true
}

# --- The easy way: asking for everything ---

# Sets DNS_FOUND to the addresses that DOMAIN has, and DNS_WRONG to those that are not this machine.
look_up_name() {
  local address mine
  DNS_WRONG=""
  DNS_FOUND="$(public_addresses)" || return 1
  mine="$(hostname -I 2> /dev/null | tr ' ' '\n' || true)"
  for address in $DNS_FOUND; do
    grep -qxF -- "$address" <<< "${mine}"$'\n'"${PUBLIC_IP}" || DNS_WRONG="${DNS_WRONG:+$DNS_WRONG }$address"
  done
}

ask_name() {
  while true; do
    echo ""
    echo "Which name should your drive have? You need a domain of your own, and put a word in front of it."
    echo "If your domain is example.com, a good name is drive.example.com"
    ask "Name:"
    # People paste addresses from the browser.
    DOMAIN="${ANSWER,,}"
    DOMAIN="${DOMAIN#http://}"
    DOMAIN="${DOMAIN#https://}"
    DOMAIN="${DOMAIN%%/*}"
    DOMAIN="${DOMAIN%.}"
    if is_dns_name "$DOMAIN"; then return 0; fi
    echo ""
    echo "'${ANSWER}' is not a full name. It has at least one dot and no spaces, like drive.example.com"
  done
}

# Shows where the name points, and what to change until it is this server.
check_name() {
  local address
  while true; do
    echo ""
    echo "Looking up ${DOMAIN}..."
    if ! look_up_name; then
      echo "The name could not be looked up just now."
    else
      echo ""
      echo "  Your name:             ${DOMAIN}"
      # Unquoted, to have several addresses on one line.
      # shellcheck disable=SC2086
      echo "  It points to:         " ${DNS_FOUND:-nothing yet}
      echo "  This server's address: ${PUBLIC_IP}"
      echo ""
      if [ -n "$DNS_FOUND" ] && [ -z "$DNS_WRONG" ]; then
        echo "They match. Your name points to this server."
        return 0
      fi
      if [ -z "$DNS_FOUND" ]; then
        echo "The name does not point anywhere yet."
      else
        echo "They do NOT match. Your name points to another computer."
      fi
      echo ""
      echo "To change that, sign in at the company where you got the domain, open its DNS settings, and"
      for address in $DNS_WRONG; do
        if [[ "$address" == *:* ]]; then echo "  - delete the AAAA record with ${address}"
        else echo "  - delete the A record with ${address}"; fi
      done
      if ! grep -qxF -- "$PUBLIC_IP" <<< "$DNS_FOUND"; then
        echo "  - add a record:   Type: A    Name: ${DOMAIN%%.*}    Value: ${PUBLIC_IP}"
      fi
      echo ""
      if [ -n "$DNS_WRONG" ]; then
        echo "With Cloudflare, also click the orange cloud next to the record, so that it turns grey."
      fi
      echo "Then wait a few minutes. Sometimes it takes an hour."
    fi
    ask "Press Enter to look again, type n for another name, or q to stop:"
    case "${ANSWER,,}" in
      n) ask_name ;;
      q) stop_here "Stopped. Nothing was changed. Run the same line again when the name is ready." ;;
    esac
  done
}

# Who has a port: "docker:NAME" for a container, else the name of the program, "?" if that cannot be
# seen, and nothing if the port is free.
port_user() {
  local name
  name="$(docker ps --filter "publish=$1" --format '{{.Names}}' 2> /dev/null | head -n 1 || true)"
  if [ -n "$name" ]; then echo "docker:${name}"; return 0; fi
  name="$(ss -Hltnp "sport = :$1" 2> /dev/null || true)"
  if [ -n "$name" ]; then
    name="$(grep -oE '"[^"]+"' <<< "$name" | head -n 1 | tr -d '"' || true)"
    echo "${name:-?}"
  elif (exec 4<> "/dev/tcp/127.0.0.1/$1") 2> /dev/null; then
    echo "?"
  fi
}

# This server is always HTTPS, on port 443. If something else has that port already, it is probably a web
# server, and the two can share.
share_ports() {
  local port name user="" taken=""
  for port in 443 80; do
    name="$(port_user "$port")"
    if [ -z "$name" ]; then continue; fi
    user="${user:-$name}"
    taken="${port}${taken:+ and $taken}"
  done
  if [ -z "$taken" ]; then
    echo "Ports 80 and 443 are free, so HTTPS can be set up."
    return 0
  fi
  local who="The program '${user}'" short="$user"
  case "$user" in
    docker:*) short="${user#docker:}"; who="The Docker container '${short}'" ;;
    "?") short="that program"; who="Another program" ;;
  esac
  cat <<EOF

${who} already uses port ${taken} on this server.
If it is a web server, such as Caddy, nginx or Traefik, the two can share: ${short} keeps its ports and
everything it does now, and passes on only your drive's name to OpsDesk Drive. All of it stays HTTPS,
also between the two.

EOF
  agree "Shall it be set up like that?" ||
    stop_here "Stopped. Nothing was changed. OpsDesk Drive needs ports 80 and 443 for itself then."
  if [[ "$user" == docker:* ]]; then PROXY="$user"; else PROXY=127.0.0.1; fi
}

# Sets DOMAIN, after everything that could go wrong with it is out of the way.
# Where Docker keeps its own data. The files are there too, unless another folder is chosen.
docker_folder() {
  local dir
  dir="$(docker info -f '{{.DockerRootDir}}' 2> /dev/null || true)"
  echo "${dir:-/var/lib/docker}"
}

# The part of a path that is there already.
existing_part() {
  local path="$1"
  while [ ! -e "$path" ]; do path="$(dirname "$path")"; done
  echo "$path"
}

free_kb() {
  df -Pk "$(existing_part "$1")" | awk 'NR == 2 { print $4 }'
}

size_text() {
  numfmt --from-unit=1024 --to=si --suffix=B "$1"
}

disk_kind() {
  findmnt -no FSTYPE -T "$(existing_part "$1")" 2> /dev/null || true
}

is_whole_disk() {
  mountpoint -q "$1" 2> /dev/null
}

# A disk with more room than the one that Docker uses.
bigger_disk() {
  local kind free place most best=""
  most="$(free_kb "$(docker_folder)")"
  while read -r kind free place; do
    case "$kind" in ext2 | ext3 | ext4 | xfs | btrfs | zfs | f2fs | bcachefs) ;; *) continue ;; esac
    if [ "$place" = / ] || ! [[ "$place" =~ ^/[a-zA-Z0-9_./-]+$ ]] || is_system_folder "${place}/opsdesk-drive"; then
      continue
    fi
    if [ "$free" -gt "$most" ]; then most="$free"; best="$place"; fi
  done <<< "$(df -PTk 2> /dev/null | awk 'NR > 1 && NF == 7 { print $2, $5, $7 }')"
  echo "$best"
}

is_system_folder() {
  case "$1" in
    / | /home | /media | /mnt | /opt | /root | /srv | /var | /var/lib) return 0 ;;
  esac
  case "$1/" in
    /bin/* | /boot/* | /dev/* | /etc/* | /lib/* | /lib32/* | /lib64/* | /proc/* | /run/* | /sbin/* | /sys/*) return 0 ;;
    /tmp/* | /usr/* | /var/tmp/* | "$INSTALL_DIR"/* | "$(docker_folder)"/*) return 0 ;;
  esac
  return 1
}

# The path without links and "..", if it is a full one.
full_path() {
  if [[ "$1" == /* ]]; then realpath -m -- "$1"; else echo "$1"; fi
}

# A folder that is not empty, but was made for this drive: by a try that did not work, or before its files were moved.
# The server notes there which database they belong to, see crates/drive-server/src/data_folder.rs.
is_our_folder() {
  if [ -e "${1}/${COPY_MARKER}" ]; then return 0; fi
  if [ ! -f "$ENV_FILE" ]; then return 1; fi
  local now
  now="$(files_folder)"
  if [ -z "$now" ]; then return 1; fi
  [ "$1" = "$now" ] || { [[ "$(cat "${now}/database.txt" 2> /dev/null)" =~ ^[0-9a-f-]{36}$ ]] &&
    cmp -s "${now}/database.txt" "${1}/database.txt"; }
}

# Why the files cannot go into a folder. Says nothing if they can.
folder_problem() {
  local dir="$1" kind
  if ! [[ "$dir" =~ ^/[a-zA-Z0-9_./-]+$ ]]; then
    echo "Give the full path of a folder, without spaces, such as /mnt/data/opsdesk-drive."
    return 0
  fi
  kind="$(disk_kind "$dir")"
  if is_system_folder "$dir"; then
    echo "${dir} is for the system itself. Choose another folder, such as /srv/opsdesk-drive."
  elif [ -e "$dir" ] && [ ! -d "$dir" ]; then
    echo "${dir} is a file, not a folder."
  elif is_whole_disk "$dir"; then
    # An empty place for a disk looks the same as an empty disk, so nobody would notice a missing one.
    echo "${dir} is a whole disk. Choose a folder on it, such as ${dir}/opsdesk-drive."
  elif [[ "$kind" =~ ^(vfat|msdos|exfat|ntfs|ntfs3|fuseblk)$ ]]; then
    echo "The disk of ${dir} has a format for Windows (${kind}), which the server cannot use. It needs one for Linux, such as ext4."
  elif [ -d "$dir" ] && [ -n "$(ls -A "$dir")" ] && ! is_our_folder "$dir"; then
    echo "There is something in ${dir} already. Choose a new folder, such as ${dir}/opsdesk-drive."
  fi
}

# Where the files of this new server go.
ask_data_dir() {
  if [ -n "$DATA_DIR" ]; then return 0; fi
  local disk suggestion="" docker folder problem
  docker="$(docker_folder)"
  disk="$(bigger_disk)"
  if [ -n "$disk" ]; then
    suggestion="${disk}/opsdesk-drive"
    if [ -n "$(folder_problem "$suggestion")" ]; then suggestion=""; fi
  fi
  echo ""
  echo "Where shall your files be kept? They are encrypted before they get here."
  if [ -n "$suggestion" ]; then
    echo "  Your largest disk has the most room: ${suggestion} ($(size_text "$(free_kb "$disk")") free)"
    echo "  Press Enter to use that folder, or type another one."
  else
    echo "  Press Enter for the usual place, in ${docker} ($(size_text "$(free_kb "$docker")") free),"
    echo "  or type a folder of your own, such as /mnt/data/opsdesk-drive."
  fi
  while true; do
    ask "Folder:"
    folder="$(full_path "${ANSWER:-$suggestion}")"
    if [ -z "$folder" ]; then
      echo "Your files will be in the usual place."
      return 0
    fi
    problem="$(folder_problem "$folder")"
    if [ -z "$problem" ]; then break; fi
    echo "$problem"
  done
  DATA_DIR="$folder"
  echo "Your files will be in ${DATA_DIR} ($(size_text "$(free_kb "$DATA_DIR")") free)."
}

guide() {
  GUIDED=1
  exec 3< "$TERMINAL"
  cat <<'EOF'

  OpsDesk Drive: your own private cloud
  -------------------------------------
  This sets up your server. It takes about ten minutes, and nothing is changed before you agree.

EOF
  if [ -f "$ENV_FILE" ] && [ -n "$(get_env_value DOMAIN)" ]; then
    local usual=yes
    DOMAIN="$(get_env_value DOMAIN)"
    echo "OpsDesk Drive is already on this server, as ${DOMAIN}."
    if restore_pending; then
      only_one
      settle_restore
    fi
    if [ -n "$EMPTY" ]; then
      echo "Its backup is not put back. It begins with an EMPTY drive, and the backup stays as it is."
      usual=""
    elif [ -n "$NO_RESTORE" ]; then
      echo "It goes on with what is there, and the backup stays as it is."
    elif [ -n "$RESTORE" ]; then
      echo "Its backup in ${RESTORE} is not back yet, and is put back first."
    else
      echo "It will be updated to the newest version. Your files and settings stay."
      if [ "$(get_env_value AUTO_UPDATE)" != off ]; then echo "After that, it updates itself at night."; fi
    fi
    agree "Shall it start?" "$usual" ||
      stop_here "Stopped. Nothing was changed."
    return 0
  fi
  PUBLIC_IP="$(public_ip)"
  [ -n "$PUBLIC_IP" ] || fail "This server cannot reach the internet, or its public address could not be found." \
    "Check its connection and run the same line again."
  echo "This server's public address is ${PUBLIC_IP}"
  if [ -z "$PROXY" ]; then share_ports; fi
  ask_name
  check_name
  ask_data_dir
  if [ -n "$PROXY" ]; then
    cat <<EOF

Ready. This is what happens now:

  1. OpsDesk Drive is started next to what runs here already
  2. Your web server gets the lines that it needs for ${DOMAIN}. You see them first, and nothing
     is changed there without asking you
  3. From then on, the drive updates itself at night

EOF
    agree "Shall it start?" || stop_here "Stopped. Nothing was changed."
    return 0
  fi
  cat <<EOF

Ready. This is what happens now:

  1. Docker is installed$(has_docker && echo ": it is here already" || echo ", if you accept its terms")
  2. OpsDesk Drive is started
  3. ${DOMAIN} gets a certificate, so that all traffic is encrypted. It is free, renews
     itself, and comes from Let's Encrypt. Its terms: https://letsencrypt.org/repository/
  4. From then on, the drive updates itself at night

Your server must be reachable on ports 80 and 443. Most are. If your provider has a firewall page,
open both there.

EOF
  agree "Do you accept Let's Encrypt's terms, and shall it start?" ||
    stop_here "Stopped. Nothing was changed."
}

check_dns() {
  # Somebody has just seen that it is right.
  if [ "${SKIP_DNS_CHECK:-}" = 1 ] || [ -n "$GUIDED" ]; then return 0; fi
  echo "==> Checking that ${DOMAIN} points to this machine..."
  local found mine public address wrong=""
  if ! found="$(public_addresses)"; then
    echo "    Could not ask the DNS, so this is not checked."
    return 0
  fi
  if [ -z "$found" ]; then
    fail "${DOMAIN} does not exist in the DNS yet." \
      "Add an A record for it with the address of this machine, wait a few minutes and run this again."
  fi
  mine="$(hostname -I 2> /dev/null | tr ' ' '\n' || true)"
  public="$(public_ip)"
  if [ -z "$public" ]; then
    echo "    Could not find out this machine's public address, so this is not checked."
    return 0
  fi
  for address in $found; do
    grep -qxF -- "$address" <<< "${mine}"$'\n'"${public}" || wrong="${wrong:+$wrong, }$address"
  done
  if [ -n "$wrong" ]; then
    fail "${DOMAIN} points to ${wrong}, but this machine is ${public}." \
      "Correct the DNS record (remove an AAAA record that is not this machine), wait a few minutes and" \
      "run this again. If the name points to a proxy in front of this machine, use --behind-proxy."
  fi
  if [ -n "$IPV6" ] && [[ ! "$IPV6" =~ ^[fF][cCdD] ]] && [[ "$found" != *:* ]]; then
    echo "    For visitors over IPv6, also add an AAAA record for ${DOMAIN}: ${IPV6}"
  fi
}

# On this machine, so that nobody else has to reach this server directly.
proxy_is_here() {
  [ "$PROXY" = 127.0.0.1 ] || [[ "$PROXY" == docker:* ]]
}

# The network through which a proxy in a container can reach this server.
find_proxy_network() {
  PROXY_NETWORK=""
  if [[ "$PROXY" != docker:* ]]; then return 0; fi
  local name="${PROXY#docker:}" networks
  networks="$(docker inspect --type container \
    -f '{{range $name, $_ := .NetworkSettings.Networks}}{{println $name}}{{end}}' "$name" 2> /dev/null)" ||
    fail "There is no container '${name}'. 'docker ps' shows the names."
  # Containers do not know each other by name in Docker's own networks.
  PROXY_NETWORK="$(grep -vxE '|bridge|host|none|opsdesk-drive_opsdesk' <<< "$networks" | head -n 1 || true)"
  if [ -n "$PROXY_NETWORK" ]; then return 0; fi
  if grep -qx host <<< "$networks"; then
    fail "The container '${name}' uses the network of this machine. Use --behind-proxy 127.0.0.1 instead."
  fi
  fail "The container '${name}' has no network of its own. Make one with 'docker network create proxy'" \
    "and connect it with 'docker network connect proxy ${name}'. Then run this again."
}

# The same, but the web server of the drive itself does not count.
other_on_port() {
  local user
  user="$(port_user "$1")"
  if [ "$user" != docker:opsdesk-drive-caddy-1 ]; then echo "$user"; fi
}

check_ports() {
  local port user ports=("$PORT")
  if needs_port_80; then ports+=(80); fi
  for port in "${ports[@]}"; do
    user="$(other_on_port "$port")"
    case "$user" in
      "") ;;
      "?") fail "Port ${port} is already used." "Stop the other program, or choose another port with --port." ;;
      docker:*)
        # Nothing that could be shared, such as a page to look after containers.
        if [ "$port" != 443 ] && [ "$port" != 80 ]; then
          fail "Port ${port} is already used by the container '${user#docker:}'." "Choose another one with --port."
        fi
        fail "Port ${port} is already used by the container '${user#docker:}'." \
          "If that is a web server such as Caddy, nginx or Traefik, the two can share:" \
          "run this again with ${DOMAIN} --behind-proxy ${user}"
        ;;
      *)
        fail "Port ${port} is already used by ${user}." \
          "Stop it, or choose another port than 443 with --port. If it is a web server, the two can also share:" \
          "run this again with ${DOMAIN} --behind-proxy 127.0.0.1"
        ;;
    esac
  done
}

# Port 80 answers the certificate authority, and sends browsers on to HTTPS on its usual port.
needs_port_80() {
  [ -z "$PROXY" ] && { [ "$TLS" = auto ] || [ "$PORT" = 443 ]; }
}

# Whether there are choices from before that still count. Not those of a new server that did not get ready.
has_choices() {
  [ -f "$ENV_FILE" ] && [ -z "$NEW" ]
}

# What was chosen now, or else at the last install.
choose() {
  if [ -z "$TLS" ] && has_choices; then
    case "$(get_env_value TLS_MODE)" in
      own) TLS=own ;;
      self-signed) TLS=self-signed ;;
    esac
  fi
  if [ "$PROXY" = off ]; then
    PROXY=""
    OWN_SERVER=1
  fi
  if [ -z "${PROXY}${OWN_SERVER}" ] && [ "$TLS" != auto ] && has_choices; then
    PROXY="$(get_env_value BEHIND_PROXY)"
  fi
  if [ -n "$PROXY" ]; then
    PROXY="${PROXY/localhost/127.0.0.1}"
    [[ "$PROXY" =~ ^([0-9a-fA-F:.,/]+|docker:[a-zA-Z0-9][a-zA-Z0-9_.-]*)$ ]] ||
      fail "'${PROXY}' is not an address for --behind-proxy."
    [ "$TLS" != auto ] || fail "Leave out --auto-cert behind a proxy, which has the public certificate."
    TLS="${TLS:-self-signed}"
  fi
  TLS="${TLS:-auto}"
  # A proxy in front takes over the port that this server had so far.
  if [ -z "$PORT" ] && has_choices &&
    { [ -z "$PROXY" ] || [ -n "$(get_env_value BEHIND_PROXY)" ]; }; then 
    PORT="$(get_env_value HTTPS_PORT)"
  fi
  if [ -n "$PROXY" ]; then PORT="${PORT:-9443}"; else PORT="${PORT:-443}"; fi
  if ! [[ "$PORT" =~ ^[1-9][0-9]{0,4}$ ]] || [ "$PORT" -gt 65535 ] || [ "$PORT" = 80 ]; then
    fail "'${PORT}' cannot be used as the port."
  fi
  ADDRESS="$DOMAIN"
  # Behind a proxy people use the proxy's port, not this one.
  if [ "$PORT" != 443 ] && [ -z "$PROXY" ]; then ADDRESS="${DOMAIN}:${PORT}"; fi
}

check_certificate() {
  [ -r "$CERT" ] || fail "Cannot read the certificate ${CERT}."
  [ -r "$KEY" ] || fail "Cannot read the key ${KEY}."
  openssl x509 -in "$CERT" -noout 2> /dev/null || fail "${CERT} is not a certificate in PEM form."
  openssl x509 -in "$CERT" -noout -checkend 0 > /dev/null || fail "The certificate has expired."
  [[ "$(openssl x509 -in "$CERT" -noout -checkhost "$DOMAIN")" == *'does match'* ]] ||
    fail "The certificate is not for ${DOMAIN}."
  if [ "$(openssl x509 -in "$CERT" -noout -pubkey)" != "$(openssl pkey -in "$KEY" -pubout 2> /dev/null)" ]; then
    fail "The key does not belong to the certificate."
  fi
}

find_version() {
  VERSION="${VERSION:-}"
  local chosen="$VERSION"
  if [ -z "$VERSION" ]; then
    VERSION="$(curl -fsSI "${RELEASES}/latest" |
      tr -d '\r' | sed -n 's#^[Ll]ocation: .*/tag/##p')"
  fi
  [[ "$VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "Could not find the newest release on GitHub."
  # Those before it have no update.sh.
  if [ -n "$chosen" ] && [ "$(printf '%s\n' v1.1.5 "$VERSION" | sort -V | head -n 1)" != v1.1.5 ]; then
    fail "This installs v1.1.5 and newer. Older versions have a script of their own:" \
      "${RELEASES}/download/${VERSION}/install.sh"
  fi
}

# The files that go with this script: next to it in a copy of the code, or from the release.
get_files() {
  local here name from
  here="$(cd "$(dirname "${BASH_SOURCE[0]:-/nowhere/}")" 2> /dev/null && pwd)" || here=/nowhere
  mkdir -p "$INSTALL_DIR"
  for name in deploy/docker-compose.yml deploy/Caddyfile deploy/uninstall.sh deploy/update.sh scripts/upgrade-postgres.sh; do
    from="${here}/../${name}"
    if [ -f "${here}/docker-compose.yml" ] && [ -f "$from" ] && [ "$here" != "$INSTALL_DIR" ]; then
      cp "$from" "${INSTALL_DIR}/$(basename "$name").new"
    else
      curl -fsSL --retry 3 "${SOURCE}/${VERSION}/${name}" \
        -o "${INSTALL_DIR}/$(basename "$name").new" || fail "Could not download ${name} of ${VERSION}."
    fi
  done
  # Written over the old ones, since Caddy would not notice a new file in place of the one it has open.
  for name in docker-compose.yml Caddyfile uninstall.sh update.sh upgrade-postgres.sh; do
    cat "${INSTALL_DIR}/${name}.new" > "${INSTALL_DIR}/${name}"
    rm "${INSTALL_DIR}/${name}.new"
  done
}

# Read a KEY=value line without running the file as shell code.
get_env_value() {
  local line
  line="$(grep -E "^$1=" "$ENV_FILE" | tail -n 1 || true)"
  line="${line#*=}"
  if [[ "$line" =~ ^\"(.*)\"$ || "$line" =~ ^\'(.*)\'$ ]]; then line="${BASH_REMATCH[1]}"; fi
  printf '%s' "$line"
}

# Change or add one line and keep the others.
set_env_value() {
  TMP_ENV="$(mktemp "${ENV_FILE}.XXXXXX")"
  SET_KEY="$1" SET_VALUE="$2" awk '
    BEGIN { k = ENVIRON["SET_KEY"]; v = ENVIRON["SET_VALUE"] }
    index($0, k "=") == 1 { if (!done) print k "=" v; done = 1; next }
    { print }
    END { if (!done) print k "=" v }
  ' "$ENV_FILE" > "$TMP_ENV"
  mv "$TMP_ENV" "$ENV_FILE"
  TMP_ENV=""
}

write_settings() {
  # Both before there are settings, as with those somebody could start the server.
  if ! has_choices; then touch "$SETUP_MARK"; fi
  if [ -n "$RESTORE" ]; then
    # In one step and on the disk, so that not even a power cut leaves it without the place.
    echo "$RESTORE" > "${RESTORE_MARK}.new"
    sync "${RESTORE_MARK}.new"
    mv "${RESTORE_MARK}.new" "$RESTORE_MARK"
  fi
  if [ -f "$ENV_FILE" ]; then
    UPDATE=1
    chmod 600 "$ENV_FILE"
    local key
    for key in POSTGRES_PASSWORD API_TOKEN; do
      [ -n "$(get_env_value "$key")" ] || fail "${key} is missing in ${ENV_FILE}. Nothing was changed."
    done
    set_env_value DOMAIN "$DOMAIN"
    # Of a try before this one, only the passwords count, as the database may have been made with them.
    if [ -n "$NEW" ]; then UPDATE=0; fi
    if [ -n "$NOTHING_TO_MOVE" ]; then set_env_value BLOBS_PATH "${DATA_DIR:-drive_blobs}"; fi
  else
    UPDATE=0
    local name
    for name in "${POSTGRES_USER:-drive}" "${POSTGRES_DB:-opsdesk_drive}"; do
      [[ "$name" =~ ^[a-zA-Z_][a-zA-Z0-9_-]*$ ]] || fail "'${name}' cannot be used as a database name."
    done
    TMP_ENV="$(mktemp "${ENV_FILE}.XXXXXX")"
    # Hex needs no quoting here or in the database address.
    cat > "$TMP_ENV" <<EOF
# Made by install.sh. Holds passwords: do not share this file.
DOMAIN=${DOMAIN}
POSTGRES_USER=${POSTGRES_USER:-drive}
POSTGRES_PASSWORD=$(openssl rand -hex 32)
POSTGRES_DB=${POSTGRES_DB:-opsdesk_drive}
API_TOKEN=$(openssl rand -hex 32)
BLOBS_PATH=${DATA_DIR:-drive_blobs}
MAX_BLOB_BYTES=${MAX_BLOB_BYTES:-2097152}
GC_INTERVAL_SECS=${GC_INTERVAL_SECS:-3600}
GC_GRACE_SECS=${GC_GRACE_SECS:-604800}
UNFINISHED_UPLOAD_HOURS=${UNFINISHED_UPLOAD_HOURS:-48}
RUST_LOG=${RUST_LOG:-drive_server=info,tower_http=info}
EOF
    mv "$TMP_ENV" "$ENV_FILE"
    TMP_ENV=""
  fi
  set_env_value DRIVE_IMAGE "${DRIVE_IMAGE:-${IMAGE}:${VERSION}}"
  # An image given by hand may be of any version.
  if [ -n "${DRIVE_IMAGE:-}" ]; then set_env_value DRIVE_VERSION ""; else set_env_value DRIVE_VERSION "$VERSION"; fi
  if [ -n "$AUTO_UPDATE" ]; then set_env_value AUTO_UPDATE "$AUTO_UPDATE"; fi
  # The apps then know that nobody has to do anything.
  if can_update_itself; then set_env_value UPDATES_ITSELF true; else set_env_value UPDATES_ITSELF ""; fi
  if [ -n "$PHOTO_SEARCH" ]; then set_env_value PHOTO_SEARCH "$PHOTO_SEARCH"; fi
  if [ -n "$WEB_INTERFACE" ]; then set_env_value WEB_INTERFACE "$WEB_INTERFACE"; fi

  set_env_value HTTPS_PORT "$PORT"
  # Without a use for port 80, only this machine itself gets it, on any free port.
  if needs_port_80; then set_env_value HTTP_PUBLISH 80; else set_env_value HTTP_PUBLISH 127.0.0.1:0; fi

  if [ -n "$IPV6" ] && docker_has_ipv6 && ! proxy_is_here; then
    set_env_value ENABLE_IPV6 true
  else
    set_env_value ENABLE_IPV6 false
  fi
  set_env_value BEHIND_PROXY "$PROXY"
  set_env_value HTTPS_PUBLISH "$PORT"
  set_env_value PROXY_LINE ""
  if proxy_is_here; then
    # Docker shows connections from this machine as coming from its own network. Nobody else can
    # connect, so all private addresses can be believed.
    set_env_value HTTPS_PUBLISH "127.0.0.1:${PORT}"
    set_env_value PROXY_LINE "trusted_proxies static private_ranges"
  elif [ -n "$PROXY" ]; then
    set_env_value PROXY_LINE "trusted_proxies static ${PROXY//,/ }"
  fi
  # Also for whoever runs "docker compose" in this folder.
  set_env_value PROXY_NETWORK "$PROXY_NETWORK"
  if [ -n "$PROXY_NETWORK" ]; then
    cat > "${INSTALL_DIR}/docker-compose.proxy.yml" <<'EOF'
# Made by install.sh --behind-proxy docker:NAME. The proxy finds this server as "opsdesk-drive".
services:
  caddy:
    networks:
      opsdesk: {}
      proxy:
        aliases:
          - opsdesk-drive
networks:
  proxy:
    external: true
    name: ${PROXY_NETWORK}
EOF
  else
    rm -f "${INSTALL_DIR:?}/docker-compose.proxy.yml"
  fi
  write_data_file

  local certs="${INSTALL_DIR}/certs"
  mkdir -p "$certs"
  case "$TLS" in
    auto) set_env_value TLS_LINE "" ;;
    own)
      if [ -n "$CERT" ]; then
        install -m 600 "$CERT" "${certs}/cert.pem"
        install -m 600 "$KEY" "${certs}/key.pem"
      fi
      set_env_value TLS_LINE "tls /certs/cert.pem /certs/key.pem"
      ;;
    self-signed)
      # Kept for as long as the name stays the same, since the apps know it by its fingerprint.
      if [ ! -f "${certs}/self-${DOMAIN}.pem" ]; then
        local kind=DNS
        if [[ "$DOMAIN" =~ ^[0-9.]+$ ]]; then kind=IP; fi
        openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 7300 \
          -subj "/CN=OpsDesk Drive" -addext "subjectAltName=${kind}:${DOMAIN}" \
          -addext "basicConstraints=critical,CA:FALSE" \
          -keyout "${certs}/self-${DOMAIN}.key" -out "${certs}/self-${DOMAIN}.pem.new" 2> /dev/null
        mv "${certs}/self-${DOMAIN}.pem.new" "${certs}/self-${DOMAIN}.pem"
      fi
      set_env_value TLS_LINE "tls /certs/self-${DOMAIN}.pem /certs/self-${DOMAIN}.key"
      ;;
  esac
  set_env_value TLS_MODE "$TLS"

  prepare_data_dir
}

# The server gets a folder that was chosen as it is. Otherwise Docker would make an empty one when its
# disk is missing, and the server would go on without the files.
write_data_file() {
  local list=docker-compose.yml file="${INSTALL_DIR:?}/docker-compose.data.yml"
  if [ -n "$PROXY_NETWORK" ]; then list+=:docker-compose.proxy.yml; fi
  if [[ "$(get_env_value BLOBS_PATH)" == /* ]]; then
    list+=:docker-compose.data.yml
    cat > "$file" <<'EOF'
# Made by install.sh --data-dir. The server does not start while this folder is missing.
services:
  drive-server:
    volumes:
      - type: bind
        source: ${BLOBS_PATH}
        target: /data
        bind:
          create_host_path: false
EOF
  else
    rm -f "${INSTALL_DIR:?}/docker-compose.data.yml"
  fi
  # Also for whoever runs "docker compose" in this folder.
  if [ "$list" != docker-compose.yml ] || [ -n "$(get_env_value COMPOSE_FILE)" ]; then
    set_env_value COMPOSE_FILE "$list"
  fi
}

# The server runs as user 10001. Only the top folders, as there may be terabytes below them.
prepare_data_dir() {
  local blobs dir
  blobs="$(get_env_value BLOBS_PATH)"
  if [[ "$blobs" != */* ]]; then return 0; fi
  [[ "$blobs" == /* ]] || blobs="${INSTALL_DIR}/${blobs}"
  mkdir -p "${blobs}/blobs/tmp" || fail "Cannot make the folder ${blobs}."
  for dir in "$blobs" "${blobs}/blobs" "${blobs}/blobs/tmp"; do
    [ "$(stat -c '%u:%g' "$dir")" = 10001:10001 ] || chown 10001:10001 "$dir" ||
      fail "The server cannot get the folder ${blobs} for itself." \
        "If another machine shares it, let this one decide there who owns what."
  done
}

# Where the files are now, as this machine sees it. Nothing if there are none yet.
files_folder() {
  local blobs
  blobs="$(get_env_value BLOBS_PATH)"
  case "$blobs" in
    /*) echo "$blobs" ;;
    */*) echo "${INSTALL_DIR}/${blobs}" ;;
    *) docker volume inspect -f '{{.Mountpoint}}' "opsdesk-drive_${blobs:-drive_blobs}" 2> /dev/null || true ;;
  esac
}

# Looks at --data-dir before anything is changed.
check_data_dir() {
  MOVE_TO=""
  NOTHING_TO_MOVE=""
  local problem old
  DATA_DIR="$(full_path "$DATA_DIR")"
  if has_choices; then
    old="$(get_env_value BLOBS_PATH)"
    if [[ "$old" == /* ]] && [ ! -d "$old" ]; then
      # Never without the files, as it would look as if they were gone. Only a server that is not used yet has none.
      if [ ! -f "$SETUP_MARK" ] && ! restore_pending; then
        fail "The folder with your files is not there: ${old}" \
          "Is its disk connected? Nothing was changed. Your files are on that disk, so the drive waits for it."
      fi
      if [ -z "$DATA_DIR" ] || [ "$DATA_DIR" = "$old" ] || [ "$(in_use)" != no ]; then
        fail "The folder for the files is not there: ${old}" \
          "Is its disk connected? Nothing was changed." "To take another folder, add --data-dir."
      fi
      NOTHING_TO_MOVE=1
    elif [ -z "$DATA_DIR" ] || [ "$DATA_DIR" = "$old" ]; then
      DATA_DIR=""
      return 0
    else
      MOVE_TO="$DATA_DIR"
      old="$(files_folder)"
      if [ -n "$old" ] && [[ "$DATA_DIR/" == "$old"/* ]]; then
        fail "${DATA_DIR} is inside the folder where your files are now. Choose one outside of ${old}." \
          "Nothing was changed."
      fi
    fi
  else
    NOTHING_TO_MOVE=1
    if [ -z "$DATA_DIR" ] && [ "${BLOBS_PATH:-drive_blobs}" != drive_blobs ]; then DATA_DIR="$(full_path "$BLOBS_PATH")"; fi
    if [ -z "$DATA_DIR" ]; then return 0; fi
  fi
  problem="$(folder_problem "$DATA_DIR")"
  [ -z "$problem" ] || fail "$problem" "Nothing was changed."
  if [ -n "$BACKUP" ] && [[ "$BACKUP/" == "$DATA_DIR"/* || "$DATA_DIR/" == "$BACKUP"/* ]]; then
    fail "The files and their backup need two folders that are not inside each other, best on two disks."
  fi
}

# The files in a folder with their sizes, one in each line.
list_files() {
  (cd "$1" && find . -type f ! -name "$COPY_MARKER" -printf '%s %P\n' | LC_ALL=C sort)
}

# Whether everything in the first folder is in the second one too. There may be more, see is_our_folder.
is_all_there() {
  local lists
  lists="$(mktemp -d)"
  if list_files "$1" > "${lists}/from" && list_files "$2" > "${lists}/to" &&
    [ -z "$(LC_ALL=C comm -23 "${lists}/from" "${lists}/to")" ]; then
    rm -rf "$lists"
    return 0
  fi
  rm -rf "$lists"
  return 1
}

# Until it is started again. Docker would otherwise leave it off after a power cut in between.
turn_off() {
  OFF=1
  # Not before a backup is back, see settle_restore.
  if [ ! -f "$RESTORE_MARK" ]; then docker update --restart always "$(container drive-server)" > /dev/null 2>&1 || true; fi
  compose --progress quiet stop drive-server > /dev/null 2>&1 || fail "The server did not stop."
}

# Copies the files to the folder that was chosen. The old ones stay until somebody deletes them.
move_files() {
  MOVED_FROM=""
  if [ -z "$MOVE_TO" ]; then return 0; fi
  local from used free old
  old="$(get_env_value BLOBS_PATH)"
  from="$(files_folder)"
  if [ -n "$from" ]; then
    [ -d "$from" ] || fail "The folder with your files is not there: ${from}" "Is its disk connected?"
    used="$(du -sk "$from" | cut -f 1)"
    free="$(free_kb "$MOVE_TO")"
    if [ "$free" -lt $((used + used / 50 + 102400)) ]; then
      fail "There is not enough room in ${MOVE_TO}: $(size_text "$free") free, and your files need $(size_text "$used")."
    fi
    echo "==> Copying your files to ${MOVE_TO} ($(size_text "$used")). The drive is off until that is done..."
    turn_off
    if ! mkdir -p "$MOVE_TO" || ! echo "Not all files are here yet." > "${MOVE_TO}/${COPY_MARKER}"; then
      fail "Cannot write to ${MOVE_TO}."
    fi
    if ! cp -a "$from/." "$MOVE_TO/" || ! is_all_there "$from" "$MOVE_TO"; then
      fail "Not all files were copied. They stay where they were: ${from}" \
        "Run the same line again to go on."
    fi
    sync -f "$MOVE_TO"
    MOVED_FROM="$from"
    if [[ "$old" == */* ]]; then
      MOVED_DELETE="rm -rf ${from:?}/blobs ${from:?}/photo-model ${from:?}/people ${from:?}/database.txt"
    else
      MOVED_DELETE="docker volume rm opsdesk-drive_${old:-drive_blobs}"
    fi
  fi
  set_env_value BLOBS_PATH "$MOVE_TO"
  OFF=""
  rm -f "${MOVE_TO:?}/${COPY_MARKER:?}"
  write_data_file
  prepare_data_dir
}

data_line() {
  local dir
  dir="$(files_folder)"
  if [ -n "$dir" ]; then echo "Your encrypted files are in ${dir} ($(size_text "$(free_kb "$dir")") free)."; fi
  if [ -n "$MOVED_FROM" ]; then
    echo "The copy from before is still in ${MOVED_FROM}. When your files open fine in the app, delete it with:"
    echo "  ${MOVED_DELETE}"
  fi
  if [ -n "$PIECES_ASIDE" ]; then
    echo "The files that were there before are in ${PIECES_ASIDE} now ($(size_text "$(du -sk "$PIECES_ASIDE" | cut -f 1)")). This drive does not"
    echo "use them. Only if nobody needs that folder any more, for example to put a backup back, delete it with:"
    echo "  rm -rf ${PIECES_ASIDE}"
  fi
}

# Why backups cannot go into a folder. Says nothing if they can.
backup_problem() {
  local dir="$1"
  if ! [[ "$dir" =~ ^/[a-zA-Z0-9_./-]+$ ]]; then
    echo "Give the full path of the folder for backups, without spaces."
  elif [ -d "$dir" ] && [ -f "$ENV_FILE" ] && [ "$dir" = "$(full_path "$(get_env_value BACKUP_PATH)")" ]; then
    # The one that is used already stays.
    return 0
  elif [ -f "${dir}/${BACKUP_MARKER}" ] && is_whole_disk "$dir"; then
    # Also if the disk is at /mnt itself.
    return 0
  elif is_system_folder "$dir"; then
    echo "${dir} is for the system itself. Choose another folder, or connect the disk at one, such as /mnt/backup."
  elif [ ! -d "$dir" ]; then
    echo "The folder ${dir} does not exist. Connect the disk, make the folder on it, and run this again."
  elif [ ! -f "${dir}/${BACKUP_MARKER}" ] && [ -n "$(find "$dir" -mindepth 1 -maxdepth 1 ! -name lost+found -print -quit)" ] &&
    { ! is_whole_disk "$dir" || [ -e "${dir}/blobs" ] || [ -e "${dir}/databases" ] || [ -e "${dir}/people" ]; }; then
    echo "There is something in ${dir} already. Make an empty folder, such as ${dir}/opsdesk-backup, and choose that one."
  fi
}

# Something in the folder for backups that the server did not put there, if there is any.
others_in_backup() {
  find "$1" -mindepth 1 -maxdepth 1 ! -name "$BACKUP_MARKER" ! -name blobs ! -name databases ! -name people \
    ! -name lost+found -print -quit
}

# The disk has to be there before anything is changed.
check_backup() {
  local problem
  if [ -n "$RESTORE" ]; then
    RESTORE="$(full_path "${RESTORE%/}")"
    if [[ "$RESTORE" != s3://* ]] && { [ ! -f "${RESTORE}/${BACKUP_MARKER}" ] || [ ! -d "${RESTORE}/databases" ]; }; then
      fail "There is no OpsDesk Drive backup in ${RESTORE}."
    fi
    BACKUP="$(full_path "${BACKUP:-$RESTORE}")"
    [ "$BACKUP" = "$RESTORE" ] || fail "Restore first, and set another folder for backups afterwards."
  fi
  if [ -z "$BACKUP" ] || [ "$BACKUP" = off ]; then return 0; fi
  if [[ "$BACKUP" == s3://* ]]; then
    choose_bucket
    return 0
  fi
  BACKUP="$(full_path "$BACKUP")"
  problem="$(backup_problem "$BACKUP")"
  [ -z "$problem" ] || fail "$problem" "Nothing was changed."
}

s3_host() {
  sed 's#^[a-z]*://##; s#[:/].*##' <<< "${1,,}"
}

# What the server needs for a bucket: given, or known from before, or asked for.
choose_bucket() {
  BUCKET="${BACKUP#s3://}"
  BUCKET="${BUCKET%/}"
  if ! [[ "$BUCKET" =~ ^[a-zA-Z0-9][a-zA-Z0-9._-]+$ ]] || [[ "$BUCKET" == *..* ]]; then
    fail "Give the name of a bucket, such as s3://my-backup. Folders in it cannot be used."
  fi
  local key same=""
  if has_choices && [ "$(get_env_value BACKUP_S3_BUCKET)" = "$BUCKET" ]; then same=1; fi
  for key in BACKUP_S3_ENDPOINT BACKUP_S3_REGION BACKUP_S3_ACCESS_KEY BACKUP_S3_SECRET_KEY; do
    if [ -z "${!key:-}" ] && [ -n "$same" ]; then printf -v "$key" '%s' "$(get_env_value "$key")"; fi
  done
  complete_bucket
  if [ -f "$ENV_FILE" ] && [ -n "$(get_env_value S3_BUCKET)" ] &&
    [ "$(s3_host "$(get_env_value S3_ENDPOINT)")" = "$(s3_host "$BACKUP_S3_ENDPOINT")" ]; then
    echo "    WARNING: the files are on the same S3 server. If it breaks, both are gone. Better use another one."
  fi
}

# Asks for what is missing about the bucket.
complete_bucket() {
  local key
  if [ -z "${BACKUP_S3_ENDPOINT:-}" ] || [ -z "${BACKUP_S3_ACCESS_KEY:-}" ] || [ -z "${BACKUP_S3_SECRET_KEY:-}" ]; then
    has_terminal || fail "Set BACKUP_S3_ENDPOINT, BACKUP_S3_ACCESS_KEY and BACKUP_S3_SECRET_KEY for the bucket."
    exec 3< "$TERMINAL"
    echo ""
    echo "Your provider shows these when you make the bucket ${BUCKET} and a key for it."
    if [ -z "${BACKUP_S3_ENDPOINT:-}" ]; then
      ask "Its address, such as https://s3.example.com:"
      BACKUP_S3_ENDPOINT="$ANSWER"
    fi
    if [ -z "${BACKUP_S3_REGION:-}" ]; then
      ask "Its region (just Enter for us-east-1):"
      BACKUP_S3_REGION="$ANSWER"
    fi
    if [ -z "${BACKUP_S3_ACCESS_KEY:-}" ]; then
      ask "The access key:"
      BACKUP_S3_ACCESS_KEY="$ANSWER"
    fi
    if [ -z "${BACKUP_S3_SECRET_KEY:-}" ]; then
      ask_secret "The secret key (it is not shown while you type or paste it):"
      BACKUP_S3_SECRET_KEY="$ANSWER"
    fi
  fi
  BACKUP_S3_REGION="${BACKUP_S3_REGION:-us-east-1}"
  [[ "$BACKUP_S3_ENDPOINT" =~ ^https?://. ]] || fail "The address of the bucket has to start with https://."
  for key in BACKUP_S3_ENDPOINT BACKUP_S3_REGION BACKUP_S3_ACCESS_KEY BACKUP_S3_SECRET_KEY; do
    # In the settings they are in quotes, which a backslash at the end would leave open.
    if [[ "${!key}" == *[[:space:]\'\\]* ]]; then
      fail "The address, the region and both keys of the bucket have no spaces, quotes or backslashes." "Look at them once more."
    fi
  done
  if [[ "$BACKUP_S3_ENDPOINT" == http://* ]]; then
    echo "    WARNING: the way to ${BACKUP_S3_ENDPOINT} is not encrypted. Use this only in your own network."
  fi
}

# Before anything else is changed, as a wrong key is easily typed.
try_bucket() {
  if [ -z "$BUCKET" ]; then return 0; fi
  echo "==> Trying the bucket ${BUCKET}..."
  local said
  # The database need not run for this.
  until said="$(compose --progress quiet run --rm --no-deps -T drive-server backup-prepare 2>&1)"; do
    said="The bucket cannot be used: $(tail -n 1 <<< "$said" | sed 's/^Error: //; s/^"//; s/"$//')"
    if [ -n "$AUTOMATIC" ] || ! has_terminal; then
      fail "$said" "Check the address, the region, the name of the bucket and the key, and run this again."
    fi
    echo "$said" >&2
    echo "Type its address and key once more, or end this with Ctrl+C." >&2
    BACKUP_S3_ENDPOINT="" BACKUP_S3_REGION="" BACKUP_S3_ACCESS_KEY="" BACKUP_S3_SECRET_KEY=""
    complete_bucket
    write_bucket
    echo "==> Trying the bucket ${BUCKET}..."
  done
}

write_bucket() {
  local key
  for key in BACKUP_S3_ENDPOINT BACKUP_S3_REGION BACKUP_S3_ACCESS_KEY BACKUP_S3_SECRET_KEY; do
    # In these quotes nothing has a special meaning.
    set_env_value "$key" "'${!key}'"
  done
}

# Tells the server where backups go. It makes the first one as soon as it starts.
write_backup_settings() {
  if [ -n "${BACKUP_KEEP_DAYS:-}" ]; then set_env_value BACKUP_KEEP_DAYS "$BACKUP_KEEP_DAYS"; fi
  if [ -z "$BACKUP" ]; then return 0; fi
  # Only one of the two is used, and nothing stays of the one before. Docker would want its folder to be there.
  local key
  for key in BACKUP_DIR BACKUP_PATH BACKUP_S3_ENDPOINT BACKUP_S3_REGION BACKUP_S3_ACCESS_KEY BACKUP_S3_SECRET_KEY; do
    set_env_value "$key" ""
  done
  set_env_value BACKUP_S3_BUCKET "$BUCKET"
  if [ "$BACKUP" = off ]; then return 0; fi
  if [ -n "$BUCKET" ]; then
    write_bucket
    return 0
  fi
  local blobs
  blobs="${MOVE_TO:-$(get_env_value BLOBS_PATH)}"
  if [[ "$blobs" != /* ]]; then blobs="$(docker_folder)"; fi
  if [ "$(stat -c %d "$BACKUP")" = "$(stat -c %d "$(existing_part "$blobs")")" ]; then
    echo "    WARNING: ${BACKUP} is on the same disk as the files. If that disk breaks, both are gone."
  fi
  # On a disk with other things on it, only folders of its own become the server's.
  local own=("$BACKUP")
  if [ -n "$(others_in_backup "$BACKUP")" ]; then
    own=("${BACKUP}/blobs" "${BACKUP}/databases" "${BACKUP}/people")
    mkdir -p "${own[@]}" || fail "Cannot write to ${BACKUP}."
  fi
  # A shared folder may decide by itself who owns what; then writing is what counts.
  chown 10001:10001 "${own[@]}" 2> /dev/null || true
  if [ ! -f "${BACKUP}/${BACKUP_MARKER}" ]; then
    echo "OpsDesk Drive keeps its backups here. Without this file it makes none, because the disk is then probably not connected." \
      > "${BACKUP}/${BACKUP_MARKER}" || fail "Cannot write to ${BACKUP}."
  fi
  chmod 644 "${BACKUP}/${BACKUP_MARKER}" 2> /dev/null || true
  set_env_value BACKUP_PATH "$BACKUP"
  set_env_value BACKUP_DIR /backup
}

# Whether anybody has an account or files: yes, no, or nothing if the server does not say. It is about the database in
# use, or another one.
in_use() {
  local said="" running
  docker info > /dev/null 2>&1 || return 0
  # Nothing ran here so far.
  if ! docker volume inspect opsdesk-drive_pgdata > /dev/null 2>&1; then echo no; return 0; fi
  running="$(compose ps -q --status running postgres 2> /dev/null || true)"
  if [ -n "$running" ] || compose --progress quiet up -d --wait --quiet-pull postgres > /dev/null 2>&1; then
    # Without the folders and the bucket in the settings. They are not needed for this, and may be what is wrong.
    said="$(WITHOUT_FOLDERS=1 BLOBS_PATH="" BACKUP_PATH="" BACKUP_DIR="" BACKUP_S3_BUCKET="" \
      POSTGRES_DB="${1:-$(get_env_value POSTGRES_DB)}" \
      compose --progress quiet run --rm --no-deps -T drive-server in-use 2> /dev/null | tail -n 1 | tr -d '\r' || true)"
  fi
  # As it was.
  if [ -z "$running" ]; then compose --progress quiet stop postgres > /dev/null 2>&1 || true; fi
  case "$said" in yes | no) echo "$said" ;; esac
}

# Whether a backup still has to be put back. Nothing starts before it is settled what becomes of it: the server would be
# an empty one, and its owner would begin with a new account, which cannot open the files from before.
restore_pending() {
  [ -f "$RESTORE_MARK" ] && [ -f "$ENV_FILE" ]
}

# What may be done here at all, before anything is changed. Where somebody has an account or files, no new server is
# set up, and a backup only replaces them if somebody says so.
settle_restore() {
  local used place=""
  if restore_pending; then
    place="$(head -n 1 "$RESTORE_MARK")"
    if [ -n "$AUTOMATIC" ]; then
      echo "A backup still has to be put back here, so nothing is updated."
      exit 0
    fi
    [ -z "$NEW" ] || fail "A backup still has to be put back here." "Nothing was changed. Open this page again, and it asks what to do."
    if [ -n "$RESTORE" ] && [ -n "$NO_RESTORE" ]; then fail "Give either --restore-from or --without-restore."; fi
  else
    NO_RESTORE=""
    [ "$RESTORE" != same ] || fail "No backup has to be put back here." "Nothing was changed."
    if [ ! -f "$ENV_FILE" ] || [ -z "${NEW}${RESTORE}" ]; then return 0; fi
  fi

  used="$(in_use)"
  [ -n "$used" ] || fail "There is a server here already, and it does not say whether somebody uses it." \
    "Nothing was changed. What its database says: docker logs --tail 20 opsdesk-drive-postgres-1"
  if ! restore_pending; then
    [ "$used" = no ] || fail "Somebody uses this server already. It is not set up anew, and no backup is put in its place." "Nothing was changed."
    return 0
  fi
  if [ -n "$NO_RESTORE" ]; then
    if [ "$used" = no ]; then
      EMPTY=1
      # The new drive keeps out of the backup of the one before.
      BACKUP="${BACKUP:-off}"
    fi
    return 0
  fi
  if [ -z "$RESTORE" ] && [ "$used" = yes ]; then
    fail "A backup still has to be put back here, but the drive is not empty: a part of the backup is back, or somebody used it since then." \
      "Nothing was changed." "To go on with what is there, add --without-restore." \
      "To put the backup in its place, add --restore-from same."
  fi
  if [ -z "$RESTORE" ] || [ "$RESTORE" = same ]; then RESTORE="$place"; fi
  [ -n "$RESTORE" ] || fail "A backup still has to be put back here, but it is not known any more from where." \
    "Nothing was changed." "Add --restore-from with its place, or --without-restore to do without it."
}

# What the newest backup in a folder needs, from its lists of pieces. Each piece has 40 bytes there, and its size is the
# third number of 8 bytes. See crates/drive-server/src/backup.rs.
backup_kb() {
  local place list newest
  for place in "$1" "$1"/people/*; do
    newest=""
    for list in "$place"/databases/*/blobs.list; do
      if [ -f "${list%/*}/backup.json" ]; then newest="$list"; fi
    done
    if [ -n "$newest" ]; then cat "$newest"; fi
  done | od -An -v -t u8 -w40 | awk '{ sum += $3 } END { printf "%.0f\n", sum / 1024 }'
}

# Before a backup is put back, as it would break off after hours otherwise. How large one in a bucket is, nobody knows yet.
check_room() {
  if [ -z "$RESTORE" ] || [[ "$RESTORE" == s3://* ]]; then return 0; fi
  local to="$DATA_DIR" need free there=0
  if [ -z "$to" ] && [ -f "$ENV_FILE" ]; then
    if [ -n "$(get_env_value S3_BUCKET)" ]; then return 0; fi
    to="$(files_folder)"
  fi
  to="${to:-$(docker_folder)}"
  need="$(backup_kb "$RESTORE")"
  free="$(free_kb "$to")"
  if [ -d "${to}/blobs" ]; then there="$(du -sk "${to}/blobs" | cut -f 1)"; fi
  if [ $((free + there)) -lt $((need + need / 50 + 102400)) ]; then
    fail "There is not enough room for the backup in ${to}: $(size_text "$free") free, and it needs $(size_text "$need")." \
      "Nothing was changed." "Choose a folder on a larger disk with --data-dir."
  fi
}

# Puts a backup into a database of its own, beside the one in use. That one is only replaced when all of the backup is
# back, or if it is empty. So nothing is lost if this breaks off, at whatever moment.
restore_backup() {
  echo "==> Putting the backup back. This takes as long as copying all files..."
  local name new old used reason log="${INSTALL_DIR}/start.log"
  name="$(get_env_value POSTGRES_DB)"
  new="${name}_restored"
  old="${name}_$(date +%Y%m%d_%H%M%S)"
  compose --progress quiet stop drive-server > /dev/null 2>&1 || true
  compose --progress quiet up -d --wait --quiet-pull postgres > /dev/null 2>&1 || fail "The database did not start."
  used="$(in_use)"
  # One that a try before has left is only of use as long as it is empty.
  if [ "$(in_use "$new")" != no ] && { ! sql "DROP DATABASE IF EXISTS \"${new}\"" || ! sql "CREATE DATABASE \"${new}\""; }; then
    fail "There is no room for the database of the backup. Is the disk full?" "The drive stays off. The backup is as it was."
  fi
  reason=""
  if ! POSTGRES_DB="$new" compose --progress quiet run --rm --no-deps -T drive-server restore 2>&1 | tee "$log"; then
    reason="$(grep '^Error: ' "$log" | tail -n 1 | sed 's/^Error: //; s/^"//; s/"$//' || true)"
    reason="${reason:-see above}"
    if [ "$used" != no ]; then
      fail "The backup was not put back: ${reason}" "What was there before is as it was. The drive stays off until you decide." \
        "To go on with what is there, add --without-restore. To try again, add --restore-from same, or another place."
    elif [ "$(in_use "$new")" != yes ]; then
      fail "The backup was not put back: ${reason}" "The drive stays off until you decide. The backup is as it was." \
        "Run the same line again to try it once more, or add --restore-from with another place." \
        "To begin with an empty drive instead, add --without-restore."
    fi
  fi
  # Both at once, so that there is always one of this name.
  sql "ALTER DATABASE \"${name}\" RENAME TO \"${old}\"; ALTER DATABASE \"${new}\" RENAME TO \"${name}\"" ||
    fail "The database of the backup could not be put in place." "The drive stays off. Run the same line again."
  if [ "$used" = no ]; then
    sql "DROP DATABASE \"${old}\"" || true
  else
    echo "    The database from before is kept in PostgreSQL, as ${old}."
  fi
  [ -z "$reason" ] || fail "Only a part of the backup was put back: ${reason}" \
    "The drive stays off until you decide. The backup is as it was." \
    "To go on with what is back, add --without-restore. To try again, add --restore-from same, or another place."
}

# An empty drive begins with an empty folder. The server deletes no pieces that it does not know, so those of a backup
# that was given up would stay for ever, and it would not clean up after itself either. Nor are they deleted here.
put_pieces_aside() {
  local dir one
  dir="$(files_folder)"
  if [ -z "$dir" ] || [ -z "$(find "${dir}/blobs" "${dir}/people" -type f -print -quit 2> /dev/null || true)" ]; then return 0; fi
  PIECES_ASIDE="${dir}/before-$(date +%Y%m%d-%H%M%S)"
  mkdir "$PIECES_ASIDE"
  for one in blobs people; do
    if [ -e "${dir}/${one}" ]; then mv "${dir}/${one}" "${PIECES_ASIDE}/" || fail "Cannot move ${dir}/${one}."; fi
  done
  prepare_data_dir
}

compose() {
  local files=(-f "${INSTALL_DIR}/docker-compose.yml")
  if [ -n "$PROXY_NETWORK" ]; then files+=(-f "${INSTALL_DIR}/docker-compose.proxy.yml"); fi
  if [ -f "${INSTALL_DIR}/docker-compose.data.yml" ] && [ -z "${WITHOUT_FOLDERS:-}" ]; then
    files+=(-f "${INSTALL_DIR}/docker-compose.data.yml")
  fi
  docker compose -p opsdesk-drive --project-directory "$INSTALL_DIR" --env-file "$ENV_FILE" "${files[@]}" "$@"
}

# A Caddy or PostgreSQL that did not work here stays out of an update too. update.sh writes them down, and tries them
# by themselves.
leave_out_broken() {
  local name id image new
  if [ -n "${SAME_VERSION:-}" ] || [ ! -s "${INSTALL_DIR}/images-tried" ]; then return 0; fi
  for name in postgres caddy; do
    id="$(container "$name")"
    if [ -z "$id" ]; then continue; fi
    image="$(docker inspect -f '{{.Config.Image}}' "$id")"
    new="$(docker image inspect -f '{{.Id}}' "$image" 2> /dev/null || true)"
    if [ -n "$new" ] && grep -qF -- "$new" "${INSTALL_DIR}/images-tried"; then
      docker tag "$(docker inspect -f '{{.Image}}' "$id")" "$image"
    fi
  done
}

# Before the drive is turned off for it. The indexes are not in the copy.
check_copy_room() {
  local need free
  need="$(compose exec -T postgres psql -U "$(get_env_value POSTGRES_USER)" -d "$(get_env_value POSTGRES_DB)" -Atc \
    "SELECT (SUM(pg_table_size(oid)) / 1024)::BIGINT FROM pg_class WHERE relkind = 'r'" 2> /dev/null | tr -d '\r' || true)"
  free="$(free_kb "${INSTALL_DIR}/backup")"
  if [[ "$need" =~ ^[0-9]+$ ]] && [ "$free" -lt $((need + 102400)) ]; then
    fail "There is not enough room to save a copy of the database first: $(size_text "$free") free, and it can need $(size_text "$need")." \
      "Make room on the disk of ${INSTALL_DIR}, and run this again."
  fi
}

start() {
  compose config --quiet
  echo "==> Downloading ${VERSION}..."
  # An image given by hand may only exist on this machine.
  local services=(postgres caddy)
  # Those that update.sh wants to have newer, which may be only one of the two.
  if [ -n "${SAME_VERSION:-}" ]; then read -ra services <<< "$SAME_VERSION"; fi
  if [ -z "${DRIVE_IMAGE:-}" ]; then services+=(drive-server); fi
  compose --progress quiet pull -q "${services[@]}" ||
    fail "Could not download the server." "A release needs a few minutes to be complete. Try again soon."
  leave_out_broken

  try_bucket
  local save="" dump
  # While it is about a backup, there is nothing to save yet, and nothing to start again if something fails.
  if [ "$UPDATE" = 1 ] && [ -z "${RESTORE}${NO_RESTORE}" ] && [ -n "$(compose ps -q --status running postgres)" ]; then
    save=1
    check_copy_room
  fi
  # From here on, going back is more than putting the files back.
  if [ -n "$UNDO" ]; then UNDO=all; fi
  if [ -n "$save" ]; then
    echo "==> Saving a copy of the database. The drive is off for a moment..."
    dump="${INSTALL_DIR}/backup/before-${VERSION}-$(date +%Y%m%d-%H%M%S).dump"
    mkdir -p "${INSTALL_DIR}/backup"
    # Off already, so that nothing is missing in the copy.
    turn_off
    compose exec -T postgres pg_dump -U "$(get_env_value POSTGRES_USER)" -Fc \
      "$(get_env_value POSTGRES_DB)" > "$dump" || {
      # Half a copy is of no use, and going back needs the room.
      rm -f "$dump" || true
      fail "The database could not be saved." "Is the disk of ${INSTALL_DIR} full?"
    }
    if [ -n "$UNDO" ]; then echo "$dump" > "${BEFORE}/dump"; fi
    echo "    ${dump}"
  fi
  move_files
  settle_network

  echo "==> Starting..."
  STARTED=1
  # Does nothing unless the database is from an older PostgreSQL.
  COMPOSE_PROJECT_NAME=opsdesk-drive COMPOSE_ENV_FILES="$ENV_FILE" \
    bash "${INSTALL_DIR}/upgrade-postgres.sh" "$INSTALL_DIR" > "${INSTALL_DIR}/start.log" 2>&1 || {
    cat "${INSTALL_DIR}/start.log" >&2
    fail "The database could not be moved to the new PostgreSQL."
  }
  if [ -n "$RESTORE" ]; then restore_backup; fi
  if [ -n "$EMPTY" ]; then put_pieces_aside; fi
  rm -f "$RESTORE_MARK"
  OFF=""
  if ! start_all 2> "${INSTALL_DIR}/start.log"; then
    cat "${INSTALL_DIR}/start.log" >&2
    fail "The server did not start."
  fi
  rm -f "${INSTALL_DIR}/start.log"
}

# Docker cannot switch IPv6 on or off under running containers without losing their names. The data is in
# volumes and stays.
settle_network() {
  local network
  network="$(docker network inspect -f '{{.EnableIPv6}}' opsdesk-drive_opsdesk 2> /dev/null || true)"
  if [ -n "$network" ] && [ "$network" != "$(get_env_value ENABLE_IPV6)" ]; then
    compose --progress quiet down
  fi
}

# The container of one part of the server, also one that is stopped.
container() {
  docker ps -aq --filter label=com.docker.compose.project=opsdesk-drive \
    --filter "label=com.docker.compose.service=$1" | head -n 1
}

start_all() {
  local again=()
  # Containers keep the DNS settings they were made with.
  if [ -n "$PRIVATE_DNS" ]; then again=(--force-recreate); fi
  compose --progress quiet up -d --quiet-pull "${again[@]}" drive-server || return 1
  # As it is in docker-compose.yml, after turn_off.
  docker update --restart unless-stopped "$(container drive-server)" > /dev/null || true
  wait_for_server || return 1
  compose --progress quiet up -d --quiet-pull "${again[@]}" caddy || return 1
  # Takes in a changed Caddyfile or certificate.
  compose exec -T caddy caddy reload --force --config /etc/caddy/Caddyfile > /dev/null 2>&1 || true
}

# On a large drive, a new version can need minutes for its tables. So it only has failed if it ends by itself,
# or after a quarter of an hour.
wait_for_server() {
  local id restarts health
  id="$(container drive-server)"
  for _ in $(seq 900); do
    read -r restarts health <<< "$(docker inspect -f '{{.RestartCount}} {{.State.Health.Status}}' "$id")"
    if [ "$health" = healthy ]; then return 0; fi
    if [ "${restarts:-0}" -ge 3 ]; then break; fi
    sleep 1
  done
  echo "--- What the server says ---" >&2
  compose logs --no-log-prefix --tail 5 drive-server 2>&1 | cut -c1-400 >&2 || true
  return 1
}

# By hand, as it starts again by itself otherwise. An update that was cut off only leaves it off, and is done again.
is_turned_off() {
  [ ! -f "${BEFORE}/images" ] &&
    [ "$(docker inspect -f '{{.State.Status}}' "$(container caddy)" 2> /dev/null || true)" = exited ]
}

# Keeps what an update changes, so that one that does not work can be undone. Only for a server that runs, as
# there is nothing to go back to otherwise.
remember() {
  if ! has_choices || [ -n "${RESTORE}${NO_RESTORE}" ]; then return 0; fi
  local name id
  if [ -f "${BEFORE}/images" ]; then
    # After one that was cut off, such as by a power cut. The database stays as it is, since people may have gone
    # on with the old version.
    put_files_back
    if [ -f "${BEFORE}/answered" ] && ! answers_as_set; then
      # So what runs now may be what did not work. The images from before are still the ones to go back to.
      rm -f "${BEFORE}/dump"
      ANSWERED=1
      UNDO=files
      return 0
    fi
  fi
  id="$(container drive-server)"
  if [ -z "$id" ] || [ "$(docker inspect -f '{{.State.Health.Status}}' "$id")" != healthy ]; then return 0; fi
  rm -rf "${BEFORE:?}"
  mkdir "$BEFORE"
  for name in "${CHANGED_FILES[@]}"; do
    if [ -f "${INSTALL_DIR}/${name}" ]; then cp -p "${INSTALL_DIR}/${name}" "${BEFORE}/"; fi
  done
  if [ -d "${INSTALL_DIR}/certs" ]; then cp -a "${INSTALL_DIR}/certs" "${BEFORE}/"; fi
  # Names of their own keep the images from being replaced by newer ones.
  for name in postgres drive-server caddy; do
    id="$(container "$name")"
    if [ -z "$id" ]; then continue; fi
    docker tag "$(docker inspect -f '{{.Image}}' "$id")" "opsdesk-drive-before:${name}" ||
      fail "Docker could not keep the version that runs now. Nothing was changed."
    echo "${name} $(docker inspect -f '{{.Config.Image}}' "$id")" >> "${BEFORE}/images"
  done
  ANSWERED=""
  if answers_as_set; then
    ANSWERED=1
    touch "${BEFORE}/answered"
  fi
  UNDO=files
}

# Whether it answers over HTTPS with the settings in use, which may not be the ones just chosen.
answers_as_set() {
  local DOMAIN PORT TLS
  DOMAIN="$(get_env_value DOMAIN)"
  PORT="$(get_env_value HTTPS_PORT)"
  PORT="${PORT:-443}"
  TLS="$(get_env_value TLS_MODE)"
  for _ in $(seq "${1:-3}"); do
    if [[ "$(local_curl -f "https://${DOMAIN}:${PORT}/healthz" 2> /dev/null)" == *'"ok"'* ]]; then return 0; fi
    sleep 2
  done
  return 1
}

put_files_back() {
  local name
  for name in "${CHANGED_FILES[@]}"; do
    if [ ! -f "${BEFORE}/${name}" ]; then
      rm -f "${INSTALL_DIR:?}/${name}"
    elif [ "$name" = .env ]; then
      # In one step, as it holds the passwords.
      cp -p "${BEFORE}/.env" "${ENV_FILE}.back" && mv "${ENV_FILE}.back" "$ENV_FILE" || return 1
    else
      cat "${BEFORE}/${name}" > "${INSTALL_DIR}/${name}" || return 1
    fi
  done
  if [ -d "${BEFORE}/certs" ]; then cp -a "${BEFORE}/certs/." "${INSTALL_DIR}/certs/" || return 1; fi
}

# Undoes an update. The copy of the database was made when the server was off already, and nobody could reach
# the new version, so nothing is lost.
go_back() {
  local everything="" name image old_database
  if [ "$UNDO" = all ]; then everything=1; fi
  UNDO=""
  echo "" >&2
  echo "==> Undoing it..." >&2
  old_database="$(sed -n 's/^postgres //p' "${BEFORE}/images")"
  if [ -n "$everything" ]; then
    for name in caddy drive-server; do docker stop -t 30 "$(container "$name")" > /dev/null 2>&1 || true; done
    # The files of the database stay with the PostgreSQL that they were moved to.
    name="$(container postgres)"
    if [ -n "$name" ] && [ "$(docker inspect -f '{{.Config.Image}}' "$name")" != "$old_database" ]; then
      cp -p "${INSTALL_DIR}/docker-compose.yml" "${BEFORE}/docker-compose.yml"
      old_database=""
    fi
  fi
  put_files_back || return 1
  PROXY_NETWORK="$(get_env_value PROXY_NETWORK)"
  PRIVATE_DNS=""
  while read -r name image; do
    if [ "$name" = postgres ] && [ -z "$old_database" ]; then continue; fi
    docker tag "opsdesk-drive-before:${name}" "$image" || true
  done < "${BEFORE}/images"
  if [ -n "$everything" ]; then
    settle_network || true
    compose --progress quiet up -d --wait --quiet-pull postgres > /dev/null 2>&1 || true
    # Without it, the database is as the new version left it, which may do as well.
    if [ -f "${BEFORE}/dump" ] && ! put_tables_back "$(cat "${BEFORE}/dump")"; then
      echo "    The copy of the database could not be put back." >&2
    fi
    if ! start_all || { [ -n "$ANSWERED" ] && ! answers_as_set 20; }; then
      echo "ERROR: The version from before does not run either." >&2
      echo "  Its settings are in ${BEFORE}. The database from before the update is $(cat "${BEFORE}/dump" 2> /dev/null)" >&2
      return 1
    fi
  fi
  forget
  if [ -n "$MOVED_FROM" ]; then echo "Your files are where they were. You can delete the copy in ${MOVE_TO}." >&2; fi
  echo "The update was undone. $(get_env_value DRIVE_VERSION) runs as before, and nothing is lost." >&2
}

# One thing to do for PostgreSQL, outside of the database of the drive.
sql() {
  compose exec -T -e PGOPTIONS="-c client_min_messages=warning" postgres \
    psql -U "$(get_env_value POSTGRES_USER)" -d postgres -v ON_ERROR_STOP=1 -qc "$1" > /dev/null
}

# Into a database of its own first, so that the one there stays if this fails.
put_tables_back() {
  local user name
  user="$(get_env_value POSTGRES_USER)"
  name="$(get_env_value POSTGRES_DB)"
  sql "DROP DATABASE IF EXISTS \"${name}_before\"" && sql "CREATE DATABASE \"${name}_before\"" &&
    compose exec -T postgres pg_restore -U "$user" -d "${name}_before" --exit-on-error < "$1" &&
    sql "ALTER DATABASE \"${name}\" RENAME TO \"${name}_undone\"; ALTER DATABASE \"${name}_before\" RENAME TO \"${name}\"" &&
    sql "DROP DATABASE \"${name}_undone\""
}

# What was kept for going back. Not before the new version answers, or the old one is back.
forget() {
  local id kept
  kept="$(docker image ls -q --no-trunc opsdesk-drive-before 2> /dev/null | sort -u || true)"
  rm -rf "${BEFORE:?}"
  docker image rm opsdesk-drive-before:postgres opsdesk-drive-before:drive-server opsdesk-drive-before:caddy \
    > /dev/null 2>&1 || true
  # Docker keeps what it once downloaded also without a name. It refuses to delete what still runs.
  for id in $kept; do
    if [ "$(docker image inspect -f '{{len .RepoTags}}' "$id" 2> /dev/null || true)" = 0 ]; then
      docker image rm "$id" > /dev/null 2>&1 || true
    fi
  done
}

# With an update every few days, nothing may pile up: the image in use and the newest five copies of the
# database stay.
tidy() {
  local old
  while read -r old; do
    # Docker keeps those that something else uses.
    if [ "$old" != "${IMAGE}:${VERSION}" ]; then docker image rm "$old" > /dev/null 2>&1 || true; fi
  done <<< "$(docker image ls --format '{{.Repository}}:{{.Tag}}' "$IMAGE" | grep -v '<none>' || true)"
  if [ ! -d "${INSTALL_DIR}/backup" ]; then return 0; fi
  find "${INSTALL_DIR}/backup" -maxdepth 1 -name 'before-*.dump' -printf '%T@ %p\n' |
    sort -rn | tail -n +6 | cut -d ' ' -f 2- | while read -r old; do rm -f "$old"; done
}

# An image given by hand has no newer version to go to.
can_update_itself() {
  [ "$(get_env_value AUTO_UPDATE)" != off ] && [ -z "${DRIVE_IMAGE:-}" ] && [ -d /run/systemd/system ]
}

# The timer that looks for a new version every night, not at the same minute on all servers.
set_timer() {
  local unit="${UNIT_DIR}/opsdesk-drive-update"
  if ! can_update_itself; then
    if [ -f "${unit}.timer" ]; then
      systemctl disable -q --now opsdesk-drive-update.timer || true
      rm -f "${unit}.timer" "${unit}.service"
      systemctl daemon-reload || true
    fi
    return 0
  fi
  cat > "${unit}.service" <<EOF
# Made by OpsDesk Drive's install.sh. --no-auto-update takes it away.
[Unit]
Description=Update of the OpsDesk Drive server
Wants=network-online.target
After=network-online.target docker.service

[Service]
Type=oneshot
Environment=INSTALL_DIR=${INSTALL_DIR}
ExecStart=/bin/bash ${INSTALL_DIR}/update.sh
# An update that has begun is finished, also when the machine is being shut down. Only update.sh is asked to
# stop, which knows that, and not the programs that it started.
KillMode=mixed
TimeoutStopSec=3min
EOF
  cat > "${unit}.timer" <<'EOF'
# Made by OpsDesk Drive's install.sh. --no-auto-update takes it away.
[Unit]
Description=Looks for a new version of the OpsDesk Drive server every night

[Timer]
OnCalendar=*-*-* 03:00
RandomizedDelaySec=2h
# After a night when the machine was off.
Persistent=true

[Install]
WantedBy=timers.target
EOF
  chmod 644 "${unit}.service" "${unit}.timer"
  systemctl daemon-reload && systemctl enable -q --now opsdesk-drive-update.timer ||
    echo "    The timer for updates could not be started. Run the setup line for each update."
}

# The files with which the apps find photos by what they show. Everything else works without them, so
# trouble here does not stop anything.
get_photo_model() {
  if [ "$(get_env_value PHOTO_SEARCH)" = off ]; then return 0; fi
  local mark="/data/photo-model/version-${MODEL_VERSION}" dir hash name
  # There is no program in the container that could look.
  if compose cp "drive-server:$mark" - > /dev/null 2>&1; then return 0; fi
  echo "==> Getting the files for photo search (390 MB)..."
  dir="${INSTALL_DIR}/photo-model"
  mkdir -p "$dir"
  while read -r hash name; do
    if [ -f "${dir}/${name}" ] && sha256sum --status -c - <<< "${hash}  ${dir}/${name}"; then continue; fi
    # Goes on where an earlier attempt stopped.
    if ! curl -fsSL --retry 3 -C - "${MODEL_URL}/${name}" -o "${dir}/${name}" ||
      ! sha256sum --status -c - <<< "${hash}  ${dir}/${name}"; then
      rm -rf "$dir"
      echo "    That did not work, so the apps cannot find photos by what they show yet."
      echo "    Everything else works. Run this again later to try once more."
      return 0
    fi
  done <<< "$MODEL_FILES"
  touch "${dir}/version-${MODEL_VERSION}"
  # The server reads them as another user.
  chmod 755 "$dir"
  chmod 644 "$dir"/*
  if ! compose cp "$dir" drive-server:/data/ > /dev/null 2>&1; then
    echo "    They could not be put in place. Is the disk full? Everything else works."
  fi
  rm -rf "$dir"
}

# To this machine itself, since some routers do not lead back in. The certificate is checked in full,
# just as the apps do; one made here has to be exactly that one.
local_curl() {
  local trust=()
  if [ "$TLS" = self-signed ]; then trust=(--cacert "${INSTALL_DIR}/certs/self-${DOMAIN}.pem"); fi
  curl -sS --connect-timeout 5 --max-time 10 --noproxy '*' "${trust[@]}" \
    --connect-to "${DOMAIN}:${PORT}:${LOCAL:-127.0.0.1}:${PORT}" \
    --connect-to "${DOMAIN}:80:${LOCAL:-127.0.0.1}:80" "$@"
}

fingerprint() {
  openssl x509 -in "${INSTALL_DIR}/certs/self-${DOMAIN}.pem" -noout -fingerprint -sha256 |
    sed 's/.*=//; s/://g' | tr 'A-F' 'a-f' | sed 's/..../& /g; s/ $//'
}

check_https() {
  echo "==> Waiting for the certificate and a first answer over HTTPS..."
  local answer="" healthy="" plain
  # If it did not answer before either, the new version is not to blame.
  if [ -n "$UNDO" ] && [ -z "$ANSWERED" ]; then
    UNDO=""
    rm -rf "${BEFORE:?}"
  fi
  for _ in $(seq "${WAIT_TRIES:-60}"); do
    if answer="$(local_curl -f "https://${DOMAIN}:${PORT}/healthz" 2>&1)" && [[ "$answer" == *'"ok"'* ]]; then
      healthy=1
      # From here on people use it, so there is no way back.
      UNDO=""
      forget
      rm -f "$SETUP_MARK"
      break
    fi
    sleep 3
  done
  if [ -z "$healthy" ]; then
    echo "--- What the web server says ---" >&2
    compose logs --no-log-prefix --tail 200 caddy 2>&1 | grep -E '"level":"(error|warn)"' | tail -n 8 | cut -c1-400 >&2 || true
    compose ps >&2 || true
    if [ "$TLS" = self-signed ]; then
      fail "The server does not answer over HTTPS." "$answer"
    elif [ "$TLS" = own ]; then
      fail "There is no trusted HTTPS connection, so the server is not ready to use." "$answer" \
        "Your own certificate must come from an authority that phones and PCs trust, and its file must" \
        "include the certificates in between."
    fi
    local then=("It keeps trying by itself; run this again to check." \
      "Until then nobody can sign in, as plain HTTP is never used.")
    if [ -n "$UNDO" ]; then then=(); fi
    fail "There is no valid certificate yet, so the server is not ready to use." "$answer" \
      "Usually ports 80 and ${PORT} are not open from the internet: check the firewall of the machine," \
      "your provider and your router." "${then[@]}"
  fi

  if [ -n "$IPV6" ] && ! proxy_is_here; then
    answer="$(LOCAL="[${IPV6}]" local_curl -f "https://${DOMAIN}:${PORT}/healthz" 2>&1)" ||
      fail "The server does not answer over IPv6 (${IPV6})." "$answer"
  fi

  if ! needs_port_80; then return 0; fi
  plain="$(local_curl -o /dev/null -w '%{http_code} %{redirect_url}' "http://${DOMAIN}/healthz" || true)"
  [[ "$plain" == 30[18]" https://${ADDRESS}/"* ]] ||
    fail "Port 80 answers without sending visitors to HTTPS (${plain})."
}

# What a Caddy in a container needs. The certificate is in the text, as the container cannot read our files.
caddy_block() {
  cat <<EOF
${DOMAIN} {
	reverse_proxy https://opsdesk-drive:${PORT} {
		header_up Host {host}
		transport http {
			tls_server_name ${DOMAIN}
			tls_trust_pool inline {
				trust_der $(openssl x509 -in "${INSTALL_DIR}/certs/$(certificate_file)" -outform DER | base64 | tr -d '\n')
			}
		}
	}
}
EOF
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

# Adds the lines to a Caddy in a container, if the person agrees. Fails if that is left to them.
add_to_caddy() {
  local container="${PROXY#docker:}" inside=/etc/caddy/Caddyfile file block copy reason
  file="$(host_path "$container" "$inside")"
  if [ ! -f "$file" ] || ! docker exec "$container" caddy version > /dev/null 2>&1; then return 1; fi
  if [[ "$(docker inspect -f '{{json .Config.Cmd}}' "$container")" != *"$inside"* ]]; then return 1; fi
  block="$(caddy_block)"
  if grep -qE "(^|[[:space:],/])${DOMAIN//./\\.}([[:space:],:{]|\$)" "$file"; then
    # From an earlier time, unless it is something of their own, or for another port.
    grep -qF "$(grep trust_der <<< "$block")" "$file" && grep -qF "https://opsdesk-drive:${PORT} {" "$file"
    return
  fi
  if [ -z "$EDIT_PROXY" ]; then
    has_terminal || return 1
    [ -n "$GUIDED" ] || exec 3< "$TERMINAL"
    cat <<EOF
OpsDesk Drive runs. The last step is that Caddy, in the container '${container}', passes on ${DOMAIN}.
It needs these lines at the end of ${file}:

${block}

EOF
    agree "Shall they be added now? Caddy checks them first, and a copy of the file is kept." || return 1
  fi
  copy="${file}.before-opsdesk-$(date +%Y%m%d-%H%M%S)"
  cp -p "$file" "$copy" || return 1
  # Added to the same file, since the container would not notice a new one in its place.
  printf '\n%s\n' "$block" >> "$file" || return 1
  if ! reason="$(docker exec "$container" caddy validate --config "$inside" 2>&1)" ||
    ! reason="$(docker exec "$container" caddy reload --config "$inside" 2>&1)"; then
    cat "$copy" > "$file"
    docker exec "$container" caddy reload --config "$inside" > /dev/null 2>&1 || true
    echo ""
    echo "Caddy did not accept the lines, so its file is as it was before. It said:"
    tail -n 3 <<< "$reason" | cut -c1-400
    echo ""
    return 1
  fi
  echo "==> Waiting for the certificate of ${DOMAIN}..."
  local answer=""
  for _ in $(seq "${WAIT_TRIES:-60}"); do
    answer="$(curl -sS -f --connect-timeout 5 --max-time 10 --noproxy '*' \
      --resolve "${DOMAIN}:443:127.0.0.1" "https://${DOMAIN}/healthz" 2>&1 || true)"
    if [[ "$answer" == *'"ok"'* ]]; then return 0; fi
    sleep 3
  done
  fail "The lines are in place, but https://${DOMAIN} does not answer yet." "$answer" \
    "Look at what Caddy says with 'docker logs --tail 50 ${container}'. To undo it, copy" \
    "${copy} back over the contents of ${file} and restart the container."
}

# The starting password for the first sign-in. The server keeps only a salted value of it, so it can be
# shown once. As long as nobody has signed in, running this again makes another one.
make_admin_login() {
  ADMIN_PASSWORD="$(compose exec -T drive-server drive-server new-admin-login 2> /dev/null | tail -n 1 | tr -d '\r' || true)"
  if [[ "$ADMIN_PASSWORD" =~ ^([A-Z2-9]{4}-){3}[A-Z2-9]{4}$ ]]; then return 0; fi
  ADMIN_PASSWORD=""
  if [ "$UPDATE" = 1 ] || [ -n "$RESTORE" ]; then return 0; fi
  fail "The server runs, but its admin login could not be made." \
    "Run the same line again. Until then nobody can get in."
}

show_admin_login() {
  if [ -z "$ADMIN_PASSWORD" ]; then return 0; fi
  cat <<EOF
Your admin login. Only you see it, and only now:

  Server:             ${ADDRESS}
  Username:           admin
  Starting password:  ${ADMIN_PASSWORD}

Sign in with it in the app. The app then asks for a password of your own, and this one stops working.
It works for 7 days. Nobody else can get into your server. If you lose it, run the same line again.

EOF
}

certificate_file() {
  if [ "$TLS" = own ]; then echo cert.pem; else echo "self-${DOMAIN}.pem"; fi
}

update_line() {
  if [ "$(get_env_value UPDATES_ITSELF)" = true ]; then
    echo "It looks for a new version every night and updates itself."
  else
    echo "Run the same line again to update."
  fi
}

backup_line() {
  if [ -n "$(get_env_value BACKUP_S3_BUCKET)" ]; then
    echo "Everything is copied to the bucket $(get_env_value BACKUP_S3_BUCKET) once a day. The app shows when it last was."
  elif [ -n "$(get_env_value BACKUP_DIR)" ]; then
    echo "Everything is copied to $(get_env_value BACKUP_PATH) once a day. The app shows when it last was."
  else
    echo "Back it up: connect another disk and run this again with --backup-to FOLDER,"
    echo "or use a bucket in S3 storage somewhere else with --backup-to s3://BUCKET."
  fi
}

# --- For the setup page, see crates/drive-setup ---

# Gets Docker, and starts the page. It is there until somebody ends it, and nothing of it stays.
open_browser_page() {
  local port="" one options=()
  check_system
  accept_docker
  install_basics
  install_docker
  for one in 8443 8444 8445; do
    if [ -z "$(port_user "$one")" ]; then port="$one"; break; fi
  done
  [ -n "$port" ] || fail "Ports 8443 to 8445 are all used by other programs." "One of them has to be free for the page."
  # Only tests have an image of their own.
  if [ -z "${SETUP_IMAGE:-}" ]; then options+=(--pull always); fi
  for one in VERSION DRIVE_IMAGE OPSDESK_RELEASES OPSDESK_SOURCE OPSDESK_IMAGE INSTALL_DIR UNIT_DIR LOCK WAIT_TRIES \
    MODEL_URL MODEL_FILES SKIP_DNS_CHECK; do
    # What was given to this script, and not what it chose itself.
    if grep -qz "^${one}=" "/proc/$$/environ"; then options+=(-e "$one"); fi
  done
  # Its password is only for this terminal, and not for a log, which may even go to another machine.
  options+=(--log-driver none)
  options+=(-p "${port}:8443" -v /var/run/docker.sock:/var/run/docker.sock "${SETUP_IMAGE:-${IMAGE}:setup}")
  echo "==> Opening the setup page..."
  if has_terminal; then
    docker run --rm -it "${options[@]}" < "$TERMINAL"
  else
    docker run --rm "${options[@]}"
  fi
}

fact() {
  printf '%s=%s\n' "$1" "$2"
}

# What the page shows and suggests. Changes nothing but to get curl, like the questions in the terminal.
page_facts() {
  check_system
  install_basics
  fact compose "$(has_docker && echo yes || echo no)"
  fact public_ip "$(public_ip)"
  # Without those that only containers and the machines of a cluster use among themselves.
  fact local_ips "$(ip -4 -o addr show scope global 2> /dev/null |
    awk '$2 !~ /^(docker|br-|veth|virbr|cni|flannel|cali|cilium|kube)/ { split($4, one, "/"); printf "%s ", one[1] }' || true)"
  fact newest "$(curl -fsSI --max-time 10 "${RELEASES}/latest" 2> /dev/null | tr -d '\r' | sed -n 's#^[Ll]ocation: .*/tag/##p' || true)"
  local port used="" disk folder=""
  for port in 443 80; do fact "port_${port}" "$(other_on_port "$port")"; done
  for port in 9443 9444 9445 9446 9447; do
    if [ -z "$(other_on_port "$port")" ]; then fact port_free "$port"; break; fi
  done
  # It may have got its certificate since then.
  if [ -f "$SETUP_MARK" ] && [ -f "$ENV_FILE" ] && answers_as_set 1; then rm -f "$SETUP_MARK"; fi
  if restore_pending || [ -f "$SETUP_MARK" ]; then
    if [ -f "$ENV_FILE" ]; then used="$(in_use)"; else used=no; fi
    fact used "$used"
    if restore_pending; then
      fact restore_pending yes
      fact restore "$(head -n 1 "$RESTORE_MARK")"
    else
      fact unfinished yes
    fi
  fi
  # A new server that did not get ready begins with the questions again, as nobody uses it.
  if [ -f "$ENV_FILE" ] && [ -n "$(get_env_value DOMAIN)" ] && { restore_pending || [ "$used" != no ]; }; then
    page_server
    return 0
  fi
  fact kubernetes "$(has_kubernetes && echo yes || echo no)"
  disk="$(bigger_disk)"
  if [ -n "$disk" ] && [ -z "$(folder_problem "${disk}/opsdesk-drive")" ]; then folder="${disk}/opsdesk-drive"; fi
  fact folder "$folder"
  if [ -n "$folder" ]; then fact folder_free "$(size_text "$(free_kb "$folder")")"; fi
  fact docker_folder "$(docker_folder)"
  fact docker_free "$(size_text "$(free_kb "$(docker_folder)")")"
}

# A machine of a Kubernetes cluster, which Docker could break.
has_kubernetes() {
  local place
  for place in /etc/kubernetes/kubelet.conf /var/lib/rancher/k3s/agent /var/lib/rancher/rke2/agent /var/snap/microk8s/current; do
    if [ -e "$place" ]; then return 0; fi
  done
  return 1
}

# The server that is here already.
page_server() {
  local name running="" part dir
  fact name "$(get_env_value DOMAIN)"
  fact port "$(get_env_value HTTPS_PORT)"
  fact proxy "$(get_env_value BEHIND_PROXY)"
  fact version "$(get_env_value DRIVE_VERSION)"
  fact updates_itself "$(get_env_value UPDATES_ITSELF)"
  fact web_interface "$(get_env_value WEB_INTERFACE)"
  for name in postgres drive-server caddy; do
    part="$(container "$name")"
    if [ -n "$part" ] && [ "$(docker inspect -f '{{.State.Running}}' "$part")" = true ]; then running+="$name "; fi
  done
  fact running "$running"
  part="$(container drive-server)"
  if [ -n "$part" ]; then fact health "$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{end}}' "$part")"; fi
  dir="$(files_folder)"
  fact files "$dir"
  if [ -d "$dir" ]; then fact files_free "$(size_text "$(free_kb "$dir")")"; fi
  if [ -n "$(get_env_value BACKUP_S3_BUCKET)" ]; then fact backup "s3://$(get_env_value BACKUP_S3_BUCKET)"
  elif [ -n "$(get_env_value BACKUP_DIR)" ]; then fact backup "$(get_env_value BACKUP_PATH)"; fi
  if [ "$(get_env_value TLS_MODE)" = self-signed ]; then
    DOMAIN="$(get_env_value DOMAIN)" TLS=self-signed
    fact fingerprint "$(fingerprint)"
  fi
  if [ -s "${INSTALL_DIR}/update-failed" ]; then fact update_failed "$(cat "${INSTALL_DIR}/update-failed")"; fi
}

page_name() {
  PUBLIC_IP="$(public_ip)"
  DOMAIN="$1"
  is_dns_name "$DOMAIN" || fail "'${DOMAIN}' is not a full name. It has at least one dot and no spaces, like drive.example.com"
  look_up_name || fail "The name could not be looked up just now. Try again in a moment."
  fact public_ip "$PUBLIC_IP"
  # Unquoted, to have all on one line.
  # shellcheck disable=SC2086,SC2116
  fact found "$(echo $DNS_FOUND)"
  fact wrong "$DNS_WRONG"
}

page_folder() {
  local folder problem
  folder="$(full_path "$1")"
  problem="$(folder_problem "$folder")"
  [ -z "$problem" ] || fail "$problem"
  fact folder "$folder"
  fact free "$(size_text "$(free_kb "$folder")")"
}

# For the server that is here, with the settings it has.
page_ready() {
  check_system
  [ -f "$ENV_FILE" ] || fail "OpsDesk Drive is not on this server yet."
  only_one
  DOMAIN="$(get_env_value DOMAIN)"
  PROXY_NETWORK="$(get_env_value PROXY_NETWORK)"
  choose
}

# Not before it is settled what becomes of the backup, see settle_restore.
page_restored() {
  if restore_pending; then
    fail "A backup still has to be put back here, so the drive stays off." "Open this page again, and it asks what to do."
  fi
}

# The server's own commands, and why one did not work in its own words.
page_runs() {
  local said
  said="$(compose exec -T drive-server drive-server "$1" 2>&1)" && return 0
  fail "$2" "$(grep '^Error: ' <<< "$said" | tail -n 1 | sed 's/^Error: //; s/^"//; s/"$//')"
}

for_page() {
  # The same answer twice is no update, so there is nothing to go back to.
  UPDATE=1
  case "${1:-}" in
    facts) page_facts ;;
    name) page_name "${2:-}" ;;
    folder) page_folder "${2:-}" ;;
    stop)
      page_ready
      echo "==> Turning the drive off..."
      compose --progress quiet stop
      echo "The drive is off, also after this machine was started again. Your files stay as they are."
      ;;
    start)
      page_ready
      page_restored
      check_data_dir
      echo "==> Starting..."
      start_all || fail "The server did not start."
      check_https
      echo "The drive is on."
      ;;
    backup)
      page_ready
      echo "==> Making a backup. The first one takes as long as copying all files..."
      page_runs backup "The backup did not work."
      echo "Everything is copied."
      ;;
    backup-check)
      page_ready
      echo "==> Reading the newest backup in full and comparing it..."
      page_runs backup-check "The backup cannot be used as it is."
      echo "It is complete, and each piece in it is as it should be."
      ;;
    login)
      page_ready
      page_restored
      make_admin_login
      if [ -z "$ADMIN_PASSWORD" ]; then
        echo "Somebody has signed in already, so there is no starting password any more."
      fi
      show_admin_login
      ;;
    *) fail "Unknown request of the setup page." ;;
  esac
}

main() {
  trap cleanup EXIT
  umask 077
  local name="" browser=""
  CERT=""
  KEY=""
  PORT=""
  TLS=""
  PROXY=""
  PROXY_NETWORK=""
  PRIVATE_DNS=""
  BACKUP=""
  BUCKET=""
  DATA_DIR=""
  MOVED_FROM=""
  RESTORE=""
  IPV6=""
  GUIDED=""
  DOCKER_ACCEPTED=""
  PHOTO_SEARCH=""
  WEB_INTERFACE=""
  AUTO_UPDATE=""
  AUTOMATIC=""
  ANSWERED=""
  ADMIN_PASSWORD=""
  EDIT_PROXY=""
  NEW=""
  NO_RESTORE=""
  EMPTY=""
  OWN_SERVER=""
  NOTHING_TO_MOVE=""
  PIECES_ASIDE=""
  if [ "${1:-}" = --for-page ]; then
    shift
    for_page "$@"
    exit 0
  fi
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -h | --help) usage; exit 0 ;;
      --cert) CERT="${2:-}"; TLS=own; shift ;;
      --key) KEY="${2:-}"; TLS=own; shift ;;
      --port) PORT="${2:-}"; shift ;;
      --behind-proxy) PROXY="${2:-}"; [ -n "$PROXY" ] || fail "Give the address of the proxy."; shift ;;
      --self-signed) TLS=self-signed ;;
      --private-dns) PRIVATE_DNS=1 ;;
      --data-dir) DATA_DIR="${2:-}"; [ -n "$DATA_DIR" ] || fail "Give a folder for --data-dir."; shift ;;
      --backup-to) BACKUP="${2:-}"; [ -n "$BACKUP" ] || fail "Give a folder for --backup-to."; shift ;;
      --restore-from) RESTORE="${2:-}"; [ -n "$RESTORE" ] || fail "Give a folder for --restore-from."; shift ;;
      --without-restore) NO_RESTORE=1 ;;
      --auto-cert) TLS=auto ;;
      --accept-docker-terms) DOCKER_ACCEPTED=1 ;;
      --browser) browser=1 ;;
      --photo-search) PHOTO_SEARCH=on ;;
      --no-photo-search) PHOTO_SEARCH=off ;;
      --web-interface) WEB_INTERFACE=on ;;
      --no-web-interface) WEB_INTERFACE=off ;;
      --auto-update) AUTO_UPDATE=on ;;
      --no-auto-update) AUTO_UPDATE=off ;;
      # Only for the setup page, which has asked already, and always says all that was chosen for a new server.
      --edit-proxy) EDIT_PROXY=1 ;;
      --new) NEW=1 ;;
      # Only for update.sh.
      --automatic) AUTOMATIC=1 ;;
      -*) fail "Unknown option $1. Use --help to see what there is." ;;
      *) [ -z "$name" ] || fail "Give one name only."; name="$1" ;;
    esac
    [ "$#" -eq 0 ] || shift
  done
  if [ "$TLS" = own ] && { [ -z "$CERT" ] || [ -z "$KEY" ]; }; then
    fail "Give both --cert and --key."
  fi

  if [ -n "$browser" ]; then
    [ -z "${name}${TLS}${PROXY}${PORT}${BACKUP}${RESTORE}${DATA_DIR}" ] || fail "With --browser, the page asks for everything else."
    open_browser_page
    exit 0
  fi

  if [ -z "$name" ]; then
    # With options, somebody knows what they want and only forgot the name.
    if [ -n "${TLS}${PROXY}${PORT}${RESTORE}" ] || ! has_terminal; then usage >&2; exit 1; fi
    check_system
    install_basics
    guide
    name="$DOMAIN"
  fi

  check_system
  # The same offer for somebody who gave the name but did not know about the ports.
  if [ -z "${GUIDED}${TLS}${PROXY}${PORT}" ] && [ ! -f "$ENV_FILE" ] && has_terminal; then
    exec 3< "$TERMINAL"
    share_ports
  fi
  only_one
  # The update.sh of older versions does not look.
  if [ -n "$AUTOMATIC" ] && is_turned_off; then
    echo "The drive is turned off, so it stays as it is."
    exit 0
  fi
  DOMAIN="${name,,}"
  settle_restore
  choose
  check_domain "$name"
  choose
  check_backup
  check_data_dir
  check_room
  accept_docker
  install_basics
  if [ -n "$PRIVATE_DNS" ]; then private_dns; fi
  setup_ipv6
  # Everything that can go wrong with HTTPS is checked before anything is started.
  if [ -n "$CERT" ]; then
    check_certificate
  elif [ "$TLS" = auto ]; then
    check_dns
  fi
  install_docker
  find_proxy_network
  check_ports
  find_version
  remember
  get_files
  write_settings
  write_backup_settings
  start
  check_https
  tidy
  set_timer
  get_photo_model
  # Of an update that failed earlier. If only Caddy and PostgreSQL are new, the version that failed still does.
  if [ -z "${SAME_VERSION:-}" ] || [ ! -s "${INSTALL_DIR}/update-failed" ]; then
    rm -f "${INSTALL_DIR}/update-failed"
    compose exec -T drive-server drive-server update-worked > /dev/null 2>&1 || true
  fi
  if [ -n "$AUTOMATIC" ]; then
    # Nobody is there to read a new admin login, and it would end up in the system's log.
    echo "OpsDesk Drive is up to date (${VERSION})."
    exit 0
  fi

  echo ""
  if [ -n "$PROXY_NETWORK" ] && add_to_caddy; then
    echo "The container ${PROXY#docker:} passes on ${DOMAIN} to it, over HTTPS."
    echo ""
  elif [ -n "$PROXY_NETWORK" ]; then
    cat <<EOF
Now let the container ${PROXY#docker:} pass on ${DOMAIN}. If it is Caddy, add this to its Caddyfile and reload it:

$(caddy_block)

Another proxy has to:
  - send ${DOMAIN} to https://opsdesk-drive:${PORT}, and keep the name (Host: ${DOMAIN})
  - serve the public over HTTPS only, with a certificate that phones and PCs trust
  - add the visitor to X-Forwarded-For, and let requests of 256 MB through
  - trust the certificate ${INSTALL_DIR}/certs/$(certificate_file)

EOF
  elif [ -n "$PROXY" ]; then
    cat <<EOF
Now let your proxy send ${DOMAIN} to https://$([ "$PROXY" = 127.0.0.1 ] && echo 127.0.0.1 || echo "the address of this machine"):${PORT}
It has to:
  - serve the public over HTTPS only, with a certificate that phones and PCs trust
  - keep the name (Host: ${DOMAIN}) and add the visitor to X-Forwarded-For
  - let requests of 256 MB through
  - trust the certificate ${INSTALL_DIR}/certs/$(certificate_file)
For nginx:
  client_max_body_size 256m;
  location / {
    proxy_pass https://127.0.0.1:${PORT};
    proxy_set_header Host \$host;
    proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
    proxy_ssl_server_name on;
    proxy_ssl_name ${DOMAIN};
    proxy_ssl_verify on;
    proxy_ssl_trusted_certificate ${INSTALL_DIR}/certs/$(certificate_file);
  }

EOF
  elif [ "$TLS" = self-signed ]; then
    echo "The apps will ask whether you trust this server. Say yes only if they show this fingerprint:"
    echo ""
    echo "  $(fingerprint)"
    echo ""
  fi
  make_admin_login
  if [ "$UPDATE" = 1 ]; then
    echo "OpsDesk Drive is up to date (${VERSION}): https://${ADDRESS}"
    echo ""
    show_admin_login
    data_line
    update_line
    backup_line
    exit 0
  fi
  cat <<EOF
OpsDesk Drive ${VERSION} is running.

$(show_admin_login)

What to do now:

  1. Get the app. For Android and Ubuntu: https://github.com/${REPO}/releases/latest
     For Windows: https://apps.microsoft.com/detail/9NJK8L97RDM1
  2. Sign in with the admin login above, and choose your own password.
  3. Write down the recovery key that the app gives you, on paper. Without it, a forgotten
     password means that nobody can open your files again.
  4. $(backup_line)

$(data_line)
The settings of the server are in ${INSTALL_DIR}.
$(update_line)
To take it off this server: sudo bash ${INSTALL_DIR}/uninstall.sh
EOF
}

main "$@" < /dev/null
