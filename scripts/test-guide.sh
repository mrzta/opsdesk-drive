#!/usr/bin/env bash
# Plays through the questions of deploy/install.sh with a pretend server. Installs and changes nothing.
# usage: scripts/test-guide.sh
# The commands to play are texts, which shellcheck cannot follow into the functions of the installer.
# Each one runs in a subshell of its own, so that nothing is left over for the next.
# shellcheck disable=SC1091,SC2016,SC2030,SC2031,SC2034,SC2317,SC2329
set -uo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failed=0
# Everything but the last line, which starts it.
sed '$d' "$here/deploy/install.sh" > "$work/functions.sh"
tail -n 1 "$here/deploy/install.sh" | grep -q '^main ' || { echo "FAIL  the last line does not start it"; exit 1; }

# play NAME ANSWERS COMMANDS: runs COMMANDS with the functions of the installer. ANSWERS are typed in.
play() {
  printf '%b' "$2" > "$work/answers"
  rm -rf "${work:?}/calls" "${work:?}/etc"
  mkdir "$work/etc"
  (
    export TERMINAL="$work/answers" INSTALL_DIR="$work/etc"
    # shellcheck source=/dev/null
    source "$work/functions.sh"
    GUIDED="" PROXY="" DOCKER_ACCEPTED="" PHOTO_SEARCH="" UPDATE=0 VERSION=v0.0.0
    AUTO_UPDATE="" AUTOMATIC="" ANSWERED="" RESTORE="" PRIVATE_DNS="" LOCK="$work/lock"
    DATA_DIR="" BACKUP="" MOVE_TO="" MOVED_FROM="" PROXY_NETWORK=""
    # The pretend server.
    hostname() { echo "10.0.0.5 "; }
    has_docker() { [ -f "$work/etc/docker" ]; }
    # One line of LOOKUPS for each time that the name is looked up.
    public_addresses() {
      echo x >> "$work/calls"
      sed -n "$(wc -l < "$work/calls" | tr -d ' ')p" <<< "${LOOKUPS:-}" | tr ' ' '\n' | grep . || true
    }
    # Nothing else runs on it, unless a test says so.
    port_user() { :; }
    public_ip() { echo "${SEEN_AS-203.0.113.7}"; }
    # 1.5 TB free everywhere, and no second disk.
    free_kb() { echo "${FREE:-1500000000}"; }
    bigger_disk() { echo "${BIGGER:-}"; }
    eval "$3"
  ) > "$work/out" 2>&1
  code=$?
  name="$1"
}
check() {
  if [ "$1" = "$2" ]; then echo "ok    $name: $3"; return; fi
  echo "FAIL  $name: $3: got '$1', not '$2'"
  tail -n 30 "$work/out"
  failed=1
}
says() { if grep -qF -- "$1" "$work/out"; then check yes yes "says '$1'"; else check no yes "says '$1'"; fi; }
silent() { if grep -qF -- "$1" "$work/out"; then check yes no "says '$1'"; else check no no "does not say '$1'"; fi; }

play "a name that is right" 'drive.example.com\n\ny\n' 'LOOKUPS=203.0.113.7; guide; echo "DOMAIN=$DOMAIN"'
check "$code" 0 "goes on"
says "This server's public address is 203.0.113.7"
says "Ports 80 and 443 are free"
says "They match."
says "https://letsencrypt.org/repository/"
says "DOMAIN=drive.example.com"
says "Press Enter for the usual place, in /var/lib/docker (1.6TB free)"
says "Your files will be in the usual place."

play "a name that has to be set up" 'my drive\nhttps://Drive.Example.com/login\n\n\n\n\ny\n' \
  'LOOKUPS=$'"'"'\n198.51.100.4 2001:db8::9\n203.0.113.7 2001:db8::9\n203.0.113.7'"'"'; guide; echo "DOMAIN=$DOMAIN"'
check "$code" 0 "goes on in the end"
says "'my drive' is not a full name"
says "The name does not point anywhere yet."
says "Type: A    Name: drive    Value: 203.0.113.7"
says "They do NOT match."
says "delete the A record with 198.51.100.4"
says "delete the AAAA record with 2001:db8::9"
says "orange cloud"
says "DOMAIN=drive.example.com"

play "another name after all" 'wrong.example.com\nn\ndrive.example.org\n\ny\n' \
  'LOOKUPS=$'"'"'\n203.0.113.7'"'"'; guide; echo "DOMAIN=$DOMAIN"'
