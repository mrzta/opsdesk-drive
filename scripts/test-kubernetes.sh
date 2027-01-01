#!/usr/bin/env bash
# Installs the Helm chart in a cluster of three machines, and stores files while copies of the server, the
# database and a whole machine are killed, and while versions change. Nothing that was confirmed may be missing.
# Makes a cluster of its own in Docker with kind, and deletes it. Needs helm, kubectl, Python and 8 GB of memory.
# DRIVE_IMAGE is the image to test. KEEP=1 leaves the cluster, CLUSTER=1 uses the one that was left.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
image="${DRIVE_IMAGE:?DRIVE_IMAGE must name the image to test}"
chart="$here/../deploy/helm/opsdesk-drive"
cluster=opsdesk-test
context=(--context "kind-$cluster")
namespace=drive
work="$(mktemp -d)"
failed=0

kube() { kubectl "${context[@]}" -n "$namespace" "$@"; }
expect() {
  if [ "$2" = "$3" ]; then echo "ok    $1"; else echo "FAIL  $1: \"$2\" instead of \"$3\""; failed=1; fi
}
finish() {
  code=$?
  if [ "$code" -ne 0 ]; then
    kubectl "${context[@]}" get pods -A -o wide 2>&1 | grep -v kube-system || true
    kube get cluster,gateway,httproute,job 2>&1 || true
    kube logs --tail 30 --prefix -l app.kubernetes.io/component=server 2>&1 || true
  fi
  if [ -z "${KEEP:-}" ]; then
    kind delete cluster --name "$cluster" > /dev/null 2>&1 || true
    docker rm -fv kubernetes-storage > /dev/null 2>&1 || true
  fi
  rm -rf "$work"
}
trap finish EXIT

# What the chart says to settings that cannot work, before anything is started.
settings=(--set host=drive.example.com --set secretName=x --set s3.endpoint=https://s3.example.com --set s3.bucket=x
  --set image.tag=v9.0.1 --set gateway.className=x --set gateway.clusterIssuer=x)
says() { helm template x "$chart" "${settings[@]}" "${@:2}" 2>&1 | grep -c "$1" || true; }
expect "good settings are fine" "$(says '^kind: Deployment')" 1
expect "it needs a version" "$(says 'without a version' --set image.tag=)" 1
expect "and never takes the latest" "$(says 'image/tag\|image.tag' --set image.tag=latest)" 1
expect "it needs a name" "$(says 'Set host' --set host=)" 1
expect "a certificate" "$(says 'needs a certificate' --set gateway.clusterIssuer=)" 1
expect "one way in" "$(says 'not both' --set ingress.enabled=true)" 1
expect "and more than two machines for the database, or one" "$(says 'database/instances\|database.instances' --set database.instances=2)" 1
# A Job cannot be changed, so it needs another name as soon as something in it is different.
job() { helm template x "$chart" "${settings[@]}" "$@" | sed -n 's/^  name: \(.*-photos-.*\)$/\1/p'; }
expect "the same settings give the same job" "$([ -n "$(job)" ] && [ "$(job)" = "$(job)" ] && echo same)" same
for other in s3.limitGB=5 secretName=y nodeSelector.disk=fast image.tag=v9.0.2; do
  expect "$other gives another" "$([ "$(job)" = "$(job --set "$other")" ] && echo same)" ""
done
[ "$failed" -eq 0 ]

if [ -z "${CLUSTER:-}" ]; then
  cat > "$work/kind.yaml" << 'END'
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes: [{ role: control-plane }, { role: worker }, { role: worker }, { role: worker }]
END
  kind create cluster -q --name "$cluster" --config "$work/kind.yaml" \
    --image kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5
  kubectl "${context[@]}" wait --for=condition=Ready node --all --timeout=180s > /dev/null
  put() { helm --kube-context "kind-$cluster" upgrade --install --create-namespace --wait "$@" > /dev/null; }
  # As in docs/kubernetes.md. Each in two copies, as one of them may be on the machine that breaks.
  put cnpg cloudnative-pg --repo https://cloudnative-pg.github.io/charts --version 0.30.0 -n cnpg-system \
    --set replicaCount=2 & a=$!
  put eg oci://docker.io/envoyproxy/gateway-helm --version v1.10.1 -n envoy-gateway-system \
    --set deployment.replicas=2 & b=$!
  wait "$a"
  wait "$b"
  put cert-manager oci://quay.io/jetstack/charts/cert-manager --version v1.22.0 -n cert-manager \
    --set crds.enabled=true --set config.apiVersion=controller.config.cert-manager.io/v1alpha1 \
    --set config.kind=ControllerConfiguration --set config.enableGatewayAPI=true
  kubectl "${context[@]}" apply -f - > /dev/null << 'END'
apiVersion: cert-manager.io/v1
kind: ClusterIssuer
metadata: { name: test }
spec: { selfSigned: {} }
---
apiVersion: gateway.envoyproxy.io/v1alpha1
kind: EnvoyProxy
metadata: { name: test, namespace: envoy-gateway-system }
spec:
  provider:
    type: Kubernetes
    kubernetes:
      envoyDeployment: { replicas: 3 }
      # Every machine answers, also the one without a gateway, which is never killed.
      envoyService: { type: NodePort, externalTrafficPolicy: Cluster }
