"""Print `releases=[...]`: which commits to build, and as which version.

A tag or a manual run gives one release. A push to main gives one for every commit since the last
tagged one, oldest first, and for earlier tags whose build failed.

Those commits are tagged here, before building: once main has moved on to other workflow files,
GitHub no longer lets a workflow tag them.
"""

import json
import os
import re
import subprocess

# The first two numbers of the next release. Raise them for a big one, whose last number is then 0.
# After that the last number counts up by itself.
SERIES = (1, 0)


def git(*args, program="git"):
    return subprocess.run([program, *args], check=True, capture_output=True, text=True).stdout.split()


def version(tag):
    match = re.fullmatch(r"v(\d+)\.(\d+)\.(\d+)", tag)
    return tuple(map(int, match.groups())) if match else None


tags = sorted(filter(version, git("tag", "--list")), key=version)
head = git("rev-parse", "HEAD")[0]

if os.environ["EVENT"] == "workflow_dispatch" or os.environ["REF_TYPE"] == "tag":
    tag = os.environ["INPUT_TAG"] or os.environ["REF_NAME"]
    earlier = [t for t in tags if t != tag]
    releases = [{"sha": head, "tag": tag, "prev": earlier[-1] if earlier else ""}]
else:
    merged = set(git("tag", "--merged", "HEAD"))
    tagged = [t for t in tags if t in merged]
    published = git("release", "list", "--limit", "1000", "--json", "tagName", "--jq", ".[].tagName", program="gh")
    # Older tags without a release stay that way: v0.1.12 cannot be built from its commit.
    failed = [t for t in tagged if t not in published and version(t) >= (0, 1, 13)]
    before = dict(zip(tags[1:], tags))
    releases = [{"sha": git("rev-parse", f"{t}^{{commit}}")[0], "tag": t, "prev": before.get(t, "")} for t in failed]
    commits = git("rev-list", "--reverse", f"{tagged[-1]}..HEAD") if tagged else [head]
    major, minor, patch = version(tags[-1]) if tags else (0, 0, -1)
    if (major, minor) < SERIES:
        major, minor, patch = *SERIES, -1
    previous = tags[-1] if tags else ""
    for commit in commits:
        patch += 1
        tag = f"v{major}.{minor}.{patch}"
        git("tag", tag, commit)
        git("push", "origin", f"refs/tags/{tag}")
        releases.append({"sha": commit, "tag": tag, "prev": previous})
        previous = tag

print("releases=" + json.dumps(releases))