says "DOMAIN=drive.example.org"
play "stopping at the name" 'drive.example.com\nq\n' 'LOOKUPS=; guide; echo went on'
check "$code" 1 "stops"
says "Nothing was changed."
silent "went on"
silent "ERROR"
play "not agreeing" 'drive.example.com\n\nmaybe\nn\n' 'LOOKUPS=203.0.113.7; guide; echo went on'
check "$code" 1 "stops"
says "Please type y for yes or n for no"
silent "went on"
play "nobody there" 'drive.example.com\n' 'LOOKUPS=203.0.113.7; guide; echo went on'
check "$code" 1 "stops"
says "No answer."
silent "went on"
play "no internet" 'drive.example.com\ny\n' 'SEEN_AS=; guide; echo went on'
check "$code" 1 "stops"
says "cannot reach the internet"

play "an update" '\n' 'echo DOMAIN=old.example.com > "$ENV_FILE"; guide; echo "DOMAIN=$DOMAIN"'
check "$code" 0 "goes on by just pressing Enter"
says "already on this server, as old.example.com"
says "DOMAIN=old.example.com"

play "accepting Docker" 'y\n' 'accept_docker; echo "accepted=$DOCKER_ACCEPTED"'
says "https://www.apache.org/licenses/LICENSE-2.0"
says "accepted=1"
play "refusing Docker" 'n\n' 'accept_docker; echo went on'
check "$code" 1 "stops"
silent "went on"
play "Docker is there" '' 'touch "$work/etc/docker"; accept_docker; echo went on'
silent "terms"
says "went on"
play "nobody to accept Docker" '' 'TERMINAL=/not/there; accept_docker; echo went on'
check "$code" 1 "stops"
says "--accept-docker-terms"

# A web server that is already there, in a container.
# Git Bash on Windows would take the name in the certificate for a path.
export MSYS2_ARG_CONV_EXCL=/CN=
docker='
  touch "$work/etc/docker"
  docker() {
    case "$*" in
      version*) echo "${DOCKER_VERSION:-29.1.2}" ;;
      *"publish=443"* | *"publish=80"*) echo caddy ;;
      *Mounts*) printf "/data /srv/data\n/etc/caddy/Caddyfile %s\n\n" "$work/etc/Caddyfile" ;;
      *Config.Cmd*) echo "[\"caddy\",\"run\",\"--config\",\"/etc/caddy/Caddyfile\"]" ;;
      "exec caddy caddy version") ;;
      "exec caddy caddy "*)
        echo "$*" >> "$work/calls"
        if [ -n "${REFUSED:-}" ]; then echo "Error: unknown thing"; return 1; fi
        ;;
      inspect*" caddy") printf "bridge\nweb_default\n\n" ;;
      inspect*" onhost") printf "host\n\n" ;;
      inspect*" alone") printf "bridge\n\n" ;;
      inspect*) return 1 ;;
    esac
  }
  own_ipv6() { echo 2001:db8::5; }
  DOMAIN=drive.example.com TLS="" PORT="" PROXY="" PROXY_NETWORK="" IPV6=2001:db8::5
  settings() { choose; find_proxy_network; write_settings; cat "$ENV_FILE"; }'
play "a proxy in a container" '' "$docker; PROXY=docker:caddy; settings; compose() { :; }; caddy_block"
check "$code" 0 "is found"
says "PROXY_NETWORK=web_default"
says "HTTPS_PUBLISH=127.0.0.1:9443"
says "PROXY_LINE=trusted_proxies static private_ranges"
says "COMPOSE_FILE=docker-compose.yml:docker-compose.proxy.yml"
says "DRIVE_VERSION=v0.0.0"
says "ENABLE_IPV6=false"
says "reverse_proxy https://opsdesk-drive:9443 {"
check "$(grep -c 'trust_der MII[A-Za-z0-9+/=]*$' "$work/out")" 1 "the certificate is in the text"
check "$(grep -c 'name: ${PROXY_NETWORK}' "$work/etc/docker-compose.proxy.yml")" 1 "joins the network"
play "a proxy in a container, updated" '' "$docker; PROXY=docker:caddy; settings; PROXY=''; TLS=''; PROXY_NETWORK=''; settings"
check "$(grep -c '^PROXY_NETWORK=web_default' "$work/out")" 2 "is remembered"
play "no proxy in a container any more" '' "$docker; PROXY=docker:caddy; settings > /dev/null; PROXY=''; TLS=auto; PORT=''; settings"
says "COMPOSE_FILE=docker-compose.yml"
silent "docker-compose.proxy.yml"
check "$(find "$work/etc" -name '*proxy*')" "" "leaves nothing behind"
play "a container that is not there" '' "$docker; PROXY=docker:nothing; settings"
check "$code" 1 "stops"
says "There is no container 'nothing'"
play "a proxy in this machine's network" '' "$docker; PROXY=docker:onhost; settings"
says "--behind-proxy 127.0.0.1"
play "a proxy without a network" '' "$docker; PROXY=docker:alone; settings"
check "$code" 1 "stops"
says "docker network connect proxy alone"
play "a wrong name for a container" '' "$docker; PROXY='docker:a b'; settings"
check "$code" 1 "stops"
play "IPv6" '' "$docker; settings"
says "ENABLE_IPV6=true"
play "IPv6 with an older Docker" '' "DOCKER_VERSION=26.1.5+dfsg1; $docker; settings"
says "ENABLE_IPV6=false"

