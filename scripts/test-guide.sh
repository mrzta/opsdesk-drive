#!/usr/bin/env bash
# Plays through the questions of deploy/install.sh with a pretend server. Installs and changes nothing.
# usage: scripts/test-guide.sh, or PART=night scripts/test-guide.sh for only one of its parts
# The commands to play are texts, which shellcheck cannot follow into the functions of the installer.
# Each one runs in a subshell of its own, so that nothing is left over for the next.
# shellcheck disable=SC1091,SC2016,SC2030,SC2031,SC2034,SC2317,SC2329
set -uo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
# Would be taken over by the installer.
unset DRIVE_IMAGE VERSION POSTGRES_DB BLOBS_PATH
# Each part, from one line with "# ---" to the next, runs in a process of its own, and all at the same time.
if [ -z "${PART:-}" ]; then
  logs="$(mktemp -d)"
  failed=0
  mapfile -t parts < <(sed -n 's/^# --- //p' "$0")
  for part in "${parts[@]}"; do PART="$part" bash "$0" > "$logs/$part" 2>&1 & done
  for part in "${parts[@]}"; do wait -n || failed=1; done
  for part in "${parts[@]}"; do cat "$logs/$part"; done
  echo "$(cat "$logs"/* | grep -c '^ok ') checks are fine, $(cat "$logs"/* | grep -c '^FAIL') are not"
  rm -rf "$logs"
  exit "$failed"
fi
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failed=0
# Everything but the last line, which starts it.
sed '$d' "$here/deploy/install.sh" > "$work/functions.sh"
[[ "$(tail -n 1 "$here/deploy/install.sh")" == "main "* ]] || { echo "FAIL  the last line does not start it"; exit 1; }

# play NAME ANSWERS COMMANDS: runs COMMANDS with the functions of the installer. ANSWERS are typed in.
play() {
  printf '%b' "$2" > "$work/answers"
  rm -rf "${work:?}/calls" "${work:?}/etc"
  mkdir "$work/etc"
  (
    export TERMINAL="$work/answers" INSTALL_DIR="$work/etc"
    # shellcheck source=/dev/null
    source "$work/functions.sh"
    GUIDED="" PROXY="" DOCKER_ACCEPTED="" PHOTO_SEARCH="" WEB_INTERFACE="" UPDATE=0 VERSION=v0.0.0
    AUTO_UPDATE="" AUTOMATIC="" ANSWERED="" RESTORE="" PRIVATE_DNS="" LOCK="$work/lock"
    DATA_DIR="" BACKUP="" MOVE_TO="" MOVED_FROM="" PROXY_NETWORK="" EDIT_PROXY=""
    BUCKET="" NEW="" NO_RESTORE="" EMPTY="" OWN_SERVER="" NOTHING_TO_MOVE="" PIECES_ASIDE="" TLS="" PORT="" IPV6="" UNDO=""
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

# A machine with a web server in a container.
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

# The folder for the files. The pretend server has it in the folder of this test.
folder='
  is_system_folder() { return 1; }
  mkdir -p "$work/etc/disk/full/x"; touch "$work/etc/disk/file"
  exec 3< "$TERMINAL"'
there="$work/etc/disk"

# A server that is here already: whether somebody uses it (USED), how a restore ends (BROKEN), and whether a part of it
# is back then (BACK). The name of the database is beside what is asked of it.
restore='
  docker() { [ "$*" != "volume inspect opsdesk-drive_pgdata" ] || [ -z "${NEVER_RAN:-}" ]; }
  compose() {
    echo "compose $*${POSTGRES_DB:+ in $POSTGRES_DB}" >> "$work/calls"
    case "$*" in
      *" in-use") echo "INFO connecting"; if [ "$POSTGRES_DB" = drive ]; then echo "${USED-no}"; else echo "${BACK-no}"; fi ;;
      *" restore") if [ -n "${BROKEN:-}" ]; then echo "Error: \"$BROKEN\""; return 1; fi; echo "Everything is back." ;;
      *"CREATE DATABASE"*) [ -z "${FULL:-}" ] ;;
      *" pull "*) [ -z "${OFFLINE:-}" ] ;;
      "ps -q --status running postgres") echo c1 ;;
    esac
  }
  printf "DOMAIN=drive.example.com\nPOSTGRES_USER=drive\nPOSTGRES_DB=drive\nBLOBS_PATH=drive_blobs\n" > "$ENV_FILE"
  echo "exit 0" > "$INSTALL_DIR/upgrade-postgres.sh"
  try_bucket() { :; }; settle_network() { :; }; only_one() { :; }
  start_all() { echo "started" >> "$work/calls"; }
  trap cleanup EXIT
  pending() { echo /mnt/copy > "$RESTORE_MARK"; touch "$SETUP_MARK"; }'
ran() { grep -- "$1" "$work/calls" 2> /dev/null | grep -c .; }
left() { (cd "$work/etc" && find . -name '*not-finished' | sort | tr '\n' ' '); }
settle='settle_restore; echo "RESTORE=$RESTORE BACKUP=$BACKUP EMPTY=$EMPTY"'

# A part that breaks off in the middle would look fine otherwise.
ended=""
eval "$(sed -n "/^# --- $PART\$/,/^# --- /p" "$0")
ended=1"
if [ -z "$ended" ]; then echo "FAIL  the part '$PART' broke off"; failed=1; fi
exit "$failed"

# --- questions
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

play "no Docker beside a cluster" 'y\n' 'has_kubernetes() { :; }; DOCKER_ACCEPTED=1; accept_docker; echo went on'
check "$code" 1 "stops"
says "on a machine of its own"
play "Docker beside a cluster" '' 'touch "$work/etc/docker"; has_kubernetes() { :; }; accept_docker; echo went on'
says "went on"

# --- proxies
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

# --- ports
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
play "lines for another port" 'y\n' "$caddy; add_to_caddy; PORT=9444; add_to_caddy || echo by hand"
says "by hand"
check "$(grep -c '^drive.example.com {$' "$work/etc/Caddyfile")" 1 "are not added beside the old ones"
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

