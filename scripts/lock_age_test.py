"""Tests for scripts/lock-age.py's reading of lockfiles (no network):
python3 -I scripts/lock_age_test.py"""

import importlib.util
import json
import os

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("lock_age", os.path.join(HERE, "lock-age.py"))
lock_age = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lock_age)


def npm(packages):
    return json.dumps({"lockfileVersion": 3, "packages": {"": {"name": "web"}, **packages}})


def refused(lock, text, says):
    try:
        list(lock_age.packages(lock, text))
    except lock_age.Unchecked as e:
        assert says in str(e), e
        return
    raise AssertionError(f"{lock}: not refused: {text}")


# An npm alias is checked under the package it really installs.
got = list(lock_age.packages("package-lock.json", npm({
    "node_modules/lodash": {"name": "evil-fresh-pkg", "version": "4.17.21", "resolved": "https://registry.npmjs.org/evil-fresh-pkg/-/evil-fresh-pkg-4.17.21.tgz"},
    "node_modules/left": {"version": "1.3.0", "resolved": "https://registry.npmjs.org/left/-/left-1.3.0.tgz"},
})))
assert ("npm", "evil-fresh-pkg", "4.17.21") in got and ("npm", "left", "1.3.0") in got, got
print("ok: an npm alias is checked under its real name")

refused("package-lock.json", npm({"node_modules/left-pad": {"version": "1.3.0", "resolved": "https://attacker.example/left-pad.tgz"}}), "not the npm registry")
refused("package-lock.json", npm({"node_modules/x": {"version": "1.0.0", "resolved": "git+ssh://git@example.com/x.git#abc"}}), "not the npm registry")
print("ok: an npm package from anywhere but the registry fails")

crate = '[[package]]\nname = "{n}"\nversion = "1.0.0"\nsource = "{s}"\n'
refused("Cargo.lock", crate.format(n="x", s="git+https://example.com/x#abc"), "not crates.io")
refused("Cargo.lock", crate.format(n="y", s="sparse+https://attacker.example/index/"), "not crates.io")
got = list(lock_age.packages("Cargo.lock", crate.format(n="z", s=lock_age.CRATES_IO) + '[[package]]\nname = "own"\nversion = "0.1.0"\n'))
assert got == [("crates", "z", "1.0.0")], got
print("ok: a crate from anywhere but crates.io fails; the workspace's own are skipped")
