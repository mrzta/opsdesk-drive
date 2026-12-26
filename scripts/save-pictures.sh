#!/bin/bash
# usage: save-pictures.sh FOLDER BRANCH
# Replaces what is in the branch, so that old pictures do not pile up in the repository.
set -euo pipefail
export GIT_AUTHOR_NAME=github-actions GIT_AUTHOR_EMAIL=actions@github.com
export GIT_COMMITTER_NAME=$GIT_AUTHOR_NAME GIT_COMMITTER_EMAIL=$GIT_AUTHOR_EMAIL
index=$(mktemp -u)
for file in "$1"/*; do
  GIT_INDEX_FILE=$index git update-index --add --cacheinfo "100644,$(git hash-object -w "$file"),$(basename "$file")"
done
tree=$(GIT_INDEX_FILE=$index git write-tree)
git push --force origin "$(git commit-tree "$tree" -m "Pictures of $GITHUB_SHA"):refs/heads/$2"