# A port that is not for a web server to share, such as that of a page to look after containers.
play "a port that somebody has" '' 'port_user() { [ "$1" != 9443 ] || echo docker:portainer; }; PORT=9443 TLS=self-signed DOMAIN=x; check_ports'
check "$code $(grep -c 'behind-proxy' "$work/out")" "1 0" "stops"
says "Port 9443 is already used by the container 'portainer'."
says "Choose another one with --port."
play "the port of the drive itself" '' 'port_user() { echo docker:opsdesk-drive-caddy-1; }; PORT=443 TLS=auto; check_ports; echo went on'
says "went on"
play "from a proxy to a server of its own" '' "$docker; PROXY=docker:caddy; settings > /dev/null; PROXY=off TLS=self-signed PORT=443; choose; settings"
check "$code" 0 "works"
for line in BEHIND_PROXY= PROXY_LINE= HTTPS_PUBLISH=443 TLS_MODE=self-signed; do check "$(grep -cx -- "$line" "$work/out")" 1 "$line"; done

# --- folders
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

# --- moving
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
play "moving when the disk with the files is missing" '' "$move; rm -rf \"\$old\"; check_data_dir; echo went on"
check "$code" 1 "stops"
says "The folder with your files is not there: $there/old"
says "Your files are on that disk, so the drive waits for it."
check "$(grep '^BLOBS_PATH=' "$work/etc/.env") $([ -e "$there/old" ] && echo made)" "BLOBS_PATH=$there/old " "changes nothing, and makes no empty one"
play "a new server whose disk went away" '' "$move; rm -rf \"\$old\"; touch \"\$SETUP_MARK\"; in_use() { echo no; }; check_data_dir; write_settings > /dev/null; move_files; cat \"\$ENV_FILE\""
check "$code" 1 "needs its passwords"
play "a new server that takes another disk" '' "$move; printf 'POSTGRES_PASSWORD=x\nAPI_TOKEN=x\n' >> \"\$ENV_FILE\"; rm -rf \"\$old\"; touch \"\$SETUP_MARK\"; in_use() { echo no; }
  check_data_dir; settings > /dev/null; move_files; cat \"\$ENV_FILE\""
check "$code" 0 "goes on"
says "BLOBS_PATH=$there/new"
check "$([ -e "$there/old" ] && echo made)$([ -e "$work/calls" ] && echo asked)" "" "without the old folder"
play "a new server that somebody uses after all" '' "$move; rm -rf \"\$old\"; touch \"\$SETUP_MARK\"; in_use() { echo yes; }; check_data_dir; echo went on"
check "$code" 1 "waits for its disk"
# Back to where the files were before, with one more that came meanwhile.
id=11111111-1111-4111-8111-111111111111
play "moving back" '' "$move; mkdir -p \"\$new/blobs/cd\"; echo more > \"\$new/blobs/cd/3\"; echo $id > \"\$new/database.txt\"; echo $id > \"\$old/database.txt\"
  echo BLOBS_PATH=\$new > \"\$ENV_FILE\"; DATA_DIR=\$old; check_data_dir; move_files; cat \"\$ENV_FILE\""
check "$code" 0 "works"
says "BLOBS_PATH=$there/old"
check "$(cat "$there/old/blobs/ab/1" "$there/old/blobs/cd/3" | tr '\n' ' ')" "one more " "all files are there"
play "moving to the folder of another database" '' "$move; mkdir -p \"\$new/blobs\"; echo $id > \"\$new/database.txt\"; echo ${id//1/2} > \"\$old/database.txt\"; check_data_dir; echo went on"
check "$code" 1 "stops"
play "moving to a folder that nobody knows" '' "$move; mkdir -p \"\$new/blobs\"; echo These files were here > \"\$new/database.txt\"; cp \"\$new/database.txt\" \"\$old/\"; check_data_dir; echo went on"
check "$code" 1 "stops"
play "moving into another drive" '' "$move; mkdir -p \"\$new/blobs\"; check_data_dir; echo went on"
check "$code" 1 "stops"
says "There is something in $there/new already."

# --- backups
# The folder for backups.
backup="$folder"'
  mkdir -p "$work/etc/disk/empty/lost+found" "$work/etc/disk/old/databases"; touch "$work/etc/disk/old/$BACKUP_MARKER"
  chown() { echo "chown $*" >> "$work/calls"; }
  stat() { echo 1; }
  printf "DOMAIN=drive.example.com\nBLOBS_PATH=drive_blobs\n" > "$ENV_FILE"
  keep() { check_backup; write_backup_settings; cat "$ENV_FILE"; }'
play "folders of the system for backups" '' '
  for dir in /etc /root /home /mnt /mnt/../etc /srv/ /var/lib/docker/x "$INSTALL_DIR/copies"; do
    [[ "$(backup_problem "$(full_path "$dir")")" == *"is for the system itself"* ]] || echo "took $dir"
  done; echo end'
check "$(cat "$work/out")" end "are refused"
play "an empty folder for backups" '' "$backup; BACKUP=\$work/etc/disk/full/../empty; keep"
check "$code" 0 "is taken"
says "BACKUP_PATH=$there/empty"
check "$(cat "$work/calls")" "chown 10001:10001 $there/empty" "becomes the server's"
play "a folder for backups with something in it" '' "$backup; BACKUP=\$work/etc/disk/full; keep"
check "$code $([ -e "$work/calls" ] && echo changed)" "1 " "stops, and changes nobody's folder"
says "There is something in $there/full already."
play "a folder that has backups already" '' "$backup; BACKUP=\$work/etc/disk/old; keep"
check "$code $(cat "$work/calls")" "0 chown 10001:10001 $there/old" "is taken"
play "a whole disk for backups" '' "$backup; is_whole_disk() { :; }; BACKUP=\$work/etc/disk/full; keep"
check "$code $(cat "$work/calls")" "0 chown 10001:10001 $there/full/blobs $there/full/databases $there/full/people" "keeps its owner"
check "$([ -d "$there/full/databases" ] && [ -d "$there/full/x" ] && echo both)" both "has room for both"
play "a whole disk for backups, once more" '' "$backup; is_whole_disk() { :; }; BACKUP=\$work/etc/disk/full; keep; keep"
check "$code $(grep -c "full\$" "$work/calls")" "0 0" "still keeps its owner"
play "a whole disk with folders of the same name" '' "$backup; is_whole_disk() { :; }; mkdir \$work/etc/disk/full/blobs; BACKUP=\$work/etc/disk/full; keep"
check "$code $([ -e "$work/calls" ] && echo changed)" "1 " "stops, and changes nobody's folder"
play "a folder for backups from before" '' "$backup; unset -f is_system_folder; is_system_folder() { :; }; echo BACKUP_PATH=\$work/etc/disk/full >> \"\$ENV_FILE\"; BACKUP=\$work/etc/disk/full; keep"
check "$code" 0 "is not refused now"
play "an update with a folder for backups from before" '' "$backup; is_system_folder() { :; }; echo BACKUP_PATH=/etc >> \"\$ENV_FILE\"; keep"
check "$code $([ -e "$work/calls" ] && echo changed)" "0 " "changes nothing about it"
says "BACKUP_PATH=/etc"

