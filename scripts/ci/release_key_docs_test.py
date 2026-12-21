"""docs/security.md describes the release key as it is: while
crates/dine/release-key.pem holds a key, it must not say no key exists, and
it must say where the private half lives.

  python3 -I scripts/ci/release_key_docs_test.py
"""

import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
pem = open(os.path.join(ROOT, "crates", "dine", "release-key.pem")).read()
doc = open(os.path.join(ROOT, "docs", "security.md")).read()

bad = []
if "BEGIN PUBLIC KEY" in pem:
    for claim in ("has not made its release signing key", "release-key.pem` holds no key", "no signed build exists"):
        if claim in doc:
            bad.append(f"docs/security.md says {claim!r}, but crates/dine/release-key.pem holds a key")
    if "`release` GitHub environment" not in doc:
        bad.append("docs/security.md does not say the key's private half is a secret of the `release` GitHub environment")
for b in bad:
    print(b)
sys.exit(1 if bad else 0)
