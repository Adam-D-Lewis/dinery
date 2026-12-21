#!/usr/bin/env python3
"""Flag locked crates.io or npm versions published less than N days ago.

Usage: scripts/lock-age.py Cargo.lock|package-lock.json [days=7] [--base REV]
With --base, only versions the lockfile did not have at git revision REV are
checked (CI's dependency check: what a change adds). Results are cached in
.dine-dev/lock-age.json since publish dates never change.
"""
import json, os, subprocess, sys, time, tomllib, urllib.request
from datetime import datetime, timezone

UA = {"User-Agent": "dine-lock-age (https://github.com/aktech/dinery)"}
CACHE = os.path.join(os.path.dirname(__file__), "..", ".dine-dev", "lock-age.json")


def get(url):
    with urllib.request.urlopen(urllib.request.Request(url, headers=UA), timeout=30) as r:
        return json.load(r)


CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
NPM = "https://registry.npmjs.org/"


class Unchecked(Exception):
    """A locked package from somewhere whose publish date this cannot check."""


def packages(lock, text=None):
    if text is None:
        text = open(lock, "rb").read().decode()
    if lock.endswith("Cargo.lock"):
        for p in tomllib.loads(text).get("package", []):
            source = p.get("source")
            if source is None:
                continue  # this workspace's own crates
            if source != CRATES_IO:
                raise Unchecked(f"{p['name']}@{p['version']} comes from {source}, not crates.io")
            yield "crates", p["name"], p["version"]
    else:
        for path, p in json.loads(text).get("packages", {}).items():
            if not path or "version" not in p or p.get("link"):
                continue
            resolved = p.get("resolved", "")
            if not resolved.startswith(NPM):
                raise Unchecked(f"{path} resolves to {resolved or 'nothing'}, not the npm registry")
            # An alias (node_modules/x holding package y) is checked as y.
            yield "npm", p.get("name") or path.split("node_modules/")[-1], p["version"]


def at_revision(lock, rev):
    """The lockfile as it was at git revision `rev`; empty if it was not there."""
    r = subprocess.run(["git", "show", f"{rev}:./{lock}"], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else None


def published(eco, name, version, cache):
    key = f"{eco}:{name}@{version}"
    if key not in cache:
        if eco == "crates":
            d = get(f"https://crates.io/api/v1/crates/{name}/{version}")
            cache[key] = d["version"]["created_at"]
            time.sleep(1)
        else:
            cache[key] = get(f"https://registry.npmjs.org/{name.replace('/', '%2F')}")["time"][version]
    return datetime.fromisoformat(cache[key].replace("Z", "+00:00"))


def main():
    args = sys.argv[1:]
    base = None
    if "--base" in args:
        i = args.index("--base")
        base = args[i + 1]
        del args[i : i + 2]
    lock, days = args[0], int(args[1]) if len(args) > 1 else 7
    os.makedirs(os.path.dirname(CACHE), exist_ok=True)
    # In CI the cache is not read: a change could commit one with made-up dates.
    cache = json.load(open(CACHE)) if os.path.exists(CACHE) and not os.environ.get("CI") else {}
    now, young = datetime.now(timezone.utc), []
    try:
        try:
            todo = set(packages(lock))
        except Unchecked as e:
            print("UNCHECKED:", e)
            sys.exit(1)
        if base:
            old = at_revision(lock, base)
            if old is not None:
                try:
                    todo -= set(packages(lock, old))
                except Unchecked:
                    pass
        for eco, name, version in sorted(todo):
            age = (now - published(eco, name, version, cache)).days
            if age < days:
                young.append(f"{name}@{version} ({age}d)")
    finally:
        json.dump(cache, open(CACHE, "w"), indent=0)
    for y in young:
        print("YOUNG:", y)
    print(f"{len(young)} locked versions younger than {days} days")
    sys.exit(1 if young else 0)


if __name__ == "__main__":
    main()