play "a disk with backups at /mnt itself" '' "$backup; is_system_folder() { :; }; is_whole_disk() { :; }; RESTORE=\$work/etc/disk/old; keep"
check "$code" 0 "can be put back"
says "BACKUP_PATH=$there/old"

# The keys of a bucket.
bucket="$docker; BACKUP=s3://copies BACKUP_S3_ENDPOINT=https://s3.example.com BACKUP_S3_REGION= BACKUP_S3_ACCESS_KEY=a BACKUP_S3_SECRET_KEY='b/c+d='"
play "a bucket" '' "$bucket; choose_bucket; settings > /dev/null; write_backup_settings; cat \"\$ENV_FILE\""
check "$code" 0 "is taken"
says "BACKUP_S3_REGION='us-east-1'"
says "BACKUP_S3_SECRET_KEY='b/c+d='"
for key in ENDPOINT REGION ACCESS_KEY SECRET_KEY; do
  play "a bucket with a backslash in its $key" '' "$bucket; BACKUP_S3_$key='https://x\\'; choose_bucket; echo went on"
  check "$code $(grep -c 'no spaces, quotes or backslashes' "$work/out")" "1 1" "stops"
done
wrong="$bucket; BACKUP_S3_SECRET_KEY=wrong
  compose() { grep -q \"SECRET_KEY='right'\" \"\$ENV_FILE\" || { echo 'Error: \"The key is wrong.\"'; return 1; }; }
  choose_bucket; settings > /dev/null; write_backup_settings; try_bucket; echo went on; cat \"\$ENV_FILE\""
play "a bucket with a wrong key" 'https://s3.example.com\n\nb\nright\n' "$wrong"
says "The bucket cannot be used: The key is wrong."
says "went on"
says "BACKUP_S3_ACCESS_KEY='b'"
says "BACKUP_S3_SECRET_KEY='right'"
play "a bucket with a wrong key at night" 'https://s3.example.com\n\nb\nright\n' "AUTOMATIC=1; $wrong"
check "$code" 1 "does not ask anybody"
says "and run this again."
silent "went on"
play "from a folder to a bucket" '' "$backup; BACKUP=\$work/etc/disk/old; keep > /dev/null; $bucket; write_backup_settings_again() { choose_bucket; write_backup_settings; }; write_backup_settings_again; cat \"\$ENV_FILE\""
check "$(grep -cE "^(BACKUP_PATH|BACKUP_DIR)=$" "$work/out") $(grep -c "^BACKUP_S3_ACCESS_KEY='a'$" "$work/out")" "2 1" "forgets the folder"
play "from a bucket to a folder" '' "$backup; $bucket; choose_bucket; write_backup_settings; BACKUP=\$work/etc/disk/old BUCKET=; keep"
check "$(grep -cE '^BACKUP_S3_[A-Z_]*=$' "$work/out") $(grep -c "^BACKUP_PATH=$there/old$" "$work/out")" "5 1" "forgets the key"
play "no backups any more" '' "$backup; $bucket; choose_bucket; write_backup_settings; BACKUP=off BUCKET=; write_backup_settings; cat \"\$ENV_FILE\""
check "$(grep -cE '^BACKUP_[A-Z0-9_]*=$' "$work/out") $(grep -cE '^BACKUP_[A-Z0-9_]*=.' "$work/out")" "7 0" "forgets both"
play "a bucket with two dots" '' "$bucket; BACKUP=s3://my..copy; choose_bucket; echo went on"
check "$code" 1 "stops"

# --- once-more
# Another try with other answers, as the setup page does it, while nobody uses the server.
again="$docker; $folder; chown() { :; }"'
  first() { check_data_dir; settings > /dev/null; grep PASSWORD "$ENV_FILE"; NEW=1 TLS="" PORT="" PROXY="" PROXY_NETWORK="" DATA_DIR="" MOVE_TO="" NOTHING_TO_MOVE=""; }'
play "behind a proxy first, then not" '' "$again; PROXY=docker:caddy; DATA_DIR=\$work/etc/disk/one; first; TLS=auto; PORT=443; check_data_dir; settings; echo \"UPDATE=\$UPDATE\""
check "$code" 0 "works"
check "$(grep '^POSTGRES_PASSWORD' "$work/out" | uniq | wc -l)" 1 "the password of the database stays"
for line in BEHIND_PROXY= TLS_MODE=auto HTTPS_PORT=443 HTTPS_PUBLISH=443 BLOBS_PATH=drive_blobs PROXY_NETWORK= UPDATE=0; do
  check "$(grep -cx -- "$line" "$work/out")" 1 "$line"
done
check "$(find "$work/etc" -maxdepth 1 -name 'docker-compose.*.yml')" "" "nothing of the first try is left"
check "$([ -e "$work/etc/setup-not-finished" ] && echo there)" there "it is not finished yet"
play "behind a proxy first, then at home" '' "$again; PROXY=docker:caddy; first; TLS=self-signed; PORT=443; DOMAIN=192.168.1.20; check_data_dir; choose; check_domain 192.168.1.20; settings"
check "$code" 0 "works"
says "TLS_MODE=self-signed"
says "HTTPS_PUBLISH=443"
play "the same folder again" '' "$again; DATA_DIR=\$work/etc/disk/one; first; DATA_DIR=\$work/etc/disk/one; check_data_dir; settings; page_folder \$work/etc/disk/one"
check "$code" 0 "works"
says "BLOBS_PATH=$there/one"
says "folder=$there/one"
play "an update" '' "$again; PROXY=docker:caddy; first > /dev/null; NEW=''; rm \"\$SETUP_MARK\"; settings"
says "BEHIND_PROXY=docker:caddy"
check "$([ -e "$work/etc/setup-not-finished" ] && echo there)" "" "is not a new server"
play "a server that answers" '' "$again; first > /dev/null; local_curl() { echo '{\"status\":\"ok\"}'; }; forget() { :; }; TLS=self-signed; check_https"
check "$code $([ -e "$work/etc/setup-not-finished" ] && echo there)" "0 " "is finished"

# --- restoring
play "a backup that comes back" '' "$restore; pending; RESTORE=/mnt/copy UPDATE=1; start"
check "$code $(ran '^started')" "0 1" "starts the server"
check "$(ran ' restore in drive_restored$') $(ran 'ALTER DATABASE "drive" RENAME TO "drive_[0-9_]*"; ALTER DATABASE "drive_restored" RENAME TO "drive"')" "1 1" "goes beside the empty one, and then in its place"
check "$(ran 'DROP DATABASE "drive_[0-9_]*"')" 1 "the empty one is not kept"
check "$(left)" "./setup-not-finished " "it is finished only when it answers"
play "a backup that does not come back" '' "$restore; pending; RESTORE=/mnt/copy UPDATE=1 BROKEN='12 file pieces are damaged.'; start"
check "$code $(ran '^started') $(ran ' start drive-server') $(ran 'ALTER')" "1 0 0 0" "starts no empty server, and changes nothing"
says "ERROR: The backup was not put back: 12 file pieces are damaged."
says "--without-restore"
check "$(cat "$work/etc/restore-not-finished")" /mnt/copy "is remembered"
play "a backup that comes back in part" '' "$restore; pending; RESTORE=/mnt/copy UPDATE=1 BROKEN='x has none.' BACK=yes; start"
check "$code $(ran '^started') $(ran 'ALTER') $(ran 'DROP DATABASE "drive_[0-9_]*"')" "1 0 1 1" "is kept, and does not start the server"
says "Only a part of the backup was put back: x has none."
check "$(left)" "./restore-not-finished ./setup-not-finished " "is remembered"
play "trying a backup again that is worse by now" '' "$restore; pending; RESTORE=/mnt/copy UPDATE=1 BROKEN='x has none.' BACK=yes USED=yes; start"
check "$code $(ran '^started') $(ran 'ALTER')" "1 0 0" "keeps what was back before"
says "What was there before is as it was."
play "trying a backup again that is better by now" '' "$restore; pending; RESTORE=/mnt/copy UPDATE=1 USED=yes; start"
check "$code $(ran 'ALTER') $(ran 'DROP DATABASE "drive_[0-9_]*"')" "0 1 0" "keeps the database from before beside it"
says "is kept in PostgreSQL, as drive_"
play "a restore without room for another database" '' "$restore; pending; RESTORE=/mnt/copy UPDATE=1 USED=yes BACK= FULL=1; start"
check "$code $(ran '^started') $(ran 'ALTER')" "1 0 0" "changes nothing"
says "Is the disk full?"
play "an update of a server that runs" '' "$restore; UPDATE=1; start"
check "$code $(ran 'pg_dump') $(ran '^started')" "0 1 1" "saves the database first"

play "an update before the backup is back" '' "$restore; pending; $settle"
check "$code" 0 "puts the backup back first"
says "RESTORE=/mnt/copy BACKUP= EMPTY="
play "the night before the backup is back" '' "$restore; pending; AUTOMATIC=1; $settle"
check "$code $(ran 'in-use')" "0 0" "changes nothing"
says "A backup still has to be put back here, so nothing is updated."
silent "RESTORE="
play "another place for the backup" '' "$restore; pending; RESTORE=/mnt/other; $settle"
says "RESTORE=/mnt/other BACKUP= EMPTY="
play "an update when there is something already" '' "$restore; pending; USED=yes; $settle"
check "$code" 1 "asks first"
says "To go on with what is there, add --without-restore."
says "To put the backup in its place, add --restore-from same."
silent "RESTORE="
play "the same place again" '' "$restore; pending; USED=yes RESTORE=same; $settle"
check "$code" 0 "is allowed when somebody says so"
says "RESTORE=/mnt/copy BACKUP= EMPTY="
play "the same place, when there is none" '' "$restore; RESTORE=same; $settle"
check "$code" 1 "stops"
play "a mark that has lost its place" '' "$restore; : > \"\$RESTORE_MARK\"; $settle"
check "$code" 1 "does not start an empty server"
says "it is not known any more from where"
play "a mark that has lost its place, and another place" '' "$restore; : > \"\$RESTORE_MARK\"; RESTORE=/mnt/other; $settle"
says "RESTORE=/mnt/other"
play "an empty drive instead of the backup" '' "$restore; pending; NO_RESTORE=1 UPDATE=1; $settle; start"
check "$code $(ran '^started') $(ran ' restore$')" "0 1 0" "is started"
says "RESTORE= BACKUP=off EMPTY=1"
check "$(left)" "./setup-not-finished " "the backup is settled"
play "going on with what is there" '' "$restore; pending; USED=yes NO_RESTORE=1; $settle; start"
check "$code $(ran '^started') $(ran 'ALTER')" "0 1 0" "keeps it"
says "RESTORE= BACKUP= EMPTY="
play "pieces of a backup that nobody wants" '' "$restore; $folder; chown() { :; }; pending; mkdir -p \$work/etc/disk/d/blobs/ab \$work/etc/disk/d/people/p; echo piece > \$work/etc/disk/d/blobs/ab/1
  set_env_value BLOBS_PATH \$work/etc/disk/d; NO_RESTORE=1 UPDATE=1; $settle; start; data_line"
check "$code" 0 "do not stop it"
check "$(cat "$there"/d/before-*/blobs/ab/1) $([ -d "$there/d/blobs/tmp" ] && echo new) $(find "$there/d/blobs" -type f)" "piece new " "go aside, and the drive begins with an empty folder"
says "Only if nobody needs that folder any more"
says "  rm -rf $there/d/before-"
play "an empty drive without such pieces" '' "$restore; $folder; chown() { :; }; pending; mkdir -p \$work/etc/disk/d/blobs/tmp
  set_env_value BLOBS_PATH \$work/etc/disk/d; NO_RESTORE=1 UPDATE=1; $settle; start; data_line"
silent "delete it with:"
play "the questions when the backup is not back" '\n' "$restore; pending; guide; echo went on"
says "Its backup in /mnt/copy is not back yet, and is put back first."
says "went on"
play "the questions before an empty drive" '\nn\n' "$restore; pending; NO_RESTORE=1; guide; echo went on"
says "It begins with an EMPTY drive"
says "Please type y for yes"
silent "went on"
play "the questions when there is something already" '\n' "$restore; pending; USED=yes; guide; echo went on"
check "$code" 1 "asks first"
silent "went on"
play "a new server from the page before the backup is back" '' "$restore; pending; NEW=1; $settle"
check "$code" 1 "stops"
play "the place of a backup" '' "$docker; RESTORE=/mnt/copy; sync() { echo \"sync \$*\"; }; settings"
says "sync $work/etc/restore-not-finished.new"
check "$(cat "$work/etc/restore-not-finished") $([ -e "$work/etc/restore-not-finished.new" ] && echo both)" "/mnt/copy " "is there as a whole or not at all"

# Whether there is room, from the list of the pieces that the newest backup needs. This one has two of 1 MiB.
room="$restore; $folder"'
  piece() { printf "aaaaaaaaaaaaaaaa\000\000\020\000\000\000\000\000bbbbbbbbbbbbbbbb"; }
  mkdir -p "$work/etc/disk/copy/databases/20270101-1" "$work/etc/disk/copy/databases/20270102-1" "$work/etc/disk/copy/databases/20270103-1.unfinished"
  for one in 1 2 3; do piece; done > "$work/etc/disk/copy/databases/20270101-1/blobs.list"
  for one in 1 2; do piece; done > "$work/etc/disk/copy/databases/20270102-1/blobs.list"
  piece > "$work/etc/disk/copy/databases/20270103-1.unfinished/blobs.list"
  touch "$work/etc/disk/copy/databases/20270101-1/backup.json" "$work/etc/disk/copy/databases/20270102-1/backup.json"
  RESTORE="$work/etc/disk/copy" DATA_DIR="$work/etc/disk/new"'
play "what a backup needs" '' "$room; backup_kb \"\$RESTORE\""
check "$(cat "$work/out")" 2048 "is known from its list"
play "what a backup of several people needs" '' "$room; mkdir -p \"\$RESTORE/people\"; cp -R \"\$RESTORE/databases\" \$work/etc/disk/x; mkdir \"\$RESTORE/people/p1\"; mv \$work/etc/disk/x \"\$RESTORE/people/p1/databases\"; backup_kb \"\$RESTORE\""
check "$(cat "$work/out")" 4096 "is the sum"
play "a disk that is too small for the backup" '' "$room; FREE=104400; check_room; echo went on"
check "$code" 1 "stops"
says "There is not enough room for the backup in $there/new"
silent "went on"
play "a disk that is large enough" '' "$room; FREE=104600; check_room; echo went on"
says "went on"
play "a disk that has most of the backup already" '' "$room; mkdir -p \"\$DATA_DIR/blobs\"; du() { printf \"2000\\tx\"; }; FREE=102600; check_room; echo went on"
says "went on"
play "a backup in a bucket" '' "$room; RESTORE=s3://copies FREE=1; check_room; echo went on"
says "went on"

# --- page
play "a new server where somebody uses one" '' "$restore; touch \"\$SETUP_MARK\"; NEW=1 USED=yes; $settle"
check "$code" 1 "stops"
says "Somebody uses this server already."
play "a backup for a server that somebody uses" '' "$restore; RESTORE=/mnt/copy USED=yes; $settle"
check "$code $(left)" "1 " "stops"
play "a server that does not say whether it is used" '' "$restore; NEW=1 USED=; $settle"
check "$code" 1 "stops"
says "does not say whether somebody uses it"
play "a new server where nobody uses one" '' "$restore; NEW=1; $settle"
check "$code" 0 "goes on"
play "a new server where nothing ran yet" '' "$restore; NEVER_RAN=1 NEW=1 USED=yes; $settle"
check "$code $(ran .)" "0 0" "goes on"
play "a server without Docker" '' "$restore; docker() { return 1; }; NEW=1; $settle"
check "$code" 1 "does not count as one that nobody uses"
play "a server that is turned off" '' "$restore; eval \"\$(declare -f compose | sed 's/echo c1/echo/')\"; NEW=1 USED=yes; $settle"
check "$code $(tail -n 1 "$work/calls")" "1 compose --progress quiet stop postgres" "is off again after it was asked"
# With the real way to ask, up to Docker.
play "asking a server whose folder is gone" '' "$restore"'
  source <(sed -n "/^compose() {/,/^}/p" "$work/functions.sh")
  docker() {
    echo "docker $*" >> "$work/calls"
    case "$*" in
      *postgres) echo c1 ;;
      *in-use) bash -c '"'"'echo "asked $POSTGRES_DB,$BLOBS_PATH,$BACKUP_DIR,$BACKUP_S3_BUCKET." >> "$0"'"'"' "$work/calls"; echo yes ;;
    esac
  }
  echo "BACKUP_S3_BUCKET=my-copy" >> "$ENV_FILE"; touch "$INSTALL_DIR/docker-compose.data.yml"
  echo "used=$(in_use)"; compose ps'