# Ports that are taken already, from the first question to the lines in Caddy's file.
taken="$docker; unset -f port_user; source <(sed -n '/^port_user() {/,/^}/p' \$work/functions.sh)"
play "ports that a container has" 'y\ndrive.example.com\n\ny\n' \
  "$taken; LOOKUPS=203.0.113.7; guide; echo \"PROXY=\$PROXY\"; choose; echo \"\$TLS \$PORT\""
check "$code" 0 "goes on"
says "The Docker container 'caddy' already uses port 80 and 443"
says "nothing"
silent "Let's Encrypt"
says "PROXY=docker:caddy"
says "self-signed 9443"
play "ports that are not to be shared" 'n\n' "$taken; guide; echo went on"
check "$code" 1 "stops"
says "Nothing was changed."
silent "went on"
play "ports that a program has" 'y\ndrive.example.com\n\ny\n' \
  "port_user() { echo nginx; }; LOOKUPS=203.0.113.7; guide; echo \"PROXY=\$PROXY\""
says "The program 'nginx' already uses port 80 and 443"
says "PROXY=127.0.0.1"
play "one port that somebody has" 'n\n' 'port_user() { if [ "$1" = 80 ]; then echo "?"; fi; }; guide'
says "Another program already uses port 80 on"

caddy="$docker; curl() { echo '{\"status\":\"ok\"}'; }; exec 3< \$TERMINAL; GUIDED=1; PROXY=docker:caddy
  printf 'other.example.com {\n}\n' > \$work/etc/Caddyfile; settings > /dev/null"
play "lines for Caddy" 'y\n' "$caddy; add_to_caddy; echo \"added=\$?\"; add_to_caddy; echo \"again=\$?\""
says "added=0"
says "again=0"
check "$(grep -c '^drive.example.com {$' "$work/etc/Caddyfile")" 1 "are added once"
check "$(head -n 1 "$work/etc/Caddyfile")" "other.example.com {" "the rest stays"
check "$(cat "$work"/etc/Caddyfile.before-opsdesk-*)" "$(printf 'other.example.com {\n}')" "a copy is kept"
check "$(tr '\n' ' ' < "$work/calls")" "exec caddy caddy validate --config /etc/caddy/Caddyfile exec caddy caddy reload --config /etc/caddy/Caddyfile " "checked and loaded"
play "lines that Caddy refuses" 'y\n' "$caddy; REFUSED=1; add_to_caddy || echo by hand"
says "Error: unknown thing"
says "by hand"
check "$(cat "$work/etc/Caddyfile")" "$(printf 'other.example.com {\n}')" "are taken out again"
play "lines that are not wanted" 'n\n' "$caddy; add_to_caddy || echo by hand"
says "by hand"
check "$(cat "$work/etc/Caddyfile")" "$(printf 'other.example.com {\n}')" "are not added"
play "a name that Caddy has already" 'y\n' "$caddy; echo 'www.example.com, drive.example.com {' >> \$work/etc/Caddyfile; add_to_caddy || echo by hand"
says "by hand"
silent "Shall they be added"

# The folder for the files. The pretend server has it in the folder of this test.
folder='
  is_system_folder() { return 1; }
  mkdir -p "$work/etc/disk/full/x"; touch "$work/etc/disk/file"
  exec 3< "$TERMINAL"'
there="$work/etc/disk"
play "a folder for the files" "$there/drive\n" "$folder; ask_data_dir; echo \"DATA_DIR=\$DATA_DIR\""
check "$code" 0 "is taken"
says "DATA_DIR=$there/drive"
says "Your files will be in $there/drive (1.6TB free)."
check "$([ -e "$there/drive" ] && echo made)" "" "is not made before anybody agrees"
play "folders that cannot be used" "drive\n/mnt/my files\n$there/full\n$there/file\n$there/full/../new/\n" \
  "$folder; ask_data_dir; echo \"DATA_DIR=\$DATA_DIR\""
