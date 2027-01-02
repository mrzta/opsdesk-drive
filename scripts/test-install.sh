#!/usr/bin/env bash
# Installs the server on this machine in every way and checks that it only ever answers over HTTPS.
# For a throwaway machine: it uses ports 80, 443 and 9443 and adds a test authority to the system.
# usage: sudo DRIVE_IMAGE=<image to test> scripts/test-install.sh
set -uo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
# With small files in place of those for photo search, which are large.
model=$(mktemp -d)
printf one > "$model/pieces.bin"
export INSTALL_DIR=/opt/opsdesk-drive-test WAIT_TRIES=20 MODEL_URL="file://$model"
MODEL_FILES="$(sha256sum < "$model/pieces.bin" | cut -d ' ' -f 1) pieces.bin"
export MODEL_FILES
out=$(mktemp)
failed=0
install_it() { bash "$here/deploy/install.sh" "$@" > "$out" 2>&1; code=$?; }
expect() {
  if [ "$2" = "$3" ]; then echo "ok    $1"; return; fi
  echo "FAIL  $1: got '$2', not '$3'"
  tail -n 25 "$out"
  lines=$(tail -n 25 "$out" | cut -c1-300)
  echo "::error title=Installer: $1::got '$2', not '$3'%0A${lines//$'\n'/%0A}"
  failed=1
}
port() { if (exec 3<> "/dev/tcp/127.0.0.1/$1") 2> /dev/null; then echo open; else echo closed; fi; }
# There is no shell in the image, nor any other program.
server=opsdesk-drive-drive-server-1
from_server() { docker cp "$server:$1" - | tar -xO; }
setting() { docker inspect -f '{{range .Config.Env}}{{println .}}{{end}}' $server | sed -n "s/^$1=//p"; }
secrets() { grep -E 'PASSWORD|API_TOKEN' $INSTALL_DIR/.env | sha256sum; }

install_it 192.168.77.5 --self-signed --port 9443
expect "self-signed on another port" $code 0
expect "the photo search files get in" "$(from_server /data/photo-model/pieces.bin)" one
expect "the server can write nothing else" "$(docker inspect -f '{{.HostConfig.ReadonlyRootfs}} {{.Config.User}}' $server)" "true 10001:999"
expect "settings are private" "$(stat -c %a $INSTALL_DIR/.env)" 600
expect "plain http is refused" "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:9443/healthz)" 400
expect "strangers do not trust it" "$(curl -s https://127.0.0.1:9443/healthz; echo $?)" 60
for closed in 80 443 8080; do expect "port $closed" "$(port $closed)" closed; done
# By its right name: for any other, the web server in front answers 200 with nothing in it.
in_browser() {
  curl -sk --connect-to 192.168.77.5:9443:127.0.0.1:9443 -w ' %{http_code}' https://192.168.77.5:9443/drive | tr -d '\0' |
    awk '/<html/ { page = "page" } END { print page $NF }'
}
expect "nobody opens a drive in a browser" "$(setting WEB_INTERFACE) $(in_browser)" "off 404"
install_it 192.168.77.5 --web-interface
expect "until the admin wants it" "$code $(setting WEB_INTERFACE) $(in_browser)" "0 on page200"
install_it 192.168.77.5
expect "an update leaves it on" "$code $(in_browser)" "0 page200"
install_it 192.168.77.5 --no-web-interface
expect "and off again" "$code $(in_browser)" "0 404"
# GitHub's machines have no IPv6 to the outside, which must not stop it. --private-dns is tried here, unless the network
# of this machine lets nobody out to port 853. GitHub does, and its user is "runner", so there it is never left out.
dns_gets_out() {
  for resolver in 9.9.9.9 1.1.1.1; do
    timeout 5 bash -c "exec 3<> /dev/tcp/$resolver/853" 2> /dev/null && return 0
  done
  return 1
}
saved=$(ls $INSTALL_DIR/backup | wc -l)
before="$(secrets) $(sha256sum $INSTALL_DIR/certs/self-192.168.77.5.pem)"
if [ "${SUDO_USER:-}" = runner ] || dns_gets_out; then
  install_it 192.168.77.5 --private-dns
  expect "update with encrypted dns" $code 0
  expect "lookups are encrypted" "$(resolvectl query github.com | grep -c 'encrypted transport: yes')" 1
  expect "containers use them too" "$(docker exec opsdesk-drive-caddy-1 grep -c '127.0.0.54' /etc/resolv.conf)" 1
