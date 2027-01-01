#!/usr/bin/env bash
# Looks for known security holes, secrets and unsafe settings with Trivy (https://trivy.dev).
#
# usage: scripts/scan.sh project            the files of this repository and the Helm chart
#        scripts/scan.sh image IMAGE...     images of our own, by name or as a folder or .tar from "docker build"
#        scripts/scan.sh setup IMAGE...     the same for the setup page, which has to run as root
#        scripts/scan.sh others             the images of others that a server runs beside ours, only to read
#
# All but "others" end with an error if something serious is found that can be fixed. Holes that nobody has
# fixed yet are counted but stop nothing, as there is nothing to install against them. What only somebody else
# can fix, such as Docker in its own program, can be let through for a while in scripts/scan-allowed.yaml.
# TRIVY=/path/to/trivy uses that one instead of downloading it.
set -euo pipefail

# Given with its checksums, as a changed release must not get in. Both are on the release page.
VERSION=0.77.0
SUM_X86_64=c9504e6ff8184b91e8e7266c84ad8538f76347f1e5488e07cb083855883cd9a6
SUM_AARCH64=fd74c0251b136a68532f1cdbe38c3a52c2da1b4f11b0b81f643babfbc36ca595

export TRIVY_DISABLE_TELEMETRY=true TRIVY_SKIP_VERSION_CHECK=true TRIVY_TIMEOUT=15m

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

get_trivy() {
  local name sum
  case "$(uname -m)" in
    x86_64) name=Linux-64bit sum=$SUM_X86_64 ;;
    aarch64) name=Linux-ARM64 sum=$SUM_AARCH64 ;;
    *) echo "There is no Trivy here for $(uname -m). Set TRIVY." >&2; exit 2 ;;
  esac
  curl -fsSL --retry 3 -o "$work/trivy.tar.gz" \
    "https://github.com/aquasecurity/trivy/releases/download/v${VERSION}/trivy_${VERSION}_${name}.tar.gz"
  echo "$sum  $work/trivy.tar.gz" | sha256sum -c --quiet -
  tar -xzf "$work/trivy.tar.gz" -C "$work" trivy
  TRIVY="$work/trivy"
}

# The list of known holes comes from a public place that is busy at times.
get_list() {
  local try
  for try in 1 2 3; do
    if "$TRIVY" image --download-db-only --quiet; then return 0; fi
    sleep $((try * 10))
  done
  echo "The list of known holes could not be downloaded, so nothing was checked." >&2
  exit 2
}

# On GitHub, also on the page of the run.
say() {
  echo "$1"
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then echo "$1" >> "$GITHUB_STEP_SUMMARY"; fi
}

scan_image() { # IMAGE OPTION...
  local image="$1" from=(--image-src remote)
  shift
  if [ -e "$image" ]; then from=(--input "$image"); else from+=("$image"); fi
  "$TRIVY" image --skip-db-update --quiet "$@" "${from[@]}"
}

# One line for each image: how many serious holes there are, each counted once.
count() { # IMAGE
  scan_image "$1" --scanners vuln --severity HIGH,CRITICAL --format template --output "$work/holes" --template \
    '{{ range . }}{{ range .Vulnerabilities }}{{ .VulnerabilityID }} {{ if .FixedVersion }}fixed{{ else }}open{{ end }}{{ "\n" }}{{ end }}{{ end }}'
  local fixed open
  fixed="$(sort -u "$work/holes" | grep -c ' fixed' || true)"
  open="$(sort -u "$work/holes" | grep -c ' open' || true)"
  say "- \`$1\`: ${fixed} serious holes with a fix, ${open} without one yet"
}

project() {
  local code=0
  "$TRIVY" filesystem --skip-db-update --quiet --scanners vuln,secret,misconfig --severity HIGH,CRITICAL --exit-code 1 \
    --ignore-unfixed --ignorefile scripts/scan-allowed.yaml \
    --skip-dirs target --skip-dirs '**/worktrees' --skip-dirs '**/node_modules' --skip-dirs deploy/helm . || code=1

  # Without these the chart refuses to be drawn, and Trivy then skips it and is content.
  cat > "$work/values.yaml" << 'VALUES'
host: drive.example.com
secretName: drive
image: {tag: v1.0.0}
s3: {endpoint: https://s3.example.com, bucket: drive}
backup: {s3: {endpoint: https://s3.example.net, bucket: backup}}
gateway: {className: example, tlsSecret: drive-tls}
VALUES
  "$TRIVY" config --helm-values "$work/values.yaml" --severity HIGH,CRITICAL --exit-code 1 deploy/helm/opsdesk-drive \
    2> "$work/log" || code=1
  cat "$work/log" >&2
  if grep -q "Skipping chart" "$work/log"; then
    echo "The Helm chart was not checked. Does it need another value in scripts/scan.sh?" >&2
    code=1
  fi
  return "$code"
}

images() { # WHICH-SETTINGS IMAGE...
  local image settings="$1" code=0
  shift
  for image in "$@"; do
    count "$image"
    scan_image "$image" --scanners vuln,secret --image-config-scanners "$settings" \
      --severity HIGH,CRITICAL --ignore-unfixed --ignorefile scripts/scan-allowed.yaml --exit-code 1 || code=1
  done
  return "$code"
}

others() {
  local image list
  # From the files themselves, so that none is forgotten.
  mapfile -t list < <(sed -n 's/^ *image: \([a-z][^ $]*\)$/\1/p' deploy/docker-compose.yml deploy/helm/opsdesk-drive/values.yaml)
  for image in "${list[@]}"; do count "$image"; done
}

cd "$(dirname "$0")/.."
mode="${1:-}"
if [ $# -gt 0 ]; then shift; fi
case "$mode" in
  project | others) [ $# = 0 ] || { sed -n '4,7s/^# *//p' "$0" >&2; exit 2; } ;;
  image | setup) [ $# -gt 0 ] || { echo "Which image?" >&2; exit 2; } ;;
  *) sed -n '4,7s/^# *//p' "$0" >&2; exit 2 ;;
esac
if [ -z "${TRIVY:-}" ]; then get_trivy; fi
get_list
case "$mode" in
  project) project ;;
  image) images misconfig,secret "$@" ;;
  # Whoever talks to Docker is as mighty as root anyway.
  setup) images secret "$@" ;;
  others) others; exit ;;
esac
echo "Nothing serious that can be fixed."