check "$(grep -c 'Give the full path of a folder, without spaces' "$work/out")" 2 "asks for a full path without spaces"
says "There is something in $there/full already. Choose a new folder, such as $there/full/opsdesk-drive."
says "$there/file is a file, not a folder."
says "DATA_DIR=$there/new"
play "a larger disk" '\n' "$folder; BIGGER=\$work/etc/disk; ask_data_dir; echo \"DATA_DIR=\$DATA_DIR\""
says "Your largest disk has the most room: $there/opsdesk-drive (1.6TB free)"
says "DATA_DIR=$there/opsdesk-drive"
play "a larger disk with a drive on it" '\n' \
  "$folder; BIGGER=\$work/etc/disk; mkdir -p \"\$BIGGER/opsdesk-drive/blobs\"; ask_data_dir; echo \"DATA_DIR=\$DATA_DIR\""
says "Press Enter for the usual place"
play "a whole disk" "$there/drive\n$there/drive/files\n" \
  "$folder; is_whole_disk() { [ \"\$1\" = $there/drive ]; }; ask_data_dir; echo \"DATA_DIR=\$DATA_DIR\""
says "$there/drive is a whole disk. Choose a folder on it"
says "DATA_DIR=$there/drive/files"
play "a disk for Windows" '' "$folder; disk_kind() { echo exfat; }; folder_problem $there/drive"
says "has a format for Windows (exfat)"
play "folders of the system" '' '
  for dir in / /mnt /srv /etc/drive /usr/share/x /tmp/x /var/lib /var/lib/docker/x "$INSTALL_DIR/files"; do
    is_system_folder "$dir" || echo "not $dir"
  done
  for dir in /srv/drive /mnt/data/drive /home/me/drive /var/lib/drive /opt/files /media/disk/x; do
    if is_system_folder "$dir"; then echo "refused $dir"; fi
  done; echo end'
check "$(cat "$work/out")" end "are known"
play "finding the larger disk" '' '
  source <(sed -n "/^bigger_disk() {/,/^}/p" "$work/functions.sh")
  free_kb() { echo 1000; }
  df() { printf "%s\n" "Filesystem Type 1024-blocks Used Available Capacity Mounted on" "/dev/a ext4 9 9 9000 1% /" \
    "tmpfs tmpfs 9 9 9999 1% /dev/shm" "/dev/b xfs 9 9 5000 1% /mnt/data" "/dev/c ext4 9 9 6000 1% /boot" \
    "/dev/d ext4 9 9 4000 1% /srv/more" "/dev/e vfat 9 9 8000 1% /mnt/usb" "/dev/f ext4 9 9 7000 1% /mnt/my disk"; }
  echo "found=$(bigger_disk)"; free_kb() { echo 5000; }; echo "none=$(bigger_disk)."'
says "found=/mnt/data"
says "none=."

# What becomes of it in the settings.
play "a folder in the settings" '' "$docker; $folder; chown() { :; }; DATA_DIR=\$work/etc/disk/drive; check_data_dir; settings"
check "$code" 0 "works"
says "BLOBS_PATH=$there/drive"
says "COMPOSE_FILE=docker-compose.yml:docker-compose.data.yml"
check "$(grep -c 'create_host_path: false' "$work/etc/docker-compose.data.yml")" 1 "Docker does not make a missing one"
check "$([ -d "$there/drive/blobs/tmp" ] && echo there)" there "is made"
play "a folder and a proxy" '' "$docker; $folder; chown() { :; }; PROXY=docker:caddy; DATA_DIR=\$work/etc/disk/drive; check_data_dir; settings"
says "COMPOSE_FILE=docker-compose.yml:docker-compose.proxy.yml:docker-compose.data.yml"
play "a folder by its old name" '' "$docker; $folder; chown() { :; }; BLOBS_PATH=\$work/etc/disk/drive; check_data_dir; settings"
says "BLOBS_PATH=$there/drive"
play "no folder" '' "$docker; $folder; check_data_dir; settings"
says "BLOBS_PATH=drive_blobs"
silent "docker-compose.data.yml"
play "a folder without its disk" '' "$docker; $folder; echo BLOBS_PATH=\$work/etc/disk/gone > \"\$ENV_FILE\"; check_data_dir; echo went on"
check "$code" 1 "stops"
says "Is its disk connected? Nothing was changed."
silent "went on"
play "a folder inside the backup" '' "$docker; $folder; DATA_DIR=\$work/etc/disk/b/drive; BACKUP=\$work/etc/disk/b; check_data_dir; echo went on"
check "$code" 1 "stops"
says "two folders that are not inside each other"
silent "went on"

