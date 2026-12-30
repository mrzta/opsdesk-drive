#!/usr/bin/env bash
# usage: scripts/upgrade-postgres.sh [FOLDER]
# Moves the database of an existing install to the PostgreSQL version named in its
# docker-compose.yml. FOLDER is where that file is: the current one if left out, or "deploy".
#
# The old files stay in the database's folder or volume as "old-<version>", and a dump is written to
# FOLDER/backup. Nothing is deleted.
set -euo pipefail
umask 077
cd "${1:-.}"

container=$(docker compose ps -aq postgres)
if [ -z "$container" ]; then
  docker compose create postgres > /dev/null
  container=$(docker compose ps -aq postgres)
fi
new_image=$(docker compose config --images postgres | grep postgres | head -n 1)
# Where the files are now: a folder or a volume, mounted at one of two places.
store=$(docker inspect -f '{{range .Mounts}}{{if or (eq .Destination "/var/lib/postgresql/data") (eq .Destination "/var/lib/postgresql")}}{{if .Name}}{{.Name}}{{else}}{{.Source}}{{end}}{{end}}{{end}}' "$container")
in_store() { docker run --rm -v "$store:/store" --entrypoint sh "$new_image" -c "$1"; }

old=$(in_store 'cat /store/PG_VERSION 2>/dev/null || true')
if [ -z "$old" ]; then
  # From version 18 on, each version has a folder of its own, and starts with an empty one if it is missing.
  there=$(in_store 'cd /store && ls -d [0-9]*/docker 2>/dev/null || true')
  if [ -n "$there" ] && ! grep -qx "$(docker run --rm --entrypoint sh "$new_image" -c 'echo "$PG_MAJOR"')/docker" <<< "$there"; then
    echo "ERROR: the database is from an older PostgreSQL ($there), and this script cannot move it yet." >&2
    exit 1
  fi
  echo "There is no older database here, so there is nothing to do."
  exit 0
fi
new=$(docker run --rm --entrypoint sh "$new_image" -c 'echo "$PG_MAJOR"')
if [ "$old" = "$new" ]; then
  echo "The database already has version $new."
  exit 0
fi
echo "Moving the database from PostgreSQL $old to $new"

# Every row of every table, counted before and after.
# Everybody besides the admin has a schema of their own.
count="select schemaname || '.' || tablename || ' ' || (xpath('/row/c/text()', query_to_xml(format('select count(*) c from %I.%I', schemaname, tablename), false, true, '')))[1]::text from pg_tables where schemaname not in ('pg_catalog', 'information_schema') order by 1"
temporary="opsdesk-postgres-$old-$$"
undo() {
  docker rm -f "$temporary" > /dev/null 2>&1 || true
}
trap undo EXIT
wait_ready() {
  for _ in $(seq 60); do
    # Over the network, as the first start answers on the local socket before it is done.
    if "$@" pg_isready -q -h 127.0.0.1; then return 0; fi
    sleep 1
  done
  echo "ERROR: PostgreSQL did not start." >&2
  return 1
}

docker compose stop
docker run -d --name "$temporary" -v "$store:/var/lib/postgresql/data" "postgres:$old-alpine" > /dev/null
wait_ready docker exec "$temporary"
mkdir -p backup
dump="backup/postgres-$old-$(date +%Y%m%d-%H%M%S).dump"
settings=$(docker compose config --format json)
user=$(grep -oE '"POSTGRES_USER": *"[^"]*"' <<< "$settings" | head -n 1 | cut -d'"' -f4)
database=$(grep -oE '"POSTGRES_DB": *"[^"]*"' <<< "$settings" | head -n 1 | cut -d'"' -f4)
docker exec "$temporary" pg_dump -U "$user" -Fc "$database" > "$dump"
before=$(docker exec "$temporary" psql -U "$user" -d "$database" -Atc "$count")
docker stop -t 60 "$temporary" > /dev/null
undo

in_store "mkdir /store/old-$old && find /store -mindepth 1 -maxdepth 1 ! -name old-$old -exec mv {} /store/old-$old/ ';'"
put_back() {
  undo
  echo "ERROR: that did not work. Putting the old files back; use the older docker-compose.yml until this is solved." >&2
  docker compose rm -sf postgres > /dev/null 2>&1 || true
  in_store "find /store -mindepth 1 -maxdepth 1 ! -name old-$old -exec rm -rf {} + && find /store/old-$old -mindepth 1 -maxdepth 1 -exec mv {} /store/ ';' && rmdir /store/old-$old"
}
trap put_back EXIT
docker compose up -d postgres
wait_ready docker compose exec -T postgres < /dev/null
docker compose exec -T postgres pg_restore -U "$user" -d "$database" --exit-on-error < "$dump"
after=$(docker compose exec -T postgres psql -U "$user" -d "$database" -Atc "$count" < /dev/null)
if [ "$before" != "$after" ]; then
  echo "ERROR: the tables do not have the same number of rows as before." >&2
  exit 1
fi
trap - EXIT
docker compose up -d
echo "Done: $(grep -c . <<< "$after") tables checked. The dump is $PWD/$dump, and the old files are kept as old-$old."