says "used=yes"
check "$(ran '^asked drive,,,\.$') $(grep -- 'in-use$' "$work/calls" | grep -c 'data.yml') $(grep -- ' ps$' "$work/calls" | grep -c 'data.yml')" "1 0 1" "leaves the folders and the bucket out"

# What the setup page is told, and what it cannot do then.
page="$restore"'; check_system() { :; }; install_basics() { :; }; curl() { :; }; ip() { :; }; touch "$work/etc/docker"; answers_as_set() { [ -n "${ANSWERS:-}" ]; }'
play "the page before the backup is back" '' "$page; pending; for_page facts"
for line in restore_pending=yes restore=/mnt/copy used=no name=drive.example.com; do says "$line"; done
play "the page when the place of the backup is lost" '' "$page; : > \"\$RESTORE_MARK\"; for_page facts"
says "restore_pending=yes"
play "the page when there is something already" '' "$page; pending; USED=yes; for_page facts"
says "used=yes"
for what in start login; do
  play "the page, $what before the backup is back" '' "$page; pending; for_page $what"
  check "$code $(ran '^started') $(ran 'new-admin-login')" "1 0 0" "does nothing"
  says "so the drive stays off."
done
play "the page after a try that did not work" '' "$page; touch \"\$SETUP_MARK\"; port_user() { echo docker:opsdesk-drive-caddy-1; }; for_page facts"
says "unfinished=yes"
check "$(grep -xc 'port_443=' "$work/out") $(grep -xc 'port_free=9443' "$work/out") $(grep -c '^name=' "$work/out")" "1 1 0" "asks the questions again"
play "the page when a restored server was never reached" '' "$page; touch \"\$SETUP_MARK\"; USED=yes; for_page facts"
says "unfinished=yes"
says "name=drive.example.com"
play "the page when it was reached since then" '' "$page; touch \"\$SETUP_MARK\"; ANSWERS=1; for_page facts"
says "name=drive.example.com"
check "$(grep -c unfinished "$work/out") $(ran 'in-use') $(left)" "0 0 " "it is finished"
play "the page for a server that is there" '' "$page; port_user() { case \$1 in 443) echo nginx ;; 9443) echo docker:portainer ;; esac; }; for_page facts"
says "name=drive.example.com"
says "port_443=nginx"
says "port_free=9444"
silent "unfinished"
silent "restore"