# Moving the files of a server that runs.
move="$docker; $folder"'
  chown() { :; }; findmnt() { :; }; sync() { :; }
  old="$work/etc/disk/old"; new="$work/etc/disk/new"
  mkdir -p "$old/blobs/ab" "$old/photo-model"; echo one > "$old/blobs/ab/1"; echo two > "$old/photo-model/2"
  printf "DOMAIN=drive.example.com\nBLOBS_PATH=%s\n" "$old" > "$ENV_FILE"
  compose() { echo "compose $*" >> "$work/calls"; }
  trap cleanup EXIT
  DATA_DIR="$new"'
play "moving the files" '' "$move; check_data_dir; move_files; data_line; cat \"\$ENV_FILE\""
check "$code" 0 "works"
says "BLOBS_PATH=$there/new"
says "Your encrypted files are in $there/new"
says "The copy from before is still in $there/old"
says "rm -rf $there/old/blobs $there/old/photo-model $there/old/people"
check "$(cat "$there/new/blobs/ab/1" "$there/new/photo-model/2" | tr '\n' ' ')" "one two " "all files are there"
check "$(cat "$there/old/blobs/ab/1")" one "the old ones stay"
check "$(find "$there/new" -name 'opsdesk-copy*')" "" "the note is gone"
check "$(cat "$work/calls")" "compose --progress quiet stop drive-server" "the server was off"
play "moving that breaks off" '' "$move; cp() { command cp \"\$@\"; rm \"\$new/blobs/ab/1\"; }; check_data_dir; move_files; echo went on"
check "$code" 1 "stops"
says "Not all files were copied. They stay where they were: $there/old"
silent "went on"
check "$(grep '^BLOBS_PATH=' "$work/etc/.env")" "BLOBS_PATH=$there/old" "the settings are as before"
check "$(tail -n 1 "$work/calls")" "compose --progress quiet start drive-server" "the server runs again"
play "moving once more" '' "$move; mkdir -p \"\$new/blobs\"; touch \"\$new/\$COPY_MARKER\"; check_data_dir; move_files; cat \"\$ENV_FILE\""
check "$code" 0 "goes on after one that broke off"
says "BLOBS_PATH=$there/new"
play "moving without enough room" '' "$move; FREE=1000; check_data_dir; move_files; echo went on"
check "$code" 1 "stops"
says "There is not enough room in $there/new"
check "$([ -e "$work/calls" ] && echo asked)" "" "the server was not touched"
play "moving to where they are" '' "$move; DATA_DIR=\$old/; check_data_dir; move_files; echo went on"
says "went on"
check "$([ -e "$work/calls" ] && echo asked)" "" "does nothing"
play "moving into the same folder" '' "$move; DATA_DIR=\$old/inside; check_data_dir; echo went on"
check "$code" 1 "stops"
says "is inside the folder where your files are now"
silent "went on"
play "moving into another drive" '' "$move; mkdir -p \"\$new/blobs\"; check_data_dir; echo went on"
check "$code" 1 "stops"
says "There is something in $there/new already."

# Updates by itself, unless somebody turned that off or chose an image by hand.
itself='can_update_itself && echo itself || echo not'
if [ -d /run/systemd/system ]; then
  play "updates" '' "echo DOMAIN=x > \"\$ENV_FILE\"; $itself"
  check "$(cat "$work/out")" itself "by itself"
  play "a server from before" '' "$docker; settings"
  says "UPDATES_ITSELF=true"
fi
play "updates turned off" '' "$docker; AUTO_UPDATE=off; settings; AUTO_UPDATE=''; settings; $itself"
check "$(grep -c '^AUTO_UPDATE=off' "$work/out") $(tail -n 1 "$work/out")" "2 not" "stay off"
silent "UPDATES_ITSELF=true"
play "an image by hand" '' "echo DOMAIN=x > \"\$ENV_FILE\"; DRIVE_IMAGE=mine; $itself"
check "$(cat "$work/out")" not "stays"

