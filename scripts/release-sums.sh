#!/usr/bin/env bash
# Writes DIST/install.sh (scripts/install.sh.in with the version and the
# SHA-256 of both dine tarballs) and DIST/SHA256SUMS for release VERSION,
# from the files in DIST. release.yml publishes them; release-sign.yml makes
# them again from the files the run built, checks the release holds the
# same, and signs SHA256SUMS (docs/deploy.md, "The signing key").
#   release-sums.sh <version> <dist dir>
# INSTALL_SH_IN names another install.sh.in (release-sign.yml: the tagged
# commit's, which may differ from main's newest).
set -euo pipefail
[ $# = 2 ] || { echo "usage: release-sums.sh <version> <dist dir>" >&2; exit 2; }
version=$1 dist=$2
[[ $version =~ ^[0-9A-Za-z.+-]{1,40}$ ]] || { echo "release-sums: bad version" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
template=$(realpath "${INSTALL_SH_IN:-$here/install.sh.in}")
cd "$dist"
linux="dine-$version-x86_64-linux.tar.gz"
mac="dine-$version-aarch64-macos.tar.gz"
web="dine-web-$version.tar.gz"
dmg="dine-$version-arm64.dmg"
ls -l "$linux" "$mac" "$web" "$dmg" >&2
sum=$(sha256sum "$linux" | cut -d' ' -f1)
mac_sum=$(sha256sum "$mac" | cut -d' ' -f1)
sed -e "s/@VERSION@/$version/g" -e "s/@DINE_SHA256@/$sum/" -e "s/@DINE_MACOS_SHA256@/$mac_sum/" "$template" >install.sh
if grep -n '@[A-Z0-9_]*@' install.sh >&2; then echo "release-sums: install.sh has an unfilled placeholder" >&2; exit 1; fi
sha256sum "$linux" "$mac" "$web" "$dmg" install.sh >SHA256SUMS