# One drive on a machine, and its settings are where they are.
elsewhere='docker() { case "$*" in ps*) echo c1 ;; inspect*) echo "$IN" ;; esac; }; check_elsewhere; echo went on'
play "a drive in another folder" '' "IN=/srv/drive; $elsewhere"
check "$code" 1 "stops"
says "with its settings in /srv/drive."
says "-e INSTALL_DIR=/srv/drive"
play "a drive without its settings" '' "IN=\$INSTALL_DIR; $elsewhere"
check "$code" 1 "stops"
says "its settings are gone: $work/etc/.env"
play "a drive with its settings" '' "IN=/srv/drive; touch \"\$ENV_FILE\"; $elsewhere"
says "went on"
play "no drive yet" '' "docker() { :; }; check_elsewhere; echo went on"
says "went on"
play "the page with settings in another folder" '' '
  INSTALL_DIR=/srv/drive SKIP_DNS_CHECK=1 UNIT_DIR=/srv/units LOCK=/srv/lock bash -c "
    source \"\$0\"; docker() { echo \"docker \$*\"; }; port_user() { :; }
    for one in check_system accept_docker install_basics install_docker; do eval \"\$one() { :; }\"; done
    TERMINAL=/not/there; open_browser_page" "$work/functions.sh"'
for one in INSTALL_DIR UNIT_DIR LOCK SKIP_DNS_CHECK; do says "-e $one "; done
silent "-e VERSION"
says "--log-driver none"

