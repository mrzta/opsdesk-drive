#!/usr/bin/env bash
# Sets a server up through the setup page, as a browser does it, and uses each of its buttons.
# For a throwaway machine with Docker: it uses ports 8443, 9443 and 9444, and /opt/opsdesk-drive.
# usage: sudo DRIVE_IMAGE=<image to test> SETUP_IMAGE=<its setup image> scripts/test-setup.sh
set -uo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
: "${DRIVE_IMAGE:?}" "${SETUP_IMAGE:?}"
# The installer's files come from here instead of a release.
work=$(mktemp -d)
mkdir -p "$work/source/v9.0.0"
cp -R "$here/deploy" "$here/scripts" "$work/source/v9.0.0/"
printf one > "$work/pieces.bin"
out=$(mktemp)
failed=0
expect() {
  if [ "$2" = "$3" ]; then echo "ok    $1"; return; fi
  echo "FAIL  $1: got '$2', not '$3'"
  tail -n 25 "$out" | cut -c1-400
  echo "::error title=Setup page: $1::got '$2', not '$3'"
  failed=1
}
page=https://127.0.0.1:8443
open_page() {
  docker rm -f setup > /dev/null 2>&1
  docker run -d --name setup -p 8443:8443 -v /var/run/docker.sock:/var/run/docker.sock \
    -e DRIVE_IMAGE="$DRIVE_IMAGE" -e VERSION=v9.0.0 -e OPSDESK_SOURCE="file://$work/source" -e WAIT_TRIES=20 \
    -e MODEL_URL="file://$work" -e MODEL_FILES="$(sha256sum < "$work/pieces.bin" | cut -d ' ' -f 1) pieces.bin" \
    "$SETUP_IMAGE" > /dev/null
  for _ in $(seq 60); do [[ "$(docker logs setup 2>&1)" == *'Leave this window open'* ]] && return; sleep 1; done
  docker logs setup > "$out" 2>&1
  expect "the page opens" no yes
}
password() { docker logs setup 2>&1 | grep -oE '([A-Z2-9]{4}-){3}[A-Z2-9]{4}' | tail -n 1; }
# ask METHOD PATH [JSON]: the answer goes to $out, and its status is printed.
ask() {
  curl -sk -X "$1" -o "$out" -D "$work/headers" -w '%{http_code}' -H "x-opsdesk-setup: $(cat "$work/session" 2> /dev/null || echo none)" \
    ${3:+-H 'content-type: application/json' --data-binary "$3"} "$page/api/$2"
}
# What is at a place in the answer, such as facts.name
got() { python3 -Ic 'import json,sys
it = json.load(open(sys.argv[1]))
for key in sys.argv[2].split("."): it = it.get(key) if isinstance(it, dict) else None
print("" if it is None else str(it).lower() if isinstance(it, bool) else it)' "$out" "$1" 2> /dev/null; }
# Signs in with the newest password.
sign_in() {
  ask POST sign-in "{\"text\":\"$(password)\"}" > /dev/null
  got session > "$work/session"
}
# Starts something and waits for its end. Prints whether it worked.
do_it() {
  local status
  status=$(ask POST work "$1")
  if [ "$status" != 202 ]; then echo "refused $status"; return; fi
  for _ in $(seq 300); do
    ask GET work > /dev/null
    if [ "$(got work.running)" = false ]; then got work.worked; return; fi
    sleep 1
  done
  echo "never ends"
}
# How many containers of the page's work there are, once they had the time to go.
left() {
  for _ in $(seq 60); do [ -z "$(docker ps -aq --filter name=opsdesk-drive-setup)" ] && break; sleep 1; done
  docker ps -aq --filter name=opsdesk-drive-setup | wc -l
}
# Ends the page and opens it again.
next_page() {
  docker stop setup > /dev/null
  open_page
  sign_in
}
set_to() { sed -n "s/^$1=//p" /opt/opsdesk-drive/.env; }
psql=(docker exec opsdesk-drive-postgres-1 psql -U drive -d opsdesk_drive -Atc)
healthy() { curl -sk --connect-to "192.168.77.5:$1:127.0.0.1:$1" "https://192.168.77.5:$1/healthz"; }

open_page
expect "the page is there" "$(curl -sk -o "$out" -w '%{http_code}' $page/) $(grep -c 'OpsDesk Drive setup' "$out")" "200 1"
expect "only over HTTPS" "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8443/)" 000
expect "its own rules for scripts" "$(curl -skI -X GET $page/ | grep -ci "content-security-policy: default-src 'none'")" 1
# The setup line with --browser starts the same page, and another one is open already.
TERMINAL=/not/there SETUP_IMAGE="$SETUP_IMAGE" bash "$here/deploy/install.sh" --browser > "$work/browser" 2>&1 &
for _ in $(seq 60); do grep -q 'Leave this window open' "$work/browser" && break; sleep 1; done
expect "the setup line opens it on the next port" \
  "$(grep -cE 'https://[0-9.]+:8444$' "$work/browser" | sed 's/[1-9]/some/') $(curl -sk https://127.0.0.1:8444/ | grep -c '<title>OpsDesk Drive setup')" "some 1"
docker ps -q --filter publish=8444 | xargs -r docker stop -t 5 > /dev/null
wait $!
expect "and ends with it" "$? $(docker ps -q --filter publish=8444 | wc -l)" "0 0"
# As if somebody closed the terminal.
docker run --rm -p 8446:8443 -v /var/run/docker.sock:/var/run/docker.sock "$SETUP_IMAGE" > "$work/closed" 2>&1 &
for _ in $(seq 60); do grep -q 'Leave this window open' "$work/closed" && break; sleep 1; done
kill -HUP $!
for _ in $(seq 20); do [ -z "$(docker ps -q --filter publish=8446)" ] && break; sleep 1; done
expect "it ends with its terminal" "$(grep -c 'Leave this window open' "$work/closed") $(docker ps -q --filter publish=8446 | wc -l)" "1 0"
expect "with a name it asks nothing on a page" "$(bash "$here/deploy/install.sh" drive.example.com --browser 2>&1 | grep -c 'the page asks for everything else')" 1
for path in look name folder finish; do expect "$path needs a password" "$(ask POST $path '{"text":"/x"}')" 401; done
expect "so does starting something" "$(ask POST work '{"what":"update"}')" 401
expect "and reading what was done" "$(ask GET work)" 401
expect "another web page is refused" \
  "$(curl -sk -o /dev/null -w '%{http_code}' -X POST -H 'content-type: application/json' -d '{"text":"x"}' $page/api/sign-in)" 403
expect "a wrong password" "$(ask POST sign-in '{"text":"ABCD-EFGH-JKLM-NPQR"}')" 403
first=$(password)
expect "the right one, as people type it" "$(ask POST sign-in "{\"text\":\" ${first,,} \"}") $(grep -ci '^set-cookie' "$work/headers")" "200 0"
got session > "$work/session"
expect "works once" "$(ask POST sign-in "{\"text\":\"$first\"}")" 403
expect "whoever signed in is let through" "$(ask GET work)" 200
cp "$work/session" "$work/first-session"
sign_in
expect "a second one too, and then the first one no more" \
  "$(ask GET work) $(curl -sk -o /dev/null -w '%{http_code}' -H "x-opsdesk-setup: $(cat "$work/first-session")" $page/api/work)" "200 401"

expect "it looks at the machine" "$(ask POST look) $(got facts.compose) $(got facts.name)" "200 yes "
expect "no addresses of containers" "$(got facts.local_ips | grep -c "$(docker network inspect bridge -f '{{(index .IPAM.Config 0).Gateway}}')") $(got facts.local_ips | grep -c "[0-9]")" "0 1"
expect "it finds the usual place" "$(got facts.docker_folder)" "$(docker info -f '{{.DockerRootDir}}')"
expect "a folder of the system" "$(ask POST folder '{"text":"/etc/drive"}')" 422
expect "a folder that will do" "$(ask POST folder '{"text":"/srv/setup-test/../setup-test/files"}') $(got folder)" "200 /srv/setup-test/files"
expect "no options in a name" "$(ask POST name '{"text":"--self-signed"}')" 422
expect "no commands in a folder" "$(ask POST folder "{\"text\":\"/srv/\$(touch $work/oops)\"}") $([ -e "$work/oops" ] && echo oops)" "422 "

expect "no cluster here" "$(ask POST look) $(got facts.kubernetes)" "200 no"
mkdir -p /var/lib/rancher/k3s/agent
expect "a machine of a cluster" "$(ask POST look) $(got facts.kubernetes)" "200 yes"
rmdir -p --ignore-fail-on-non-empty /var/lib/rancher/k3s/agent

# A first try that does not work. The answers of the next one count, also where it says nothing about a backup.
wrong='{"what":"set-up","name":"192.168.77.5","reach":"behind","proxy":"127.0.0.1","port":9444,"folder":"/srv/setup-test/files","backup":{"bucket":{"address":"http://127.0.0.1:1","name":"mine","access_key":"a","secret_key":"b"}}}'
expect "an address behind a web server" "$(do_it "$wrong") $(got work.said | grep -c 'is an IP address')" "false 1"
wrong=${wrong/192.168.77.5/drive.example.com}
expect "a try with a wrong bucket" "$(do_it "$wrong") $(got work.said | grep -c 'The bucket cannot be used')" "false 1"
expect "the questions come again" "$(ask POST look) $(got facts.unfinished) $(got facts.name)" "200 yes "
expect "the folder can stay the same" "$(ask POST folder '{"text":"/srv/setup-test/files"}') $(got folder)" "200 /srv/setup-test/files"

# Setting up, which goes on when the page is closed.
new='{"what":"set-up","name":"192.168.77.5","reach":"home","port":9443,"folder":"/srv/setup-test/files","photo_search":true}'
expect "a bad wish is refused" "$(ask POST work '{"what":"set-up","name":"","reach":"home"}')" 422
expect "it starts" "$(ask POST work "$new")" 202
expect "one thing at a time" "$(ask POST work '{"what":"update"}')" 422
next_page
ask POST look > /dev/null
expect "the next page finds it" "$(got work.what) $(docker ps -aq --filter name=opsdesk-drive-setup-tidy | wc -l)" "set-up 0"
for _ in $(seq 300); do ask GET work > /dev/null; [ "$(got work.running)" = false ] && break; sleep 1; done
expect "it is set up" "$(got work.worked)" true
expect "the admin login is shown" "$(got work.said | grep -cE 'Starting password:  ([A-Z2-9]{4}-){3}[A-Z2-9]{4}$')" 1
expect "the server answers" "$(healthy 9443)" '{"status":"ok"}'
expect "the files are in the folder" "$(cat /srv/setup-test/files/photo-model/pieces.bin)" one
expect "nothing of the first try is left" "$(set_to BEHIND_PROXY)$(set_to BACKUP_S3_BUCKET) $(set_to HTTPS_PORT) $(ls /opt/opsdesk-drive/setup-not-finished 2> /dev/null)" " 9443 "
expect "putting it away" "$(ask DELETE work) $(docker ps -aq --filter name=opsdesk-drive-setup-work | wc -l)" "204 0"

expect "the overview" "$(ask POST look) $(got facts.name) $(got facts.port) $(got facts.health) $(got facts.files)" \
  "200 192.168.77.5 9443 healthy /srv/setup-test/files"
expect "all parts run" "$(got facts.running)" "postgres drive-server caddy"
expect "the fingerprint" "$(got facts.fingerprint)" \
  "$(openssl x509 -in /opt/opsdesk-drive/certs/self-192.168.77.5.pem -noout -fingerprint -sha256 | cut -d= -f2 | tr -d : | tr "[:upper:]" "[:lower:]" | sed 's/..../& /g; s/ $//')"
expect "another admin login" "$(do_it '{"what":"login"}') $(got work.said | grep -c 'Starting password:')" "true 1"
docker stop setup > /dev/null
expect "it goes with the page" "$(left)" 0
open_page
sign_in

expect "a free port" "$(ask POST look) $(got facts.port_free)" "200 9443"
expect "another way to it" "$(do_it '{"what":"reach","name":"192.168.77.5","reach":"home","port":9444}') $(healthy 9444) $(healthy 9443)" 'true {"status":"ok"} '
expect "and back" "$(do_it '{"what":"reach","name":"192.168.77.5","reach":"home","port":9443}') $(healthy 9443)" 'true {"status":"ok"}'
expect "the files stay where they are" "$(set_to BLOBS_PATH)" /srv/setup-test/files

expect "turning it off" "$(do_it '{"what":"turn-off"}') $(healthy 9443)" "true "
expect "the overview says so" "$(ask POST look) $(got facts.running)" "200 "
bash /opt/opsdesk-drive/update.sh > "$out" 2>&1
expect "the night leaves it off" "$(grep -c 'turned off' "$out") $(healthy 9443)" "1 "
# As the update.sh of an older version does it, which does not look.
VERSION=v9.0.0 OPSDESK_SOURCE="file://$work/source" bash "$here/deploy/install.sh" 192.168.77.5 --automatic > "$out" 2>&1
expect "an older one too" "$? $(grep -c 'turned off' "$out") $(healthy 9443)" "0 1 "
expect "turning it on" "$(do_it '{"what":"turn-on"}') $(healthy 9443)" 'true {"status":"ok"}'
ask POST work '{"what":"again","name":"192.168.77.5"}' > /dev/null
docker stop setup > /dev/null
expect "work goes on without the page" "$(docker ps -q --filter name=opsdesk-drive-setup-work | wc -l)" 1
for _ in $(seq 240); do [ -z "$(docker ps -q --filter name=opsdesk-drive-setup-work)" ] && break; sleep 1; done
expect "and then goes too" "$(left) $(healthy 9443)" '0 {"status":"ok"}'
expect "the settings in another folder are not overlooked" "$(docker run --rm -p 8446:8443 -v /var/run/docker.sock:/var/run/docker.sock \
  -e INSTALL_DIR=/srv/setup-test/other "$SETUP_IMAGE" 2>&1 | grep -c 'with its settings in /opt/opsdesk-drive') $([ -e /srv/setup-test/other ] && echo made)" "1 "
open_page
sign_in

expect "a backup without a place" "$(do_it '{"what":"backup"}')" false
expect "it says why, and nothing for experts" "$(got work.said | grep -c '^ERROR: The backup did not work') $(got work.said | grep -c 'INFO')" "1 0"
expect "a folder that is not there" "$(do_it '{"what":"backup-to","name":"192.168.77.5","place":{"folder":"/not/there"}}')" false
expect "it says why" "$(got work.said | grep -c 'The folder /not/there does not exist')" 1
expect "a folder of the system" "$(do_it '{"what":"backup-to","name":"192.168.77.5","place":{"folder":"/root"}}') $(stat -c %u /root)" "false 0"
mkdir -p /srv/setup-test/backup
"${psql[@]}" "INSERT INTO nodes (id, encrypted_meta) VALUES ('11111111-1111-4111-8111-111111111111', 'x')" > /dev/null
expect "a second copy" "$(do_it '{"what":"backup-to","name":"192.168.77.5","place":{"folder":"/srv/setup-test/backup"}}')" true
expect "one more now" "$(do_it '{"what":"backup"}')" true
expect "it is checked" "$(do_it '{"what":"backup-check"}')" true
expect "the overview knows" "$(ask POST look) $(got facts.backup)" "200 /srv/setup-test/backup"
before=$(sha256sum /opt/opsdesk-drive/.env)
expect "a server in use is not set up anew" "$(do_it "${new/9443/9444}") $(got work.said | grep -c 'Somebody uses this server already')" "false 1"
expect "and nothing is changed" "$(sha256sum /opt/opsdesk-drive/.env) $(healthy 9443)" "$before {\"status\":\"ok\"}"
secret='{"what":"backup-to","name":"192.168.77.5","place":{"bucket":{"address":"http://127.0.0.1:1","name":"mine","access_key":"a","secret_key":"very-secret"}}}'
expect "a bucket that does not answer" "$(do_it "$secret") $(got work.said | grep -c very-secret)" "false 0"
ask POST look > /dev/null
expect "the server goes on as before" "$(healthy 9443) $(got facts.backup)" '{"status":"ok"} /srv/setup-test/backup'
expect "drives in a browser" "$(do_it '{"what":"web-interface","name":"192.168.77.5","on":true}') $(curl -sk -o /dev/null -w '%{http_code}' https://127.0.0.1:9443/drive)" "true 200"
ask POST look > /dev/null
expect "it says so" "$(got facts.web_interface)" on
expect "no updates at night" "$(do_it '{"what":"update-itself","name":"192.168.77.5","on":false}') $(sed -n 's/^AUTO_UPDATE=//p' /opt/opsdesk-drive/.env)" "true off"

expect "finishing" "$(ask POST finish)" 204
for _ in $(seq 20); do [ "$(docker inspect -f '{{.State.Running}}' setup)" = false ] && break; sleep 0.5; done
expect "nothing of it stays" "$(docker inspect -f '{{.State.Running}}' setup) $(left)" "false 0"
expect "the drive stays" "$(healthy 9443)" '{"status":"ok"}'
expect "without Docker it says so" "$(docker run --rm -p 8443:8443 "$SETUP_IMAGE" 2>&1 | grep -c 'left out')" 1

# A new server from the backup. The image goes with the old one, and is only on this machine.
docker tag "$DRIVE_IMAGE" opsdesk-drive-kept:test
take_off() {
  bash /opt/opsdesk-drive/uninstall.sh --delete-files > "$out" 2>&1
  docker tag opsdesk-drive-kept:test "$DRIVE_IMAGE"
}
nodes() { "${psql[@]}" 'SELECT COUNT(*) FROM nodes' 2>&1; }
take_off
open_page
sign_in
back='{"what":"set-up","name":"192.168.77.5","reach":"home","port":9444,"backup":{"folder":"/srv/setup-test/backup"},"restore":true}'
# The newest copy of one table, with something wrong in it.
table=$(find /srv/setup-test/backup/databases -name nodes.copy | sort | tail -n 1)
cp -p "$table" "$work/nodes.copy"
echo damaged >> "$table"
expect "a damaged backup does not come back" "$(do_it "$back") $(got work.said | grep -c '^ERROR: The backup was not put back: .*damaged')" "false 1"
next_page
expect "the next page still knows" "$(ask POST look) $(got facts.restore) $(got facts.used)" "200 /srv/setup-test/backup no"
expect "no empty server is turned on" "$(do_it '{"what":"turn-on"}') $(healthy 9444)" "false "
expect "no new account is offered" "$(do_it '{"what":"login"}') $(got work.said | grep -c 'Starting password')" "false 0"
DRIVE_IMAGE="$DRIVE_IMAGE" VERSION=v9.0.0 OPSDESK_SOURCE="file://$work/source" bash "$here/deploy/install.sh" 192.168.77.5 --automatic > "$out" 2>&1
expect "nor by an update at night" "$? $(grep -c 'so nothing is updated' "$out") $(healthy 9444)" "0 1 "
expect "trying again while it is damaged" "$(do_it '{"what":"restore","name":"192.168.77.5","place":null}')" false
cp -p "$work/nodes.copy" "$table"
expect "back from the backup" "$(do_it '{"what":"restore","name":"192.168.77.5","place":null}') $(healthy 9444) $(nodes)" 'true {"status":"ok"} 1'
expect "nothing is open any more" "$(ask POST look) $(got facts.restore_pending)$(got facts.unfinished) $(got facts.backup)" "200  /srv/setup-test/backup"
databases() { "${psql[@]}" "SELECT COUNT(*) FROM pg_database WHERE datname LIKE 'opsdesk_drive%'" 2>&1; }
expect "one database is left" "$(databases)" 1

# A backup that still has to be put back where somebody has files: nothing is replaced unless somebody says so.
"${psql[@]}" "INSERT INTO nodes (id, encrypted_meta) VALUES ('22222222-2222-4222-8222-222222222222', 'x')" > /dev/null
echo /srv/setup-test/backup > /opt/opsdesk-drive/restore-not-finished
expect "the page sees what is there" "$(ask POST look) $(got facts.restore_pending) $(got facts.used)" "200 yes yes"
expect "the setup line asks first" "$(do_it '{"what":"again","name":"192.168.77.5"}') $(got work.said | grep -c 'add --without-restore') $(nodes)" "false 1 2"
echo damaged >> "$table"
expect "a damaged backup does not replace it" "$(do_it '{"what":"restore","name":"192.168.77.5","place":null}') $(nodes)" "false 2"
cp -p "$work/nodes.copy" "$table"
expect "going on with what is there" "$(do_it '{"what":"without-restore","name":"192.168.77.5"}') $(healthy 9444) $(nodes) $(set_to BACKUP_DIR)" 'true {"status":"ok"} 2 /backup'
echo /srv/setup-test/backup > /opt/opsdesk-drive/restore-not-finished
expect "the backup in its place" "$(do_it '{"what":"restore","name":"192.168.77.5","place":null,"folder":"/srv/setup-test/more"}') $(healthy 9444) $(nodes) $(set_to BLOBS_PATH)" \
  'true {"status":"ok"} 1 /srv/setup-test/more'
expect "what was there is kept" "$(databases)" 2

# The same, but somebody gives the backup up.
take_off
echo damaged >> "$table"
expect "a backup that stays damaged" "$(do_it "$back")" false
# As if it had broken off while it copied the files.
volume=$(docker volume inspect -f '{{.Mountpoint}}' opsdesk-drive_drive_blobs)
mkdir -p "$volume/blobs/ab"
echo piece > "$volume/blobs/ab/1"
expect "an empty drive instead" "$(do_it '{"what":"without-restore","name":"192.168.77.5"}') $(got work.said | grep -c 'Starting password:') $(healthy 9444) $(nodes)" \
  'true 1 {"status":"ok"} 0'
expect "the pieces are aside" "$(got work.said | grep -c 'Only if nobody needs that folder any more') $(cat "$volume"/before-*/blobs/ab/1)" "1 piece"
expect "it keeps out of the old backup" "$(ask POST look) $(got facts.restore_pending)$(got facts.backup) $([ -f "$table" ] && echo there)" "200  there"
ask POST finish > /dev/null
bash /opt/opsdesk-drive/uninstall.sh --delete-files > "$out" 2>&1
# The server takes its image along, which another test may need.
docker tag opsdesk-drive-kept:test "$DRIVE_IMAGE" && docker image rm opsdesk-drive-kept:test > /dev/null
docker rm -f setup > /dev/null 2>&1
rm -rf "$work" "$out" /srv/setup-test
exit "$failed"
