#!/usr/bin/env bash
# Builds one of our images, scans it, and on main publishes exactly what was scanned, without a version yet.
# usage: build-image.sh runtime|setup NAME:TAG      with GITHUB_TOKEN to publish
set -euo pipefail
target="$1" name="$2"
image="$RUNNER_TEMP/$target"

docker buildx create --use --driver docker-container
# In the open format, as only that can carry the description that GitHub shows for both processors together.
docker buildx build --pull --provenance=false --target "$target" --output "type=oci,tar=false,dest=$image" \
  --label "org.opencontainers.image.source=$GITHUB_SERVER_URL/$GITHUB_REPOSITORY" \
  --label "org.opencontainers.image.revision=$GITHUB_SHA" \
  --label "org.opencontainers.image.description=$DESCRIPTION" .
scripts/scan.sh "$([ "$target" = setup ] && echo setup || echo image)" "$image"

if [ "$GITHUB_REF" = refs/heads/main ]; then
  skopeo login ghcr.io -u "$GITHUB_ACTOR" --password-stdin <<< "$GITHUB_TOKEN"
  skopeo copy --preserve-digests "oci:$image" "docker://$name"
else
  # So that a release is not the first time that this runs.
  skopeo copy --preserve-digests "oci:$image" "dir:$RUNNER_TEMP/copy-of-$target"
fi