# --- undoing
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
      ps*) set -- "${*: -1}"; echo "c-${1##*=}" ;;
      *Health*) echo "${HEALTH:-healthy}" ;;
      *Config.Image*) echo "image-of-${*: -1}" ;;
      *"{{.Id}}"*) set -- "${*: -1}"; echo "sha256:new-${1##*-}" ;;
      *RepoTags*) if [ "${*: -1}" = sha256:named ]; then echo 1; else echo 0; fi ;;
      "image ls -q "*) printf "sha256:old\nsha256:named\n" ;;
      *.Image*) echo "sha256:1" ;;
    esac
  }
  compose() {
    echo "compose $*" >> "$work/calls"
    case "$*" in
      *" pull "*) [ -z "${OFFLINE:-}" ] ;;
      "ps -q --status running postgres") echo c1 ;;
      *pg_table_size*) echo "${NEEDS:-}" ;;
      *pg_dump*) echo copy; [ -z "${NO_COPY:-}" ] ;;
    esac
  }
  answers_as_set() { [ -z "${SILENT:-}" ]; }
  settle_network() { :; }; try_bucket() { :; }; put_tables_back() { :; }
  trap cleanup EXIT
  mkdir "$INSTALL_DIR/certs"; echo old > "$INSTALL_DIR/certs/cert.pem"
  printf "DRIVE_VERSION=v1.0.0\n" > "$ENV_FILE"; echo old > "$INSTALL_DIR/Caddyfile"
  remember
  printf "DRIVE_VERSION=v2.0.0\n" > "$ENV_FILE"; echo new > "$INSTALL_DIR/Caddyfile"
  echo new > "$INSTALL_DIR/docker-compose.data.yml"; echo new > "$INSTALL_DIR/certs/cert.pem"'
play "an update that fails early" '' "$undo; fail 'No room.'"
check "$code" 1 "nothing was tried, so it is tried again"
says "ERROR: No room."
says "v1.0.0 runs as before, and nothing is lost."
check "$(cat "$work/etc/.env" "$work/etc/Caddyfile" "$work/etc/certs/cert.pem" | tr '\n' ' ')" "DRIVE_VERSION=v1.0.0 old old " "the files are as before"
check "$(find "$work/etc" -name '*data.yml' -o -name 'before-update')" "" "nothing new is left"
check "$(grep -cE '^docker stop|^compose' "$work/calls")" 0 "the server was not touched"
play "an update that cannot be downloaded" '' "$undo; OFFLINE=1 UPDATE=1; start"
check "$code $(cat "$work/etc/.env") $(grep -cE ' stop | up ' "$work/calls")" "1 DRIVE_VERSION=v1.0.0 0" "is tried again the next night"
play "an update that does not start" '' "$undo; UPDATE=1; echo 'exit 1' > \$INSTALL_DIR/upgrade-postgres.sh; start_all() { echo started >> \$work/calls; }; start"
check "$code $(cat "$work/etc/.env") $(grep -c '^started' "$work/calls")" "3 DRIVE_VERSION=v1.0.0 1" "is undone, and not tried again"
check "$(grep -c '^docker image rm sha256:old' "$work/calls") $(grep -c '^docker image rm sha256:named' "$work/calls")" "1 0" "leaves no image without a name"
starts="$undo; UPDATE=1; echo 'exit 0' > \$INSTALL_DIR/upgrade-postgres.sh; start_all() { echo started >> \$work/calls; }"
play "a copy of the database that breaks off" '' "$starts; NO_COPY=1; start"
check "$code $(cat "$work/etc/.env") $(grep -c '^started' "$work/calls")" "1 DRIVE_VERSION=v1.0.0 1" "is tried again the next night, and the drive is on"
check "$(find "$work/etc/backup" -type f)" "" "gives its room back"
play "a copy of the database that does not fit" '' "$starts; NEEDS=50000 FREE=150000; start"
check "$code $(cat "$work/etc/.env") $(grep -cE ' stop |pg_dump|^docker stop' "$work/calls")" "1 DRIVE_VERSION=v1.0.0 0" "does not even turn the drive off"
says "There is not enough room to save a copy of the database first"
play "a copy of the database that fits" '' "$starts; NEEDS=50000 FREE=160000; start; UNDO=''"
check "$code $(grep -c 'pg_dump' "$work/calls") $(cat "$work"/etc/backup/*.dump)" "0 1 copy" "is made"
play "a new version while the newest Caddy does not work here" '' "$starts; echo 'sha256:new-other sha256:new-caddy' > \$INSTALL_DIR/images-tried; start; UNDO=''"
check "$code $(grep -c '^docker tag sha256:1 image-of-c-caddy$' "$work/calls") $(grep -c '^docker tag sha256:1 image-of-c-postgres$' "$work/calls")" "0 1 0" "goes on with the one that runs"
play "that Caddy by itself" '' "$starts; echo sha256:new-caddy > \$INSTALL_DIR/images-tried; SAME_VERSION=caddy; start; UNDO=''"
check "$(grep -c '^docker tag sha256:1 image-of-c-caddy$' "$work/calls")" 0 "is tried when update.sh wants to"
play "only Caddy" '' "$undo; UPDATE=0 SAME_VERSION=caddy DRIVE_IMAGE=; echo 'exit 0' > \$INSTALL_DIR/upgrade-postgres.sh; start_all() { :; }; start"
check "$(grep ' pull ' "$work/calls")" "compose --progress quiet pull -q caddy drive-server" "is downloaded"
play "an update of a server that did not answer" '' "$undo; ANSWERED=; WAIT_TRIES=1; TLS=self-signed; local_curl() { return 1; }; sleep() { :; }; check_https"
check "$code $(cat "$work/etc/.env") $([ -e "$work/etc/before-update" ] && echo kept)" "1 DRIVE_VERSION=v2.0.0 " "is not to blame"
check "$(grep -c '^docker image rm' "$work/calls")" 0 "and the images from before stay"
play "an update of a server that does not run" '' "HEALTH=unhealthy; $undo; fail 'No room.'"
check "$code $(cat "$work/etc/.env")" "1 DRIVE_VERSION=v2.0.0" "is not undone"
# The whole of it, up to the first question about what is here.
off='check_system() { :; }; only_one() { :; }; settle_restore() { echo went on; exit 0; }; echo DOMAIN=x > "$ENV_FILE"
  docker() { case "$*" in ps*) echo c1 ;; *State.Status*) echo "${STATE:-exited}" ;; esac; }'