---
apiVersion: gateway.networking.k8s.io/v1
kind: GatewayClass
metadata: { name: envoy }
spec:
  controllerName: gateway.envoyproxy.io/gatewayclass-controller
  parametersRef: { group: gateway.envoyproxy.io, kind: EnvoyProxy, name: test, namespace: envoy-gateway-system }
END
fi

# Versions to change between. The newer one is the same program, and its tables get a note as if they were newer,
# unless NEWER_IMAGE is one that really has more tables. The broken one ends at once.
docker tag "$image" drive-chart:v9.0.1
docker tag "${NEWER_IMAGE:-$image}" drive-chart:v9.0.2
docker build -q -t drive-chart:v9.0.3 - > /dev/null << END
FROM $image
ENTRYPOINT ["/usr/local/bin/drive-server", "no-such-command"]
END
kind load docker-image -q --name "$cluster" drive-chart:v9.0.1 drive-chart:v9.0.2 drive-chart:v9.0.3

endpoint="${S3_ENDPOINT:-}"
key="${S3_ACCESS_KEY:-chart-test-key}"
secret="${S3_SECRET_KEY:-chart-test-secret}"
if [ -z "$endpoint" ]; then
  # Beside the cluster, so it stays when a machine is killed.
  docker rm -fv kubernetes-storage > /dev/null 2>&1 || true
  docker run -d --name kubernetes-storage --network kind -p 127.0.0.1:18095:9000 -e RUSTFS_ACCESS_KEY="$key" \
    -e RUSTFS_SECRET_KEY="$secret" -e RUSTFS_CONSOLE_ENABLE=false rustfs/rustfs:1.1.0 > /dev/null
  curl -sf --retry 60 --retry-delay 1 --retry-all-errors -X PUT --aws-sigv4 aws:amz:us-east-1:s3 \
    --user "$key:$secret" http://127.0.0.1:18095/drive > /dev/null
  endpoint="http://$(docker inspect -f '{{.NetworkSettings.Networks.kind.IPAddress}}' kubernetes-storage):9000"
fi

# With the strictest rules for pods that Kubernetes has.
kubectl "${context[@]}" create namespace "$namespace" > /dev/null
kubectl "${context[@]}" label namespace "$namespace" pod-security.kubernetes.io/enforce=restricted > /dev/null
kube create secret generic opsdesk-drive --from-literal=API_TOKEN="$(openssl rand -hex 32)" \
  --from-literal=S3_ACCESS_KEY="$key" --from-literal=S3_SECRET_KEY="$secret" > /dev/null
cat > "$work/values.yaml" << END
host: drive.example.com
secretName: opsdesk-drive
s3: { endpoint: "$endpoint", bucket: drive, region: "${S3_REGION:-us-east-1}" }
gateway: { className: envoy, clusterIssuer: test }
image: { repository: drive-chart }
photoSearch: ${PHOTO_SEARCH:-false}
database: { storage: { size: 2Gi } }
networkPolicy:
  from: [{ namespaceSelector: { matchLabels: { kubernetes.io/metadata.name: envoy-gateway-system } } }]
END
change() { helm --kube-context "kind-$cluster" upgrade --install opsdesk-drive "$chart" -n "$namespace" -f "$work/values.yaml" "$@"; }
ready() { kube rollout status deployment/opsdesk-drive --timeout="${1:-300s}" > /dev/null 2>&1 && echo yes || echo no; }
# Which are ready, without those that are on their way out.
versions() {
  kube get pods -l app.kubernetes.io/component=server -o go-template='{{range .items}}{{if and (not .metadata.deletionTimestamp) (index .status.containerStatuses 0).ready}}{{(index .spec.containers 0).image}}{{"\n"}}{{end}}{{end}}' |
    sort | uniq -c | xargs
}

change --set image.tag=v9.0.1 > /dev/null
started=$SECONDS
kube wait --for=create "secret/opsdesk-drive-db-app" --timeout=120s > /dev/null
expect "the server starts" "$(ready 600s)" yes
kube wait --for=condition=Ready cluster/opsdesk-drive-db --timeout=300s > /dev/null
echo "      after $((SECONDS - started)) seconds"
expect "each copy is on a machine of its own" \
  "$(kube get pods -l app.kubernetes.io/component=server -o jsonpath='{range .items[*]}{.spec.nodeName}{"\n"}{end}' | sort -u | wc -l)" 3
expect "and each instance of the database" \
  "$(kube get pods -l cnpg.io/cluster=opsdesk-drive-db -o jsonpath='{range .items[*]}{.spec.nodeName}{"\n"}{end}' | sort -u | wc -l)" 3
kube wait --for=condition=Programmed gateway/opsdesk-drive --timeout=120s > /dev/null || true