else
  echo "SKIP  encrypted DNS: outgoing port 853 is blocked here, so its three checks did not run"
  install_it 192.168.77.5
  expect "update" $code 0
fi
expect "update keeps passwords and certificate" "$(secrets) $(sha256sum $INSTALL_DIR/certs/self-192.168.77.5.pem)" "$before"
expect "update saves the database" "$(ls $INSTALL_DIR/backup | wc -l)" $((saved + 1))

# The files in a folder of their own, on a server that runs already.
mkdir -p /srv/drive-test && chmod 755 /srv/drive-test
files=/srv/drive-test/files
install_it 192.168.77.5 --data-dir $files
expect "the files move to a folder" "$code $(cat $files/photo-model/pieces.bin)" "0 one"
expect "the server uses it" "$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/data"}}{{.Type}} {{.Source}}{{end}}{{end}}' $server)" "bind $files"
expect "and can write there" "$(setpriv --reuid 10001 --regid 999 --clear-groups sh -c "touch $files/blobs/tmp/x && rm $files/blobs/tmp/x"; echo $?)" 0
mv $files $files-away
docker restart $server > /dev/null 2>&1
expect "without the folder it does not start" "$(docker inspect -f '{{.State.Running}}' $server) $([ -e $files ] && echo made)" "false "
install_it 192.168.77.5
expect "nor does an update go on" "$code $([ -e $files ] && echo made)" "1 "
install_it 192.168.77.5 --data-dir /srv/drive-test/other
expect "nor does another folder take its place" "$code $(grep -c 'The folder with your files is not there' "$out") $(grep '^BLOBS_PATH=' $INSTALL_DIR/.env) $([ -e $files ] && echo made)" "1 1 BLOBS_PATH=$files "
mv $files-away $files
install_it 192.168.77.5
expect "with the folder it is back" "$code $(from_server /data/photo-model/pieces.bin)" "0 one"
install_it 192.168.77.5 --data-dir /srv/drive-test/other
expect "to another disk" "$code $(grep '^BLOBS_PATH=' $INSTALL_DIR/.env)" "0 BLOBS_PATH=/srv/drive-test/other"
mkdir /srv/drive-test/other/blobs/ff && echo new > /srv/drive-test/other/blobs/ff/made-there
install_it 192.168.77.5 --data-dir $files
expect "and back, with what is new since then" "$code $(grep '^BLOBS_PATH=' $INSTALL_DIR/.env) $(cat $files/blobs/ff/made-there)" "0 BLOBS_PATH=$files new"
rm -r $files/blobs/ff
install_it 192.168.77.5 --data-dir $files/inside
expect "a folder inside the one they are in" "$code $(grep '^BLOBS_PATH=' $INSTALL_DIR/.env)" "1 BLOBS_PATH=$files"