# Undoing an update, up to the files.
undo='
  docker() {
    echo "docker $*" >> "$work/calls"
    case "$*" in
      ps*) echo "c-${*##*=}" ;;
      *Health*) echo "${HEALTH:-healthy}" ;;
      *Config.Image*) echo "image-of-${*: -1}" ;;
      *.Image*) echo "sha256:1" ;;
    esac
  }
  compose() { echo "compose $*" >> "$work/calls"; }
  answers_as_set() { :; }
  trap cleanup EXIT
  mkdir "$INSTALL_DIR/certs"; echo old > "$INSTALL_DIR/certs/cert.pem"
  printf "DRIVE_VERSION=v1.0.0\n" > "$ENV_FILE"; echo old > "$INSTALL_DIR/Caddyfile"
  remember
  printf "DRIVE_VERSION=v2.0.0\n" > "$ENV_FILE"; echo new > "$INSTALL_DIR/Caddyfile"
  echo new > "$INSTALL_DIR/docker-compose.data.yml"; echo new > "$INSTALL_DIR/certs/cert.pem"'
play "an update that fails early" '' "$undo; fail 'No room.'"
check "$code" 3 "says that it was undone"
says "ERROR: No room."
says "v1.0.0 runs as before, and nothing is lost."
check "$(cat "$work/etc/.env" "$work/etc/Caddyfile" "$work/etc/certs/cert.pem" | tr '\n' ' ')" "DRIVE_VERSION=v1.0.0 old old " "the files are as before"
check "$(find "$work/etc" -name '*data.yml' -o -name 'before-update')" "" "nothing new is left"
check "$(grep -cE '^docker stop|^compose' "$work/calls")" 0 "the server was not touched"
play "an update of a server that does not run" '' "HEALTH=unhealthy; $undo; fail 'No room.'"
check "$code $(cat "$work/etc/.env")" "1 DRIVE_VERSION=v2.0.0" "is not undone"
play "an older version" '' 'VERSION=v1.1.4; find_version; echo went on'
check "$code" 1 "is for its own script"
says "releases/download/v1.1.4/install.sh"
play "a newer version" '' 'VERSION=v1.1.10; find_version; echo went on'
says "went on"
play "an update that was cut off" '' "$undo; UNDO=''; remember; UNDO=''; cat \"\$BEFORE/.env\""
check "$(cat "$work/out")" "DRIVE_VERSION=v1.0.0" "can still be undone to the version before it"

# What the timer starts at night. The setup of the new version is one that only says how it went.
sed '$d' "$here/deploy/update.sh" > "$work/update.sh"
tail -n 1 "$here/deploy/update.sh" | grep -q '^{ main .*; exit; }$' || { echo "FAIL  the last line of update.sh"; failed=1; }
# night NAME COMMANDS: on a server with v1.1.9, where GitHub has NEWEST.
night() {
  rm -rf "${work:?}/calls" "${work:?}/etc"
  mkdir "$work/etc"
  printf 'DOMAIN=drive.example.com\nDRIVE_VERSION=v1.1.9\n' > "$work/etc/.env"
  (
    export INSTALL_DIR="$work/etc"
    # shellcheck source=/dev/null
    source "$work/update.sh"
    id() { echo 0; }
    curl() {
      case "$*" in
        *latest*) printf 'HTTP/2 302\r\nlocation: https://github.com/x/releases/tag/%s\r\n' "${NEWEST-v1.1.10}" ;;
        *) printf 'echo "setup $* $VERSION" >> "%s"\necho "ERROR: It broke."\nexit %s\n' "$work/calls" "${CODE:-0}" > "${*: -1}" ;;
      esac
    }
    docker() {
      echo "docker $*" >> "$work/calls"
      case "$*" in ps*) echo c1 ;; pull*) [ -z "${MISSING:-}" ] ;; esac
    }
    eval "$2"
    main
  ) > "$work/out" 2>&1
  code=$?
  name="$1"
}
night "a new version" ''
check "$code $(grep '^setup' "$work/calls")" "0 setup drive.example.com --automatic v1.1.10" "is installed"
check "$(head -n 1 "$work/calls")" "docker pull -q ghcr.io/mrzta/opsdesk-drive-server:v1.1.10" "is downloaded first"
night "no new version" 'NEWEST=v1.1.9'
check "$code $([ -e "$work/calls" ] && echo asked)" "0 " "changes nothing"
night "an older one" 'NEWEST=v1.1.8'
check "$code $([ -e "$work/calls" ] && echo asked)" "0 " "is not installed"
night "GitHub that does not answer" 'NEWEST='
check "$code $([ -e "$work/calls" ] && echo asked)" "0 " "is asked the next night"
night "a release that is not complete" 'MISSING=1'
check "$code $(grep -c '^setup' "$work/calls")" "0 0" "is left for the next night"
night "an image by hand" 'echo DRIVE_VERSION= >> "$ENV_FILE"'
check "$code $([ -e "$work/calls" ] && echo asked)" "0 " "stays"
night "a version that does not work" 'CODE=3'
check "$code $(cat "$work/etc/update-failed")" "1 v1.1.10" "is remembered"
check "$(tail -n 1 "$work/calls")" "docker exec c1 drive-server update-failed v1.1.10 did not work here, so v1.1.9 runs as before. It broke." "is told"
night "a version that did not work before" 'echo v1.1.10 > "$INSTALL_DIR/update-failed"'
check "$code $([ -e "$work/calls" ] && echo asked)" "0 " "is not tried again"
night "the one after it" 'echo v1.1.10 > "$INSTALL_DIR/update-failed"; NEWEST=v1.1.11'
check "$code $(grep -c '^setup' "$work/calls")" "0 1" "is tried"
night "a setup that stops before it changes something" 'CODE=1'
check "$code $([ -e "$work/etc/update-failed" ] && echo kept)" "1 " "is tried again the next night"
check "$(tail -n 1 "$work/calls")" "docker exec c1 drive-server update-failed v1.1.10 could not be installed. It broke." "is told"
night "an update that was cut off" 'mkdir "$INSTALL_DIR/before-update"; touch "$INSTALL_DIR/before-update/images"
  cp "$ENV_FILE" "$INSTALL_DIR/before-update/"; sed -i s/v1.1.9/v1.1.10/ "$ENV_FILE"'
