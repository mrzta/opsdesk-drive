#!/usr/bin/env bash
# Makes one image of the two for each kind of processor, and says its digest to the next steps.
# usage: join-image.sh NAME:TAG      of NAME:TAG-amd64 and NAME:TAG-arm64
set -euo pipefail
docker buildx imagetools create -t "$1" \
  --annotation "index:org.opencontainers.image.description=$DESCRIPTION" \
  --annotation "index:org.opencontainers.image.source=$GITHUB_SERVER_URL/$GITHUB_REPOSITORY" \
  "$1-amd64" "$1-arm64"
digest="$(docker buildx imagetools inspect "$1" --format '{{.Manifest.Digest}}')"
echo "digest=${digest:?}" >> "$GITHUB_OUTPUT"