# A backup, and a new server made from it.
disk=$(mktemp -d /srv/drive-test/backup.XXXX)
query() { docker exec opsdesk-drive-postgres-1 psql -U drive -d opsdesk_drive -Atc "$1"; }
query "INSERT INTO nodes (id, encrypted_meta) VALUES ('11111111-1111-4111-8111-111111111111', 'x')" > /dev/null
install_it 192.168.77.5 --backup-to /not/there
expect "a backup disk that is not there" $code 1
install_it 192.168.77.5 --backup-to "$disk"
expect "backups switched on" $code 0
# If the first try fails, the next one comes after a minute.
for _ in $(seq 100); do ls "$disk"/databases/*/backup.json > /dev/null 2>&1 && break; sleep 1; done
docker logs opsdesk-drive-drive-server-1 > "$out" 2>&1
expect "the first backup is complete" "$(docker exec opsdesk-drive-drive-server-1 drive-server backup-check > /dev/null 2>&1; echo $?)" 0
install_it 192.168.77.5 --restore-from "$disk"
expect "a server in use is not overwritten" "$code $(query 'SELECT count(*) FROM nodes')" "1 1"
expect "and keeps running" "$(curl -sk --retry 20 --retry-delay 1 --retry-all-errors --connect-to 192.168.77.5:9443:127.0.0.1:9443 https://192.168.77.5:9443/healthz)" '{"status":"ok"}'
docker compose -p opsdesk-drive --env-file $INSTALL_DIR/.env -f $INSTALL_DIR/docker-compose.yml down -v > /dev/null 2>&1
mv $INSTALL_DIR "$INSTALL_DIR-before"
install_it 192.168.77.5 --self-signed --port 9443 --restore-from "$disk"
expect "new server from the backup" "$code $(query 'SELECT count(*) FROM nodes')" "0 1"

# The same with a bucket of an S3 server, which is another container here.
docker run -d --name test-bucket -p 9900:9000 -e RUSTFS_ACCESS_KEY=test-key -e RUSTFS_SECRET_KEY=test-secret \
  -e RUSTFS_CONSOLE_ENABLE=false rustfs/rustfs:1.1.0 > /dev/null 2>&1
# This machine, as every container sees it.
address="$(docker network inspect bridge -f '{{(index .IPAM.Config 0).Gateway}}')"
s3() { curl -sf --retry 60 --retry-delay 1 --retry-all-errors --aws-sigv4 aws:amz:us-east-1:s3 --user test-key:test-secret "$@"; }
s3 -X PUT http://127.0.0.1:9900/copies > /dev/null
export BACKUP_S3_ENDPOINT="http://$address:9900" BACKUP_S3_ACCESS_KEY=test-key
before="$(grep '^BACKUP_' $INSTALL_DIR/.env)"
BACKUP_S3_SECRET_KEY=wrong install_it 192.168.77.5 --backup-to s3://copies
expect "a wrong key for a bucket" "$code $(grep -c 'The bucket cannot be used' "$out")" "1 1"
expect "changes nothing" "$(grep '^BACKUP_' $INSTALL_DIR/.env)" "$before"
export BACKUP_S3_SECRET_KEY=test-secret
install_it 192.168.77.5 --backup-to s3://copies
expect "backups to a bucket" "$code $(setting BACKUP_DIR)" "0 "
finished() { s3 "http://127.0.0.1:9900/copies?list-type=2" | grep -c 'databases/[0-9-]*/backup.json'; }
for _ in $(seq 100); do [ "$(finished)" = 1 ] && break; sleep 1; done
docker logs $server > "$out" 2>&1
expect "the first one is complete" "$(finished) $(docker exec $server drive-server backup-check > /dev/null 2>&1; echo $?)" "1 0"
unset BACKUP_S3_ENDPOINT BACKUP_S3_ACCESS_KEY BACKUP_S3_SECRET_KEY
install_it 192.168.77.5 --backup-to s3://copies
expect "an update knows the key" "$code $(setting BACKUP_S3_SECRET_KEY)" "0 test-secret"
docker compose -p opsdesk-drive --env-file $INSTALL_DIR/.env -f $INSTALL_DIR/docker-compose.yml down -v > /dev/null 2>&1
rm -rf "$INSTALL_DIR"
export BACKUP_S3_ENDPOINT="http://$address:9900" BACKUP_S3_ACCESS_KEY=test-key BACKUP_S3_SECRET_KEY=test-secret
install_it 192.168.77.5 --self-signed --port 9443 --restore-from s3://copies
expect "new server from the bucket" "$code $(query 'SELECT count(*) FROM nodes')" "0 1"
unset BACKUP_S3_ENDPOINT BACKUP_S3_ACCESS_KEY BACKUP_S3_SECRET_KEY
install_it 192.168.77.5 --backup-to off
expect "backups turned off" "$code $(setting BACKUP_S3_BUCKET) $(grep -cE '^BACKUP_(DIR|PATH|S3_[A-Z_]*)=.' $INSTALL_DIR/.env)" "0  0"
expect "without a trace of the folder" "$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/backup"}}{{.Type}}{{end}}{{end}}' $server)" volume
docker rm -fv test-bucket > /dev/null 2>&1

