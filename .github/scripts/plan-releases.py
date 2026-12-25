"""Print `releases=[...]`: which commits to build, and as which version.

A tag or a manual run gives one release. A push to main gives one for every commit since the last
released one, oldest first.
"""

import json
import os
import re
import subprocess


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout.split()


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
    released = [t for t in tags if t in merged]
    commits = git("rev-list", "--reverse", f"{released[-1]}..HEAD") if released else [head]
    major, minor, patch = version(tags[-1]) if tags else (0, 1, -1)
    previous = tags[-1] if tags else ""
    releases = []
    for commit in commits:
        patch += 1
        tag = f"v{major}.{minor}.{patch}"
        releases.append({"sha": commit, "tag": tag, "prev": previous})
        previous = tag

print("releases=" + json.dumps(releases))
