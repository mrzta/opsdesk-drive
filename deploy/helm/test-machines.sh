#!/usr/bin/env bash
# Tries out the disk of each machine in a Kubernetes cluster, and labels the machine with the result:
# opsdesk-drive/disk=fast, medium or slow. The database then goes to the machines with quick disks first.
# Run it before installing, and again when a machine joins. Needs kubectl with the right to label machines.
# With names, only those are tried. IMAGE is the server image, NAMESPACE where the tests run.
set -euo pipefail
image="${IMAGE:-ghcr.io/mrzta/opsdesk-drive-server:latest}"
namespace="${NAMESPACE:-default}"

machines=("$@")
if [ "${#machines[@]}" -eq 0 ]; then
  # Those that take ordinary work.
  mapfile -t machines < <(kubectl get nodes -o json | python3 -c '
import json, sys
for node in json.load(sys.stdin)["items"]:
    if not any(taint["effect"] != "PreferNoSchedule" for taint in node["spec"].get("taints", [])):
        print(node["metadata"]["name"])')
fi

failed=0
for machine in "${machines[@]}"; do
  pod="opsdesk-drive-test-$RANDOM$RANDOM"
  # One after the other, as machines may share a disk.
  kubectl -n "$namespace" apply -f - > /dev/null << END
apiVersion: v1
kind: Pod
metadata:
  name: $pod
spec:
  nodeName: $machine
  restartPolicy: Never
  automountServiceAccountToken: false
  activeDeadlineSeconds: 300
  securityContext:
    runAsNonRoot: true
    runAsUser: 10001
    fsGroup: 10001
    seccompProfile: { type: RuntimeDefault }
  containers:
    - name: test
      image: $image
      args: [test-machine, /test]
      securityContext:
        allowPrivilegeEscalation: false
        readOnlyRootFilesystem: true
        capabilities: { drop: [ALL] }
      volumeMounts: [{ name: disk, mountPath: /test }]
  volumes: [{ name: disk, emptyDir: {} }]
END
  result=""
  if kubectl -n "$namespace" wait --for=jsonpath='{.status.phase}'=Succeeded --timeout=300s "pod/$pod" > /dev/null; then
    result="$(kubectl -n "$namespace" logs "$pod" | tail -n 1)"
  fi
  kubectl -n "$namespace" delete pod "$pod" --wait=false > /dev/null
  disk="$(sed -n 's/.*"disk":"\([a-z]*\)".*/\1/p' <<< "$result")"
  if [ -z "$disk" ]; then
    echo "$machine: could not be tried out" >&2
    failed=1
    continue
  fi
  kubectl label node "$machine" "opsdesk-drive/disk=$disk" --overwrite > /dev/null
  sync="$(sed -n 's/.*"disk_sync_ms":\([0-9.]*\).*/\1/p' <<< "$result")"
  printf '%s: %s disk, a small file is safe after %.1f ms\n' "$machine" "$disk" "$sync"
done
exit "$failed"