work=$(mktemp -d)
cd "$work" || exit 1
openssl req -x509 -newkey rsa:2048 -nodes -days 9 -subj /CN=OpsDeskTest -keyout ca.key -out ca.pem 2> /dev/null
openssl req -newkey rsa:2048 -nodes -subj /CN=test -keyout own.key -out own.csr 2> /dev/null
echo 'subjectAltName=DNS:drive.example.com' > names
openssl x509 -req -in own.csr -CA ca.pem -CAkey ca.key -days 9 -extfile names -out own.pem 2> /dev/null
install_it other.example.com --cert own.pem --key own.key
expect "certificate for another name" $code 1
before="$(secrets) $(grep -E '^(DOMAIN|HTTPS_PORT|TLS_LINE)=' $INSTALL_DIR/.env)"
WAIT_TRIES=3 install_it drive.example.com --cert own.pem --key own.key --port 443
expect "certificate nobody trusts" $code 3
expect "all is as it was" "$(secrets) $(grep -E '^(DOMAIN|HTTPS_PORT|TLS_LINE)=' $INSTALL_DIR/.env)" "$before"
expect "and the server answers" "$(curl -sk --connect-to 192.168.77.5:9443:127.0.0.1:9443 https://192.168.77.5:9443/healthz)" '{"status":"ok"}'
cp ca.pem /usr/local/share/ca-certificates/opsdesk-test.crt
update-ca-certificates > /dev/null 2>&1
install_it drive.example.com --cert own.pem --key own.key --port 443
expect "own certificate" $code 0
expect "port 80 only redirects" "$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' --resolve drive.example.com:80:127.0.0.1 http://drive.example.com/a)" "308 https://drive.example.com/a"
install_it nothing-here.example.com --auto-cert
expect "name that does not exist" $code 1

install_it drive.example.com --behind-proxy 127.0.0.1
expect "behind a proxy" $code 0
expect "port 443 is left to the proxy" "$(port 443)" closed
expect "only this machine reaches it" "$(grep '^HTTPS_PUBLISH=' $INSTALL_DIR/.env)" "HTTPS_PUBLISH=127.0.0.1:9443"

# A new server where a Caddy in a container has the ports already. Somebody only gives the name and says
# yes twice: to sharing the ports, and to the lines for Caddy.
docker compose -p opsdesk-drive --env-file $INSTALL_DIR/.env -f $INSTALL_DIR/docker-compose.yml down -v > /dev/null 2>&1
mv $INSTALL_DIR "$INSTALL_DIR-before-proxy"
mkdir front
chmod 755 "$work" front
printf '{\n\tlocal_certs\n}\nother.example.com {\n\trespond hello\n}\n' > front/Caddyfile
docker network create front > /dev/null
docker run -d --name front --network front -p 80:80 -p 443:443 -v "$work/front:/etc/caddy" caddy:2-alpine > /dev/null
# Its certificates come from an authority of its own here, which this machine is told to trust.
for _ in $(seq 20); do
  docker exec front cat /data/caddy/pki/authorities/local/root.crt > /usr/local/share/ca-certificates/opsdesk-front.crt 2> /dev/null && break
  sleep 1
done
update-ca-certificates > /dev/null 2>&1
page() { curl -s --retry 5 --retry-delay 1 --retry-all-errors --resolve "$1:443:127.0.0.1" "https://$1/${2:-}"; }
printf 'y\ny\n' > answers
TERMINAL=answers install_it drive.example.com
expect "sharing the ports of a container" $code 0
expect "it passes the drive on" "$(page drive.example.com healthz)" '{"status":"ok"}'
expect "what it did before still works" "$(page other.example.com)" hello
expect "the front page leads to the apps" "$(page drive.example.com | grep -c 'Get it for')" 3
expect "nothing else reaches it" "$(docker port opsdesk-drive-caddy-1 9443)" "127.0.0.1:9443"

