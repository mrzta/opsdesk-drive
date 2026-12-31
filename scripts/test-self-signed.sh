#!/usr/bin/env bash
# Checks that a server with a certificate it made itself is refused until it is trusted, that only
# that certificate is accepted then, and that the fingerprint is the one openssl shows.
# usage: scripts/test-self-signed.sh COMMAND...   (what runs the trust-check example)
set -euo pipefail
export MSYS2_ARG_CONV_EXCL='*'
python=$(command -v python3 || command -v python)
work=$(mktemp -d)
finish() {
  code=$?
  kill $(jobs -p) 2> /dev/null || true
  if [ "$code" -ne 0 ]; then
    lines=$(cat "$work"/*.log | tr -d '\r' | tail -n 30 | cut -c1-600)
    echo "$lines" >&2
    # Annotations can be read without signing in, unlike the log.
    echo "::error title=Trusting a self-signed server::${lines//$'\n'/%0A}"
  fi
  # Windows does not delete a folder that a program is still leaving.
  wait 2> /dev/null || true
  cd /
  rm -rf "$work" || true
}
trap finish EXIT
here=$PWD
cd "$work"
cat > server.py <<'P'
import http.server, ssl, sys
class Answer(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b'{"has_users": false, "has_keystore": false}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args): pass
server = http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Answer)
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain(sys.argv[2] + ".pem", sys.argv[2] + ".key")
server.socket = tls.wrap_socket(server.socket, server_side=True)
server.serve_forever()
P
# As deploy/install.sh makes them, and for another name than the one used here.
for name in one two; do
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 7300 \
    -subj "/CN=OpsDesk Drive" -addext "subjectAltName=IP:192.168.77.5" \
    -addext "basicConstraints=critical,CA:FALSE" -keyout $name.key -out $name.pem 2> openssl.log
done
"$python" server.py 19443 one 2> one.log &
"$python" server.py 19444 two 2> two.log &
for port in 19443 19444; do
  curl -sk --retry 60 --retry-delay 1 --retry-all-errors "https://127.0.0.1:$port/" > /dev/null
done
expected=$(openssl x509 -in one.pem -noout -fingerprint -sha256 | sed 's/.*=//; s/://g' | tr 'A-F' 'a-f' | sed 's/..../& /g; s/ *$//')
cd "$here"
shown=$("$@" https://127.0.0.1:19443 https://127.0.0.1:19444 2> "$work/check.log" | tr -d '\r')
if [ "$shown" != "$expected" ]; then
  echo "The fingerprint is $shown, not $expected" >&2
  exit 1
fi
echo "Trusted only after comparing the fingerprint: $shown"
