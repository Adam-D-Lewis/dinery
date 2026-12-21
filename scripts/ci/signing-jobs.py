"""Checks every workflow under DIR for how it reaches the release signing
key (DINE_RELEASE_SIGNING_KEY), so a change cannot quietly put it back
within reach of other branches (docs/deploy.md, "The signing key"):

- a job that reads it runs in `environment: release` (which only main may
  deploy to), waits for the `release-guard` job and runs only when that job
  says ready;
- the one exception is `release-guard` itself, which reads it only to check
  it comes out empty and runs nothing but scripts/release-guard.sh;
- no workflow started by a tag reads it: tags are signed by release-sign.yml
  from main.

  python3 -I scripts/ci/signing-jobs.py .github/workflows
"""

import os
import re
import sys

KEY = re.compile(r"DINE_RELEASE_SIGNING_KEY")
SECRET = re.compile(r"secrets\s*(\.\s*DINE_RELEASE_SIGNING_KEY|\[\s*['\"]DINE_RELEASE_SIGNING_KEY['\"]\s*\])")
JOB = re.compile(r"^  ([A-Za-z0-9_-]+):\s*$")
READY = "needs.release-guard.outputs.ready == 'true'"


def jobs(text):
    """(name, body) of each job: the lines under `jobs:` at two spaces."""
    out, name, body, inside = [], None, [], False
    for line in text.splitlines():
        if re.match(r"^jobs:\s*$", line):
            inside = True
            continue
        if inside and re.match(r"^\S", line):
            inside = False
        if not inside:
            continue
        m = JOB.match(line)
        if m:
            if name:
                out.append((name, "\n".join(body)))
            name, body = m.group(1), []
        elif name:
            body.append(line)
    if name:
        out.append((name, "\n".join(body)))
    return out


def trigger(text):
    m = re.search(r"^on:\s*\n((?:[ \t]+.*\n|\s*\n)*)", text, re.M)
    return m.group(1) if m else ""


def problems(path):
    text = open(path).read()
    name = os.path.basename(path)
    found = []
    reads = [(j, b) for j, b in jobs(text) if SECRET.search(b)]
    if reads and re.search(r"^\s+tags\s*:", trigger(text), re.M):
        found.append(f"{name}: a workflow started by a tag reads DINE_RELEASE_SIGNING_KEY (sign tags with release-sign.yml from main)")
    for job, body in reads:
        lines = [l for l in body.splitlines() if KEY.search(l)]
        if job == "release-guard":
            only_check = all(re.match(r"^\s+KEY_OUTSIDE_ENVIRONMENT:\s*\$\{\{\s*secrets\.DINE_RELEASE_SIGNING_KEY\s*\}\}\s*$", l) for l in lines)
            # The variable is passed to the guard and read nowhere else.
            uses = len(re.findall(r"KEY_OUTSIDE_ENVIRONMENT", body))
            if not only_check or uses != len(lines) or "scripts/release-guard.sh" not in body or "environment:" in body:
                found.append(f"{name}: job release-guard may only pass the key as KEY_OUTSIDE_ENVIRONMENT to scripts/release-guard.sh, in no environment")
            continue
        if not re.search(r"^    environment:\s*release\s*$", body, re.M):
            found.append(f"{name}: job {job} reads DINE_RELEASE_SIGNING_KEY without `environment: release`")
        needs = re.search(r"^    needs:\s*(.*)$", body, re.M)
        cond = re.search(r"^    if:\s*(.*(?:\n      .*)*)", body, re.M)
        if not needs or "release-guard" not in needs.group(1) or not cond or READY not in cond.group(1):
            found.append(f"{name}: job {job} must need release-guard and run only if {READY}")
    return found


def main():
    d = sys.argv[1]
    found = []
    for f in sorted(os.listdir(d)):
        if f.endswith((".yml", ".yaml")):
            found += problems(os.path.join(d, f))
    for p in found:
        print(p)
    sys.exit(1 if found else 0)


main()
