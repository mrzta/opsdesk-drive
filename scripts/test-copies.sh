#!/usr/bin/env bash
# Runs three copies of the server on one database, behind a proxy, and kills them and the database while files
# are stored. Nothing that was confirmed may be missing afterwards.
# Needs Docker and Python. DRIVE_IMAGE is the image to test, SECONDS_LONG how long files are stored. STORAGE is
# "folder", "s3" for an S3 server that is killed too, or "move" to go from one to the other in the middle.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
image="${DRIVE_IMAGE:?DRIVE_IMAGE must name the image to test}"
port="${COPIES_PORT:-18090}"
storage="${STORAGE:-folder}"
work="$(mktemp -d)"

clean() {
  docker rm -fv copies-pg copies-s1 copies-s2 copies-s3 copies-proxy copies-storage > /dev/null 2>&1 || true
  docker volume rm copies-data > /dev/null 2>&1 || true
  docker network rm copies-net > /dev/null 2>&1 || true
}
finish() {
  code=$?
  if [ "$code" -ne 0 ]; then docker logs --tail 40 copies-s1 2>&1 || true; fi
  clean
  rm -rf "$work"
}
trap finish EXIT
clean

docker network create copies-net > /dev/null
docker volume create copies-data > /dev/null
docker run -d --name copies-pg --network copies-net \
  -e POSTGRES_USER=drive -e POSTGRES_PASSWORD=test -e POSTGRES_DB=drive postgres:19-alpine > /dev/null
docker run --rm -v copies-data:/data --entrypoint chown postgres:19-alpine -R 10001:10001 /data
settings=()
if [ "$storage" != folder ]; then
  key=copies-test-key
  secret=copies-test-secret
  docker run -d --name copies-storage --network copies-net -p "127.0.0.1:$((port + 1)):9000" \
    -e RUSTFS_ACCESS_KEY="$key" -e RUSTFS_SECRET_KEY="$secret" -e RUSTFS_CONSOLE_ENABLE=false \
    "${S3_IMAGE:-rustfs/rustfs:1.1.0}" > /dev/null
  curl -sf --retry 60 --retry-delay 1 --retry-all-errors -X PUT --aws-sigv4 aws:amz:us-east-1:s3 \
    --user "$key:$secret" "http://127.0.0.1:$((port + 1))/drive" > /dev/null
  settings=(-e S3_ENDPOINT=http://copies-storage:9000 -e S3_BUCKET=drive -e S3_ACCESS_KEY="$key" -e S3_SECRET_KEY="$secret")
fi
start_copy() {
  # Docker starts them again until the database is there.
  docker run -d --name "copies-s$1" --hostname "s$1" --network copies-net --restart unless-stopped \
    -v copies-data:/data -e DATABASE_URL=postgres://drive:test@copies-pg:5432/drive \
    -e API_TOKEN=copies-test -e TRUST_PROXY=true -e GC_INTERVAL_SECS=7 "${@:2}" "$image" > /dev/null
}
for n in 1 2 3; do
  # A move starts with a server that knows nothing of S3.
  if [ "$storage" = move ]; then start_copy "$n"; else start_copy "$n" "${settings[@]}"; fi
done
cat > "$work/Caddyfile" << 'CADDY'
{
  admin off
}
:80 {
  reverse_proxy copies-s1:8080 copies-s2:8080 copies-s3:8080 {
    # A weak machine has more open requests, and so gets fewer new ones.
    lb_policy least_conn
    lb_try_duration 8s
    lb_try_interval 100ms
    fail_duration 2s
    health_uri /healthz
    health_interval 1s
    health_timeout 2s
  }
}
CADDY
chmod 755 "$work"
docker run -d --name copies-proxy --network copies-net -p "127.0.0.1:$port:80" \
  -v "$work/Caddyfile:/etc/caddy/Caddyfile:ro" caddy:2-alpine > /dev/null
curl -sf --retry 60 --retry-delay 1 --retry-all-errors "http://127.0.0.1:$port/healthz" > /dev/null
python3 "$here/test-copies.py" "$port" 0 prepare "$work/drives"
if [ "$storage" = move ]; then
  # As its owner would do it: the settings are added and the server is started again.
  for n in 1 2 3; do
    docker rm -f "copies-s$n" > /dev/null
    start_copy "$n" "${settings[@]}"
  done
fi
python3 "$here/test-copies.py" "$port" "${SECONDS_LONG:-40}" "$storage" "$work/drives"