# Only with the login that was just shown can the account be made.
who=0123456789abcdef
login() { sed -n 's/.*Starting password:  *//p' "$out"; }
sign_up() {
  local salt=AAAAAAAAAAAAAAAAAAAAAA==
  curl -s -o /dev/null -w '%{http_code}' --resolve drive.example.com:443:127.0.0.1 -H 'Content-Type: application/json' \
    -d '{"account_id":"'"${who}${who}${who}${who}"'","salt_b64":"'$salt'","auth_key_b64":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=",'"$1"'"keystore":{"salt_b64":"'$salt'","wrapped_master_key_b64":"AAAA"}}' \
    https://drive.example.com/api/v1/auth/register
}
first=$(login)
expect "an admin login is shown" "$(grep -cE '^([A-Z2-9]{4}-){3}[A-Z2-9]{4}$' <<< "$first")" 1
expect "strangers cannot sign up" "$(sign_up '')" 403
expect "nor with a guess" "$(sign_up '"starting_password":"AAAA-AAAA-AAAA-AAAA",')" 401
expect "it is not kept anywhere" "$(grep -rlF "$first" $INSTALL_DIR | wc -l) $(docker logs opsdesk-drive-drive-server-1 2>&1 | grep -cF "$first")" "0 0"
install_it drive.example.com
second=$(login)
expect "without an account there is a new one" "$([ -n "$second" ] && [ "$second" != "$first" ] && echo yes)" yes
expect "and the old one is worth nothing" "$(sign_up '"starting_password":"'"$first"'",')" 401
expect "the owner gets in" "$(sign_up '"starting_password":"'"$second"'",')" 201
query "INSERT INTO nodes (id, encrypted_meta) VALUES ('11111111-1111-4111-8111-111111111111', 'x')" > /dev/null
# Somebody else, with a drive of their own.
invited=$(curl -s --resolve drive.example.com:443:127.0.0.1 -H 'Content-Type: application/json' \
  -H "Authorization: Bearer $(sed -n 's/^API_TOKEN=//p' $INSTALL_DIR/.env)" \
  -d '{"id":"22222222-2222-4222-8222-222222222222","encrypted_label_b64":"bmFtZQ==","limit_bytes":null}' \
  https://drive.example.com/api/v1/people | sed -n 's/.*"starting_password":"\([^"]*\)".*/\1/p')
who=fedcba9876543210
expect "somebody invited joins" "$(sign_up '"starting_password":"'"$invited"'",')" 201
expect "but only once" "$(sign_up '"starting_password":"'"$invited"'",')" 401
expect "in a folder of their own" "$(docker cp $server:/data/people - | tar -t | sed -n 's#^people/\([^/]*\)/$#\1#p')" 22222222222242228222222222222222
people() { query 'SELECT count(*) FROM person_22222222222242228222222222222222.users'; }
expect "the invitation page" "$(page drive.example.com join | grep -c 'You are invited')" 2
install_it drive.example.com
expect "from then on none is shown" "$(login)" ""
expect "an update keeps the proxy" "$code $(page drive.example.com healthz)" '0 {"status":"ok"}'
expect "and adds nothing twice" "$(grep -c '^drive.example.com {' front/Caddyfile)" 1
# Off and on again, as somebody does who tries it out.
take_off() { bash "$here/deploy/uninstall.sh" "$@" > "$out" 2>&1; code=$?; }
take_off --keep-files
expect "uninstalled" "$code $(docker ps -aq --filter label=com.docker.compose.project=opsdesk-drive | wc -l)" "0 0"
expect "its lines are gone" "$(grep -c opsdesk-drive front/Caddyfile)" 0
expect "the others still work" "$(page other.example.com)" hello
printf 'y\n' > answers
TERMINAL=answers install_it drive.example.com
expect "everything is back" "$code $(query 'SELECT count(*) FROM nodes') $(page drive.example.com healthz)" '0 1 {"status":"ok"}'
expect "for everybody" "$(people)" 1
# A shared folder has tables like a person, but no account.
query "CREATE SCHEMA person_33333333333343338333333333333333" > /dev/null
for table in nodes file_chunks users; do query "CREATE TABLE person_33333333333343338333333333333333.$table (LIKE public.$table)" > /dev/null; done
printf '2\nDELETE\n' > answers
# The image to test is only on this machine, so it needs another name to survive this.
docker tag "$DRIVE_IMAGE" drive-server:spare
TERMINAL=answers take_off
expect "it says whose files these are" "$(grep -c 'of 2 people' "$out")" 1
expect "the server's image is gone" "$(docker image ls -q "$DRIVE_IMAGE")" ""
docker tag drive-server:spare "$DRIVE_IMAGE"
expect "uninstalled with the files" "$code $(docker volume ls -q | grep -c opsdesk-drive_)" "0 0"
expect "no settings are left" "$([ -e $INSTALL_DIR ] && echo there)" ""
expect "the others work even then" "$(page other.example.com)" hello
printf 'y\ny\n' > answers
TERMINAL=answers install_it drive.example.com
expect "a fresh start" "$code $(query 'SELECT count(*) FROM nodes') $([ -n "$(login)" ] && echo login)" "0 0 login"

# The other certificate from above in the lines, as if somebody else answered.
other=$(openssl x509 -in own.pem -outform DER | base64 -w 0)
sed -i "s#trust_der .*#trust_der $other#" front/Caddyfile
docker exec front caddy reload --config /etc/caddy/Caddyfile > "$out" 2>&1
expect "only this server is trusted" "$(curl -sk -o /dev/null -w '%{http_code}' --resolve drive.example.com:443:127.0.0.1 https://drive.example.com/healthz)" 502
exit $failed