play "an older updater, with the drive turned off" '' "$off; main x --automatic"
check "$code" 0 "is fine"
says "The drive is turned off, so it stays as it is."
silent "went on"
play "an older updater, with the drive turned on" '' "$off; STATE=running; main x --automatic"
says "went on"
play "an older updater, after one that was cut off" '' "$off; mkdir \$INSTALL_DIR/before-update; touch \$INSTALL_DIR/before-update/images; main x --automatic"
says "went on"
play "somebody with the drive turned off" '' "$off; main x"
says "went on"
play "an older version" '' 'VERSION=v1.1.4; find_version; echo went on'
check "$code" 1 "is for its own script"
says "releases/download/v1.1.4/install.sh"
play "a newer version" '' 'VERSION=v1.1.10; find_version; echo went on'
says "went on"
play "an update that was cut off" '' "$undo; UNDO=''; remember; UNDO=''; cat \"\$BEFORE/.env\""
check "$(cat "$work/out")" "DRIVE_VERSION=v1.0.0" "can still be undone to the version before it"
tags() { grep -c '^docker tag sha256' "$work/calls"; }
play "one that was cut off, and nobody reaches it now" '' "$undo; UNDO='' ANSWERED=''; : > \$work/calls; SILENT=1; remember; echo \"ANSWERED=\$ANSWERED UNDO=\$UNDO\"; UNDO=''"
says "ANSWERED=1 UNDO=files"
check "$(tags)" 0 "the images from before stay the ones to go back to"
play "one that was cut off, and people use it" '' "$undo; UNDO='' ANSWERED=''; : > \$work/calls; remember; UNDO=''"
check "$(tags)" 3 "what runs now is what to go back to"

