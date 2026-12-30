#!/usr/bin/env bash
# Installs the server from a pretend GitHub on this machine, and lets it update itself to versions that work
# and to versions that do not. For a throwaway machine with systemd: it uses ports 5000, 5080 and 9443.
# usage: sudo DRIVE_IMAGE=<image to test> scripts/test-update.sh
set -uo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
image="$DRIVE_IMAGE"
unset DRIVE_IMAGE
export INSTALL_DIR=/opt/opsdesk-drive-test WAIT_TRIES=10
export OPSDESK_RELEASES=http://127.0.0.1:5080/releases OPSDESK_SOURCE=http://127.0.0.1:5080/source
export OPSDESK_IMAGE=127.0.0.1:5000/drive-server
out=$(mktemp)
failed=0
expect() {
  if [ "$2" = "$3" ]; then echo "ok    $1"; return; fi
  echo "FAIL  $1: got '$2', not '$3'"
  tail -n 25 "$out"
  lines=$(tail -n 25 "$out" | cut -c1-300)
  echo "::error title=Update: $1::got '$2', not '$3'%0A${lines//$'\n'/%0A}"
  failed=1
}

work=$(mktemp -d)
chmod 755 "$work"
docker run -d --name test-registry -p 127.0.0.1:5000:5000 registry:2 > /dev/null || exit 1
cat > "$work/github.py" <<'PY'
import http.server, os, sys
class Site(http.server.SimpleHTTPRequestHandler):
    def do_HEAD(self):
        if self.path != "/releases/latest":
            return super().do_HEAD()
        self.send_response(302)
        self.send_header("Location", "/releases/tag/" + open("latest").read().strip())
        self.end_headers()
os.chdir(sys.argv[1])
http.server.ThreadingHTTPServer(("127.0.0.1", 5080), Site).serve_forever()
PY
mkdir "$work/site"
python3 -I "$work/github.py" "$work/site" > /dev/null 2>&1 &
site=$!
trap 'kill "$site"' EXIT

# publish VERSION: its files are there, and it is the newest. Its image follows with "push".
publish() {
  mkdir -p "$work/site/releases/download/$1" "$work/site/source/$1"
  cp "$here/deploy/install.sh" "$work/site/releases/download/$1/"
  cp -r "$here/deploy" "$here/scripts" "$work/site/source/$1/"
  echo "$1" > "$work/site/latest"
}
push() { docker tag "${2:-$image}" "$OPSDESK_IMAGE:$1" && docker push -q "$OPSDESK_IMAGE:$1" > /dev/null && docker image rm "$OPSDESK_IMAGE:$1" > /dev/null; }
install_it() { bash "$work/site/releases/download/$(cat "$work/site/latest")/install.sh" "$@" > "$out" 2>&1; code=$?; }
# What the timer does at night, with all that the system gives to it and nothing else.
night() {
  local since
  since=$(date '+%Y-%m-%d %H:%M:%S')
  systemctl start opsdesk-drive-update.service 2> /dev/null
  code=$?
  systemctl reset-failed opsdesk-drive-update.service 2> /dev/null
  sleep 1
  journalctl -q -o cat -u opsdesk-drive-update.service --since "$since" > "$out"
}
said() { grep -c -- "$1" "$out"; }
set_to() { sed -n "s/^$1=//p" $INSTALL_DIR/.env; }
runs() { docker inspect -f '{{.Config.Image}} {{.State.Health.Status}} {{.HostConfig.RestartPolicy.Name}}' opsdesk-drive-drive-server-1 | sed 's/.*://'; }
query() { docker exec opsdesk-drive-postgres-1 psql -U drive -d opsdesk_drive -Atc "$1"; }
ask() {
  curl -s --cacert $INSTALL_DIR/certs/self-192.168.77.6.pem --connect-to 192.168.77.6:9443:127.0.0.1:9443 \
    -H "Authorization: Bearer $(set_to API_TOKEN)" "https://192.168.77.6:9443/$1"
}
# "true" or "false": whether it updates itself, as the apps hear it. Then the warnings.
told() { ask api/v1/usage | python3 -Ic 'import json,sys; u=json.load(sys.stdin); print(str(u["updates_itself"]).lower(), *[w["kind"] for w in u["warnings"]])'; }

