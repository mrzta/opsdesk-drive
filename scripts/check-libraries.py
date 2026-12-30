#!/usr/bin/env python3
"""Looks up every library that the server and the apps are built from in the public list of known
security holes (https://osv.dev). Sends only the names and versions of public libraries.

usage: python scripts/check-libraries.py [rust] [windows] [android] [linux]     (default: rust)

"windows" needs `dotnet restore` first. "android" asks Gradle, so it needs the Android SDK.
Ends with an error if there is a hole that ACCEPTED does not explain.
"""
import json
import os
import re
import subprocess
import sys
import tomllib
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# Known and harmless here: "ID": "why".
ACCEPTED: dict[str, str] = {}


def rust(folder=ROOT):
    lock = tomllib.loads((folder / "Cargo.lock").read_text(encoding="utf-8"))
    return {("crates.io", p["name"], p["version"]) for p in lock["package"] if "source" in p}


def linux():
    return rust(ROOT / "linux")


def windows():
    found = set()
    for project in ("OpsDeskDrive", "OpsDeskDrive.Tests"):
        assets = ROOT / "windows" / project / "obj" / "project.assets.json"
        libraries = json.loads(assets.read_text(encoding="utf-8"))["libraries"]
        for name, about in libraries.items():
            if about["type"] == "package":
                found.add(("NuGet", *name.split("/")))
    return found


def android():
    gradlew = "gradlew.bat" if os.name == "nt" else "./gradlew"
    text = subprocess.run(
        [str(ROOT / "android" / gradlew), "-q", ":app:dependencies", "--configuration", "githubReleaseRuntimeClasspath"],
        cwd=ROOT / "android", check=True, capture_output=True, text=True,
    ).stdout
    found = set()
    for group, name, asked, got in re.findall(r"--- ([\w.-]+):([\w.-]+)(?::([\w.-]+))?(?: -> ([\w.-]+))?", text):
        if got or asked:
            found.add(("Maven", f"{group}:{name}", got or asked))
    return found


def ask(path, body=None):
    request = urllib.request.Request(
        f"https://api.osv.dev/v1/{path}",
        data=None if body is None else json.dumps(body).encode(),
        headers={"Content-Type": "application/json", "User-Agent": "check-libraries"},
    )
    with urllib.request.urlopen(request, timeout=60) as answer:
        return json.load(answer)


def main():
    kinds = {"rust": rust, "windows": windows, "android": android, "linux": linux}
    chosen = sys.argv[1:] or ["rust"]
    if any(kind not in kinds for kind in chosen):
        sys.exit(__doc__)
    libraries = []
    for kind in chosen:
        found = sorted(kinds[kind]())
        if not found:
            sys.exit(f"No {kind} libraries found, so nothing was checked.")
        print(f"{kind}: {len(found)} libraries")
        libraries += found

    bad = 0
    for start in range(0, len(libraries), 500):
        part = libraries[start:start + 500]
        queries = [{"package": {"ecosystem": e, "name": n}, "version": v} for e, n, v in part]
        for (_, name, version), result in zip(part, ask("querybatch", {"queries": queries})["results"], strict=True):
            for hole in result.get("vulns", []):
                about = ask(f"vulns/{hole['id']}")
                ids = {about["id"], *about.get("aliases", [])}
                why = next((ACCEPTED[i] for i in ids if i in ACCEPTED), None)
                kind = next((a.get("database_specific", {}).get("informational") for a in about["affected"]), None)
                line = f"{name} {version}: {about['id']} {about.get('summary', '')}"
                if why:
                    print(f"  accepted  {line} ({why})")
                elif kind in ("unmaintained", "notice"):
                    print(f"  {kind}  {line}")
                else:
                    print(f"  HOLE  {line}")
                    bad += 1
    if bad:
        sys.exit(f"{bad} known security holes.")
    print("No known security holes.")


if __name__ == "__main__":
    main()