check "$code $(grep -c '^setup' "$work/calls")" "0 1" "is done again"

# The admin login, which the server makes and the script shows.
login='ADDRESS=drive.example.com; UPDATE=0; RESTORE=""; compose() { echo "2026 INFO connecting"; echo "$SAYS"; }; make_admin_login; show_admin_login'
play "the admin login" '' "SAYS=K7QF-92MD-WX4T-HB3N; $login"
check "$code" 0 "is made"
says "Username:           admin"
says "Starting password:  K7QF-92MD-WX4T-HB3N"
play "the admin login that is not there" '' "SAYS='Error: something'; $login"
check "$code" 1 "stops"
silent "Starting password"
play "a server in use" '' "SAYS='This server has its account already.'; ${login/UPDATE=0/UPDATE=1}"
check "$code" 0 "goes on"
silent "Starting password"

# Taking it off again.
sed '$d' "$here/deploy/uninstall.sh" > "$work/uninstall.sh"
lines='drive.example.com {\n\treverse_proxy https://opsdesk-drive:9443 {\n\t\theader_up Host {host}\n\t}\n}\n'
others='other.example.com {\n\trespond hello\n}\n\nwww.drive.example.com {\n\trespond hi\n}\n'
# remove NAME ANSWERS OPTIONS: with one file on the server, or FOUND.
remove() {
  printf '%b' "$2" > "$work/answers"
  rm -rf "${work:?}/calls" "${work:?}/etc" "${work:?}/blobs"
  mkdir -p "$work/etc" "$work/blobs/blobs" "$work/blobs/people/ab" "$work/blobs/mine"
  printf 'DOMAIN=drive.example.com\nBEHIND_PROXY=docker:caddy\nBLOBS_PATH=%s\nBACKUP_PATH=/mnt/copy\n' "$work/blobs" > "$work/etc/.env"
  touch "$work/etc/docker-compose.yml"
  printf '%b' "$others\n$lines" > "$work/Caddyfile"
  (
    export TERMINAL="$work/answers" INSTALL_DIR="$work/etc" UNIT_DIR="$work/etc" LOCK="$work/lock"
    # shellcheck source=/dev/null
    source "$work/uninstall.sh"
    id() { echo 0; }
    flock() { :; }
    systemctl() { echo "systemctl $*" >> "$work/calls"; }
    touch "$work/etc/opsdesk-drive-update.timer"
    docker() {
      echo "docker $*" >> "$work/calls"
      case "$*" in
        *psql*) echo "${FOUND:-1 2000000}" ;;
        inspect*Mounts*) printf '/etc/caddy/Caddyfile %s\n' "$work/Caddyfile" ;;
        *"caddy validate"*) [ -z "${REFUSED:-}" ] ;;
        *--images*) echo opsdesk-drive-server:1 ;;
      esac
    }
    # shellcheck disable=SC2086
    main $3
  ) > "$work/out" 2>&1
  code=$?
  name="$1"
}
remove "uninstalling without the files" '2\nDELETE\n' ""
check "$code" 0 "works"
says "(1 file, 2.0MB)"
says "Nobody can bring the files back"
check "$(cat "$work/Caddyfile")" "$(printf '%b' "$others")" "only our lines are gone"
check "$(grep -c 'down --remove-orphans --volumes' "$work/calls")" 1 "deletes the files"
check "$(ls "$work/blobs")" mine "and nothing else in that folder"
check "$([ -d "$work/etc" ] && echo there)" "" "leaves no settings"
says "The backups in /mnt/copy stay."
remove "uninstalling with the files kept" '1\n' ""
check "$code" 0 "works"
check "$(grep -c -- '--volumes' "$work/calls")" 0 "deletes nothing"
check "$(head -n 1 "$work/calls" | grep -c .; grep -c 'disable -q --now opsdesk-drive-update.timer' "$work/calls")" "$(printf '1\n1')" "no longer updates"
check "$([ -f "$work/etc/opsdesk-drive-update.timer" ] && echo there)" "" "leaves no timer"
check "$([ -f "$work/etc/.env" ] && [ -d "$work/blobs/blobs" ] && echo there)" there "keeps files and settings"
check "$(cat "$work/Caddyfile")" "$(printf '%b' "$others")" "only our lines are gone"
remove "uninstalling after all not" '2\ndelete\n' ""
check "$code" 1 "stops"
says "Nothing was changed."
check "$(grep -cE ' down|reload' "$work/calls")" 0 "changes nothing"
remove "uninstalling, stopped" 'x\nq\n' ""
check "$code" 1 "stops"
FOUND="0 0" remove "uninstalling an empty server" '2\n' ""
check "$code" 0 "needs no second yes"
FOUND="0 0 3" remove "uninstalling with other people" 'x\nq\n' ""
says "(0 files, 0B, of 3 people)"
FOUND="0 0 3" remove "uninstalling with other people, who have no files yet" '2\nq\n' ""
check "$code" 1 "asks once more"
REFUSED=1 remove "uninstalling when Caddy objects" '' --delete-files
check "$code" 0 "goes on"
check "$(cat "$work/Caddyfile")" "$(printf '%b' "$others\n$lines")" "its file is as before"
says "still in"
rm -rf "${work:?}/etc"
( export INSTALL_DIR="$work/etc"; source "$work/uninstall.sh"; id() { echo 0; }; main ) > "$work/out" 2>&1
code=$?
name="uninstalling what is not there"
check "$code" 1 "stops"
says "is not in"