service="$(kubectl "${context[@]}" -n envoy-gateway-system get service -l gateway.envoyproxy.io/owning-gateway-name=opsdesk-drive -o name)"
port() { kubectl "${context[@]}" -n envoy-gateway-system get "$service" -o jsonpath="{.spec.ports[?(@.port==$1)].nodePort}"; }
address="$(docker inspect -f '{{.NetworkSettings.Networks.kind.IPAddress}}' "$cluster-control-plane")"
https="$(port 443)"
page() { curl -sk --max-time 20 --resolve "drive.example.com:$https:$address" "$@" "https://drive.example.com:$https/healthz"; }
for _ in $(seq 60); do if [ "$(page)" = '{"status":"ok"}' ]; then break; fi; sleep 1; done
expect "it answers over HTTPS" "$(page)" '{"status":"ok"}'
expect "with the header that keeps it that way" "$(page -D- -o /dev/null | grep -ci '^strict-transport-security: max-age')" 1
expect "http only sends there" "$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' --resolve "drive.example.com:80:$address" \
  -H 'Host: drive.example.com' "http://$address:$(port 80)/healthz")" "301 https://drive.example.com/healthz"

# A pod that belongs to nobody gets out, but to neither the server nor the database.
kube apply -f - > /dev/null << END
apiVersion: v1
kind: Pod
metadata: { name: stranger }
spec:
  restartPolicy: Never
  securityContext: { runAsNonRoot: true, runAsUser: 10001, seccompProfile: { type: RuntimeDefault } }
  containers:
    - name: stranger
      image: $(sed -n 's/^  image: \(.*postgresql:.*\)$/\1/p' "$chart/values.yaml")
      securityContext: { allowPrivilegeEscalation: false, capabilities: { drop: [ALL] } }
      command: [bash, -c]
      args:
        - |
          reach() { if timeout 5 bash -c "echo > /dev/tcp/\$2" 2> /dev/null; then echo "\$1"; fi; }
          reach storage "$(sed 's#^https*://##; s#/$##; s#:#/#' <<< "$endpoint")"
          reach server opsdesk-drive/80
          reach database opsdesk-drive-db-rw/5432
END
kube wait --for=jsonpath='{.status.phase}'=Succeeded pod/stranger --timeout=60s > /dev/null || true
expect "strangers in the cluster are kept out" "$(kube logs stranger | xargs)" storage
kube delete pod stranger --wait=false > /dev/null
primary() { kube get cluster opsdesk-drive-db -o jsonpath='{.status.currentPrimary}'; }
sql() { kube exec "$(primary)" -c postgres -- psql -qtA drive -c "$1"; }
expect "every connection to the database is encrypted" \
  "$(sql "SELECT count(*) > 0 AND bool_and(ssl) FROM pg_stat_ssl JOIN pg_stat_activity USING (pid) WHERE usename = 'drive'")" t
expect "a change is on two machines" "$(sql 'SHOW synchronous_standby_names' | grep -c '^ANY 1')" 1

export COPIES_ADDRESS="$address" COPIES_NAME=drive.example.com COPIES_KUBE="kubectl ${context[*]} -n $namespace"
store() { python3 "$here/test-copies.py" "$https" "$1" "$2" "$work/drives" || failed=1; }
store 0 prepare

echo "==> Copies, the database and a machine are killed"
store "${SECONDS_LONG:-200}" kubernetes
kubectl "${context[@]}" wait --for=condition=Ready node --all --timeout=180s > /dev/null
expect "everything runs again" "$(ready)" yes
kube wait --for=condition=Ready cluster/opsdesk-drive-db --timeout=300s > /dev/null

echo "==> The version changes, forth and back"
store "${SECONDS_LONG:-150}" steady > "$work/steady" 2>&1 & storing=$!
change --set image.tag=v9.0.2 > /dev/null
expect "the update ends" "$(ready) $(versions)" "yes 3 drive-chart:v9.0.2"
if [ -z "${NEWER_IMAGE:-}" ]; then
  sql "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (9999, 'newer', TRUE, '', 0)"
fi
helm --kube-context "kind-$cluster" rollback opsdesk-drive -n "$namespace" > /dev/null
expect "a step back works with the newer tables" "$(ready) $(versions)" "yes 3 drive-chart:v9.0.1"
change --set image.tag=v9.0.3 > /dev/null
expect "a broken version never takes over" "$(ready 25s) $(versions)" "no 3 drive-chart:v9.0.1"
helm --kube-context "kind-$cluster" rollback opsdesk-drive -n "$namespace" > /dev/null
expect "and is taken back" "$(ready) $(versions)" "yes 3 drive-chart:v9.0.1"
wait "$storing"
cat "$work/steady"
if ! grep -q ", 0 wrong$" "$work/steady"; then failed=1; fi

echo "==> Taken off and put back"
files() { sql "SELECT count(*) FROM nodes"; }
before="$(files)"
helm --kube-context "kind-$cluster" uninstall opsdesk-drive -n "$namespace" --wait > /dev/null
expect "the database stays" "$(kube get cluster -o name)" cluster.postgresql.cnpg.io/opsdesk-drive-db
change --set image.tag=v9.0.1 > /dev/null
expect "it finds everything again" "$(ready) $(files)" "yes $before"
[ "$failed" -eq 0 ]
