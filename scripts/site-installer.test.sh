#!/usr/bin/env bash
# Runs site-installer.sh against a stand-in gh that serves one release.
set -euo pipefail
cd "$(dirname "$0")/.."
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# Stand-in gh: FAKE_LATEST is the newest release's tag, or 404 / 500 for
# an API error; release download copies the files of $t/release.
mkdir -p "$t/bin" "$t/release"
cat >"$t/bin/gh" <<SH
#!/bin/sh
case "\$1 \$2" in
"api repos/o/r/releases/latest")
	case "\$FAKE_LATEST" in
	404) echo "gh: Not Found (HTTP 404)" >&2; exit 1 ;;
	500) echo "gh: Server Error (HTTP 500)" >&2; exit 1 ;;
	*) echo "\$FAKE_LATEST" ;;
	esac ;;
"api repos/o/r/compare/main...\$FAKE_LATEST")
	echo "\${FAKE_COMPARE:-behind}" ;;
"release download")
	[ "\$3" = "\$FAKE_LATEST" ] || { echo "gh: no release \$3" >&2; exit 1; }
	shift 3; dir=. files=
	while [ \$# -gt 0 ]; do case \$1 in -D) dir=\$2; shift 2 ;; -p) files="\$files \$2"; shift 2 ;; *) shift ;; esac; done
	for f in \$files; do cp "$t/release/\$f" "\$dir/"; done ;;
*) echo "gh stand-in: unexpected \$*" >&2; exit 2 ;;
esac
SH
chmod +x "$t/bin/gh"
export PATH="$t/bin:$PATH" FAKE_LATEST=v0.3.0

# The release key the site trusts, and another.
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$t/key.pem" 2>/dev/null
openssl pkey -pubout -in "$t/key.pem" >"$t/pub.pem" 2>/dev/null
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$t/other.pem" 2>/dev/null
export DINE_INSTALLER_KEYS=$t/pub.pem
sign() { # [key]: signs the release's SHA256SUMS, as release-sign.yml does
	openssl dgst -sha256 -sign "${1:-$t/key.pem}" "$t/release/SHA256SUMS" | base64 -w0 >"$t/release/SHA256SUMS.sig"
}

run() { # DEST: runs the script, output in $t/out
	rm -rf "$1" && mkdir -p "$1"
	DINE_INSTALLER_REPO=o/r scripts/site-installer.sh "$1" >"$t/out" 2>&1
}

printf '#!/bin/sh\nVERSION=0.2.0\n' >"$t/release/install.sh"
(cd "$t/release" && printf 'x' >dine.tar.gz && sha256sum dine.tar.gz install.sh >SHA256SUMS) && sign

run "$t/site" || { cat "$t/out"; fail "a matching installer was refused"; }
cmp -s "$t/release/install.sh" "$t/site/install.sh" || fail "the published installer is not the release's"
echo "ok: publishes the newest release's install.sh"

echo 'tampered' >>"$t/release/install.sh"
if run "$t/site"; then fail "an installer that does not match SHA256SUMS was published"; fi
[ ! -e "$t/site/install.sh" ] || fail "a mismatched installer was left in the site"
grep -q "install.sh" "$t/out" || fail "the failure does not name install.sh"
echo "ok: refuses an installer that does not match SHA256SUMS"

(cd "$t/release" && sha256sum dine.tar.gz >SHA256SUMS) && sign
if run "$t/site"; then fail "published an installer SHA256SUMS does not list"; fi
[ ! -e "$t/site/install.sh" ] || fail "an unlisted installer was left in the site"
echo "ok: refuses when SHA256SUMS has no install.sh line"

# The landing page shows `curl .../install.sh | sh`: a site without the installer is a broken page.
! FAKE_LATEST=404 run "$t/site" || { cat "$t/out"; fail "no release must fail the build, not publish a site whose install command is a 404"; }
[ ! -e "$t/site/install.sh" ] || fail "an installer was published with no release"
grep -q "no release" "$t/out" || fail "does not say there is no release"
echo "ok: no release fails the build and says so"

if FAKE_LATEST=500 run "$t/site"; then fail "an API error passed"; fi
echo "ok: an API error fails"

# A release whose tag is not on main (pushed by anyone who can push a tag) is never served.
(cd "$t/release" && printf '#!/bin/sh\nVERSION=0.2.0\n' >install.sh && sha256sum dine.tar.gz install.sh >SHA256SUMS) && sign
for status in diverged ahead; do
	if FAKE_COMPARE=$status run "$t/site"; then fail "served the installer of a tag that is $status of main"; fi
	[ ! -e "$t/site/install.sh" ] || fail "an off-main installer was left in the site"
	grep -q "not on main" "$t/out" || { cat "$t/out"; fail "does not say the tag is not on main"; }
done
FAKE_COMPARE=identical run "$t/site" || { cat "$t/out"; fail "a tag at main's head was refused"; }
echo "ok: serves only a release whose tag is on main"

# SHA256SUMS must carry the release key's signature (release-sign.yml), so
# a person who can only edit the release's files cannot serve their own.
(cd "$t/release" && printf '#!/bin/sh\nVERSION=0.3.0\n' >install.sh && sha256sum dine.tar.gz install.sh >SHA256SUMS) && sign
run "$t/site" || { cat "$t/out"; fail "a signed release was refused"; }
rm "$t/release/SHA256SUMS.sig"
if run "$t/site"; then fail "served a release whose SHA256SUMS is not signed"; fi
grep -q "not signed" "$t/out" || { cat "$t/out"; fail "does not say it is not signed"; }
sign "$t/other.pem"
if run "$t/site"; then fail "served a release signed by another key"; fi
sign
printf '#!/bin/sh\necho planted\n' >"$t/release/install.sh"
(cd "$t/release" && sha256sum dine.tar.gz install.sh >SHA256SUMS)
if run "$t/site"; then fail "served an installer whose SHA256SUMS was changed after signing"; fi
[ ! -e "$t/site/install.sh" ] || fail "left an unsigned installer in the site"
# The two releases from before signing are the only ones served without it.
rm -f "$t/release/SHA256SUMS.sig"
FAKE_LATEST=v0.2.1 run "$t/site" || { cat "$t/out"; fail "the last release from before signing was refused"; }
echo "ok: serves only an installer whose SHA256SUMS the release key signed"
echo "site-installer tests passed"