# --- night
# What the timer starts at night. The setup of the new version is one that only says how it went.
sed '$d' "$here/deploy/update.sh" > "$work/update.sh"
[[ "$(tail -n 1 "$here/deploy/update.sh")" == "{ main "*"; exit; }" ]] || { echo "FAIL  the last line of update.sh"; failed=1; }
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
    is_in() { if [[ " $1 " == *" $2 "* ]]; then echo "new-$2"; else echo "old-$2"; fi; }
    curl() {
      case "$*" in
        *latest*) printf 'HTTP/2 302\r\nlocation: https://github.com/x/releases/tag/%s\r\n' "${NEWEST-v1.1.10}" ;;
        *) printf 'echo "setup $* $VERSION${SAME_VERSION:+ $SAME_VERSION}" >> "%s"\necho "ERROR: It broke."\nexit %s\n' "$work/calls" "${CODE:-0}" > "${*: -1}" ;;
      esac
    }
    docker() {
      # Only whether the drive is turned off.
      case "$*" in
        *'{{.State}}'*) echo "${STATE:-running}"; return ;;
        # Caddy and PostgreSQL, which are the newest ones unless they are in NEWER. They run if they are in RUN.
        *service=caddy | *service=postgres) set -- "${*: -1}"; echo "${1##*=}"; return ;;
        "inspect -f {{.Config.Image}} {{.Image}} "*) echo "${*: -1}:tag $(is_in "${RUN:-}" "${*: -1}")"; return ;;
        "inspect -f {{.Image}} "*) is_in "${RUN:-}${DONE:-}" "${*: -1}"; return ;;
        "image inspect "*) set -- "${*: -1}"; is_in "${NEWER:-}" "${1%:tag}"; return ;;
        "pull -q "*:tag | "image rm"*) [ -z "${OFFLINE:-}" ]; return ;;
      esac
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
check "$code $(grep -c '^setup' "$work/calls") $(tail -n 1 "$work/calls")" "0 0 docker exec c1 drive-server update-worked" "changes nothing, and nothing is open any more"
night "no new version after one that failed" 'NEWEST=v1.1.9; echo v1.1.9 > "$INSTALL_DIR/update-failed"'
check "$code $([ -e "$work/calls" ] && echo asked)" "0 " "the owner still hears of it"
night "an older one" 'NEWEST=v1.1.8'
check "$code $(grep -c '^setup' "$work/calls")" "0 0" "is not installed"
night "GitHub that does not answer" 'NEWEST='
check "$code $([ -e "$work/calls" ] && echo asked)" "0 " "is asked the next night"
night "a release that is not complete" 'MISSING=1'
check "$code $(grep -c '^setup' "$work/calls")" "0 0" "is left for the next night"
night "a drive that is turned off" 'STATE=exited'
check "$code $([ -e "$work/calls" ] && echo asked)" "0 " "stays off"
says "turned off"
night "an image by hand" 'echo DRIVE_VERSION= >> "$ENV_FILE"'
check "$code $([ -e "$work/calls" ] && echo asked)" "0 " "stays"
night "a newer Caddy" 'NEWEST=v1.1.9; NEWER=caddy'
check "$code $(grep '^setup' "$work/calls")" "0 setup drive.example.com --automatic v1.1.9 caddy" "is installed with the same version"
night "newer ones of both" 'NEWEST=v1.1.9; NEWER="postgres caddy"'
check "$code $(grep '^setup' "$work/calls")" "0 setup drive.example.com --automatic v1.1.9 postgres caddy" "are installed together"
night "newer ones of both that do not work" 'NEWEST=v1.1.9; NEWER="postgres caddy"; CODE=3'
check "$code $(cat "$work/etc/images-tried") $([ -e "$work/etc/update-failed" ] && echo blamed)" "1 new-postgres new-caddy " "are not held against the version"
check "$(tail -n 1 "$work/calls")" "docker exec c1 drive-server update-failed The newest Caddy and PostgreSQL did not work here, so what was there before runs on. It broke." "the owner is told"
both='NEWEST=v1.1.9; NEWER="postgres caddy"; echo "new-postgres new-caddy" > "$INSTALL_DIR/images-tried"'
night "the night after that" "$both"
check "$code $(grep '^setup' "$work/calls")" "0 setup drive.example.com --automatic v1.1.9 postgres" "one of them is tried alone"
night "the next one alone" "$both; echo new-postgres >> \"\$INSTALL_DIR/images-tried\"; CODE=3"
check "$code $(grep '^setup' "$work/calls")" "1 setup drive.example.com --automatic v1.1.9 caddy" "is tried too"
check "$(tail -n 1 "$work/etc/images-tried") $(tail -n 1 "$work/calls" | grep -c 'The newest Caddy did not work here')" "new-caddy 1" "and remembered"
night "both after each was tried" "$both; printf 'new-postgres\nnew-caddy\n' >> \"\$INSTALL_DIR/images-tried\""
check "$code $(grep -c '^setup' "$work/calls" 2> /dev/null)" "0 0" "are not tried again"
says "were tried here before"
night "a newer one after that" "NEWEST=v1.1.9; NEWER=caddy; printf 'older-postgres older-caddy\nolder-caddy\n' > \"\$INSTALL_DIR/images-tried\""
check "$code $(grep -c '^setup' "$work/calls") $(cat "$work/etc/images-tried")" "0 1 " "is tried, and the old ones are forgotten"
night "a newer Caddy when something else is wrong" 'NEWEST=v1.1.9; NEWER=caddy; CODE=1'
check "$code $(cat "$work/etc/images-tried" 2> /dev/null)" "1 " "is tried again the next night"
check "$(tail -n 1 "$work/calls" | grep -c 'The newest Caddy could not be installed. It broke.')" 1 "the owner is told"
night "a newer Caddy that runs, with something wrong beside it" 'NEWEST=v1.1.9; NEWER=caddy; CODE=1; DONE=caddy'
check "$code $(tail -n 1 "$work/calls" | grep -c 'The newest Caddy is installed, but something is wrong. It broke.')" "1 1" "is not said to be missing"
night "a newer Caddy that was cut off" 'NEWEST=v1.1.9; NEWER=caddy; RUN=caddy; CODE=3; mkdir "$INSTALL_DIR/before-update"; cp "$ENV_FILE" "$INSTALL_DIR/before-update/"; touch "$INSTALL_DIR/before-update/images"'
check "$code $(grep -c '^setup' "$work/calls")" "1 1" "is done again, or undone"
night "a backup that is not back yet" 'echo /mnt/copy > "$INSTALL_DIR/restore-not-finished"; NEWER=caddy'
check "$code $([ -e "$work/calls" ] && echo asked) $([ -e "$work/etc/images-tried" ] && echo tried)" "0  " "comes before everything else"
says "A backup still has to be put back here, so nothing is updated."
night "a night without Docker's shop" 'NEWEST=v1.1.9; OFFLINE=1'
check "$code $(grep -c '^setup' "$work/calls" 2> /dev/null)" "0 " "changes nothing"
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
  STATE=exited; cp "$ENV_FILE" "$INSTALL_DIR/before-update/"; sed -i s/v1.1.9/v1.1.10/ "$ENV_FILE"'
check "$code $(grep -c '^setup' "$work/calls")" "0 1" "is done again"

# --- login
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
      "cp drive-server:"*) [ -f "$work/etc/there" ] ;;
      cp*) ls -l "$3" >> "$work/calls" 2>&1 || ls -l "$2" >> "$work/calls"; touch "$work/etc/there" ;;
    esac
  }
  get_photo_model; echo went on'
play "photo search files" '' "MODEL_FILES='$sums'; $model"
check "$(grep -c '^compose cp .*photo-model drive-server:/data/' "$work/calls")" 1 "puts them into the server"
check "$(grep -cE '^-.*(a.bin|b.bin|version-1)' "$work/calls")" 3 "all of them"
check "$(find "$work/etc" -mindepth 1)" "$work/etc/there" "leaves nothing behind"
play "photo search files are there" '' "touch \$work/etc/there; MODEL_FILES='$sums'; $model"
check "$(grep -c '^compose cp .*:/data/$' "$work/calls")" 0 "does not fetch them again"
play "photo search files that are wrong" '' "MODEL_FILES='${sums//[1-9]/0}'; $model"
check "$(grep -c '^compose cp .*:/data/$' "$work/calls")" 0 "does not use them"
says "Everything else works."
says "went on"
play "without photo search" '' "echo PHOTO_SEARCH=off > \"\$ENV_FILE\"; $model"
check "$([ -f "$work/calls" ] && echo asked)" "" "does nothing"

# --- uninstalling
# Taking it off again.
sed '$d' "$here/deploy/uninstall.sh" > "$work/uninstall.sh"
lines='drive.example.com {\n\treverse_proxy https://opsdesk-drive:9443 {\n\t\theader_up Host {host}\n\t}\n}\n'
others='other.example.com {\n\trespond hello\n}\n\nwww.drive.example.com {\n\trespond hi\n}\n'
# remove NAME ANSWERS OPTIONS COMMANDS: with one file on the server, or FOUND, and after COMMANDS.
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
    eval "${4:-}"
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
remove "uninstalling with a backup in a bucket" '2\nDELETE\n' "" 'echo BACKUP_S3_BUCKET=my-copy >> "$work/etc/.env"; mkdir "$work/blobs/before-20270101-120000"'
says "The backups in the bucket my-copy stay."
says "The files are deleted."
check "$(ls "$work/blobs")" mine "the pieces that were put aside go as well"
remove "uninstalling with the files in a bucket" '2\nDELETE\n' "" "echo \"S3_BUCKET='my-files'\" >> \"\$work/etc/.env\""
says "The encrypted pieces of the files in the bucket my-files stay"
silent "The files are deleted."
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