mkdir -p /etc/systemd/system/opsdesk-drive-update.service.d
printf '[Service]\nEnvironment=OPSDESK_RELEASES=%s OPSDESK_SOURCE=%s OPSDESK_IMAGE=%s WAIT_TRIES=%s\n' \
  $OPSDESK_RELEASES $OPSDESK_SOURCE $OPSDESK_IMAGE $WAIT_TRIES > /etc/systemd/system/opsdesk-drive-update.service.d/test.conf

publish v9.0.0
push v9.0.0
install_it 192.168.77.6 --self-signed --port 9443 --no-photo-search
expect "a new server" "$code $(runs)" "0 v9.0.0 healthy unless-stopped"
expect "it says so" "$(said 'updates itself')" 1
expect "the timer runs" "$(systemctl is-active opsdesk-drive-update.timer) $(systemctl is-enabled opsdesk-drive-update.timer)" "active enabled"
expect "at night" "$(date -d "$(systemctl show -P NextElapseUSecRealtime opsdesk-drive-update.timer)" +%H | grep -cE '^0[345]$')" 1
expect "the apps know" "$(told)" "true"
query "INSERT INTO nodes (id, encrypted_meta) VALUES ('11111111-1111-4111-8111-111111111111', 'x')" > /dev/null
secrets=$(grep -E 'PASSWORD|API_TOKEN' $INSTALL_DIR/.env | sha256sum)

night
expect "nothing new" "$code $(said 'v9.0.0 is the newest version')" "0 1"
publish v9.0.1
night
expect "a release that is not complete" "$code $(said 'tried again tomorrow') $(runs)" "0 1 v9.0.0 healthy unless-stopped"
push v9.0.1
night
expect "a new version" "$code $(runs)" "0 v9.0.1 healthy unless-stopped"
expect "everything stays" "$(query 'SELECT count(*) FROM nodes') $(grep -E 'PASSWORD|API_TOKEN' $INSTALL_DIR/.env | sha256sum)" "1 $secrets"
expect "no login in the system's log" "$(grep -cE '([A-Z2-9]{4}-){3}' "$out") $(said 'Starting password')" "0 0"
expect "the old image is gone" "$(docker image ls --format '{{.Repository}}:{{.Tag}}' | grep -E "drive-before|$OPSDESK_IMAGE")" "$OPSDESK_IMAGE:v9.0.1"
expect "nothing is left over" "$(ls -d $INSTALL_DIR/before-update 2> /dev/null)" ""

# It changes the tables and deletes everything, and then does not start.
docker build -q -t drive-server:broken - > /dev/null <<DOCKER
FROM $image
USER root
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends postgresql-client > /dev/null
USER drive
ENTRYPOINT ["/bin/sh", "-c", "psql \"\$DATABASE_URL\" -c \"DELETE FROM nodes\" -c \"CREATE TABLE from_the_future ()\" -c \"INSERT INTO _sqlx_migrations SELECT 9999, 'future', NOW(), TRUE, checksum, 0 FROM _sqlx_migrations LIMIT 1\"; echo I am broken; exit 1"]
DOCKER
publish v9.0.2
push v9.0.2 drive-server:broken
night
expect "a version that does not start" "$code $(runs)" "1 v9.0.1 healthy unless-stopped"
expect "it had changed the database" "$(said 'I am broken' | grep -c '^[1-9]')" 1
expect "the database is as before" "$(query 'SELECT count(*) FROM nodes') $(query "SELECT count(*) FROM pg_tables WHERE tablename = 'from_the_future'") $(query 'SELECT count(*) FROM _sqlx_migrations WHERE version = 9999')" "1 0 0"
expect "and no other is left" "$(query "SELECT count(*) FROM pg_database WHERE datname LIKE 'opsdesk%'")" 1
expect "the settings too" "$(set_to DRIVE_VERSION) $(grep -E 'PASSWORD|API_TOKEN' $INSTALL_DIR/.env | sha256sum)" "v9.0.1 $secrets"
expect "it answers" "$(ask healthz)" '{"status":"ok"}'
expect "the owner is told" "$(told)" "false update_failed"
night
expect "it is not tried again" "$code $(said 'did not work here before')" "0 1"
install_it 192.168.77.6
expect "nor does it stay when tried by hand" "$code $(runs) $(query 'SELECT count(*) FROM nodes')" "3 v9.0.1 healthy unless-stopped 1"