# The files for photo search, from a pretend release.
mkdir "$work/release"
printf 'one' > "$work/release/a.bin"
printf 'two' > "$work/release/b.bin"
# Git Bash on Windows has paths that its curl does not know.
release="file://$(cygpath -m "$work/release" 2> /dev/null || echo "$work/release")"
sums="$(cd "$work/release" && sha256sum a.bin b.bin | sed 's/ [ *]/ /')"
model='
  MODEL_URL="$release"
  compose() {
    echo "compose $*" >> "$work/calls"
    case "$*" in
      exec*) [ -f "$work/etc/there" ] ;;
      cp*) ls -l "$3" >> "$work/calls" 2>&1 || ls -l "$2" >> "$work/calls"; touch "$work/etc/there" ;;
    esac
  }
  get_photo_model; echo went on'
play "photo search files" '' "MODEL_FILES='$sums'; $model"
check "$(grep -c '^compose cp .*photo-model drive-server:/data/' "$work/calls")" 1 "puts them into the server"
check "$(grep -cE '^-.*(a.bin|b.bin|version-1)' "$work/calls")" 3 "all of them"
check "$(find "$work/etc" -mindepth 1)" "$work/etc/there" "leaves nothing behind"
play "photo search files are there" '' "touch \$work/etc/there; MODEL_FILES='$sums'; $model"
check "$(grep -c '^compose cp' "$work/calls")" 0 "does not fetch them again"
play "photo search files that are wrong" '' "MODEL_FILES='${sums//[1-9]/0}'; $model"
check "$(grep -c '^compose cp' "$work/calls")" 0 "does not use them"
says "Everything else works."
says "went on"
play "without photo search" '' "echo PHOTO_SEARCH=off > \"\$ENV_FILE\"; $model"
check "$([ -f "$work/calls" ] && echo asked)" "" "does nothing"
exit $failed