# The server runs, but nobody can reach it.
publish v9.0.3
push v9.0.3
sed -i 's/reverse_proxy drive-server:8080/reverse_proxy nothing-here:8080/' "$work/site/source/v9.0.3/deploy/Caddyfile"
night
expect "a version that nobody can reach" "$code $(runs) $(ask healthz)" '1 v9.0.1 healthy unless-stopped {"status":"ok"}'

# As after a power cut in the middle: the settings name the new version, and the old one runs.
publish v9.0.4
push v9.0.4
mkdir $INSTALL_DIR/before-update
cp -a $INSTALL_DIR/{.env,docker-compose.yml,Caddyfile,uninstall.sh,update.sh,upgrade-postgres.sh,certs} $INSTALL_DIR/before-update/
touch $INSTALL_DIR/before-update/images
sed -i 's/^DRIVE_VERSION=.*/DRIVE_VERSION=v9.0.4/' $INSTALL_DIR/.env
night
expect "one that was cut off is done again" "$code $(runs) $(query 'SELECT count(*) FROM nodes')" "0 v9.0.4 healthy unless-stopped 1"
expect "all is well again" "$(told)" "true"
expect "five copies of the database are enough" "$(find $INSTALL_DIR/backup -name 'before-*.dump' | wc -l | sed 's/^[1-5]$/few/')" few

# Stopped in the middle, by the system and by a person. The first goes on to the end, the second is undone.
half_way() { for _ in $(seq 300); do [ -z "$(docker ps -q --filter name=opsdesk-drive-drive-server-1 --filter status=running)" ] && return; sleep 0.1; done; }
publish v9.0.5
push v9.0.5
systemctl start --no-block opsdesk-drive-update.service
half_way
systemctl stop opsdesk-drive-update.service 2> /dev/null
expect "stopped by the system" "$(runs) $(query 'SELECT count(*) FROM nodes')" "v9.0.5 healthy unless-stopped 1"
publish v9.0.6
push v9.0.6
bash "$work/site/releases/download/v9.0.6/install.sh" 192.168.77.6 > "$out" 2>&1 &
half_way
kill -TERM $!
wait $! 2> /dev/null
expect "stopped by somebody" "$(runs) $(query 'SELECT count(*) FROM nodes')" "v9.0.5 healthy unless-stopped 1"

install_it 192.168.77.6 --no-auto-update
expect "nothing is left of the one that was stopped" "$(ls -d $INSTALL_DIR/before-update 2> /dev/null)" ""
expect "updates turned off" "$code $(systemctl is-active opsdesk-drive-update.timer) $(told)" "0 inactive false"
install_it 192.168.77.6
expect "they stay off" "$code $(systemctl is-active opsdesk-drive-update.timer) $(said 'Run the same line again')" "0 inactive 1"
expect "and photo search too" "$(said 'photo search')" 0
install_it 192.168.77.6 --auto-update
expect "and on again" "$code $(systemctl is-active opsdesk-drive-update.timer) $(told)" "0 active true"

bash "$here/deploy/uninstall.sh" --delete-files > "$out" 2>&1
expect "uninstalled" "$? $(systemctl is-active opsdesk-drive-update.timer) $(ls /etc/systemd/system/opsdesk-drive-update.* -d)" "0 inactive /etc/systemd/system/opsdesk-drive-update.service.d"
exit $failed
