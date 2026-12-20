#!/usr/bin/env bash
# Host side of the deploy. Installed once on each host and bound to the
# deploy key as its forced command (see docs/deploy.md), so the key can do
# nothing else. The runner sends "<fleet|web> <id> <sha256>" as the ssh
# command and a .tar.gz on stdin; nothing is installed unless the checksum
# of what arrived matches.
#   fleet: dine + dine-guest into ~/.local/lib/dine-<id>, ~/.local/bin/dine
#          points at it, dined restarts, the running dined's checksum is
#          printed for the runner to compare, and `dine setup` builds the
#          sandbox base image when this release changed its recipe. Around
#          the restart, the deploy gate (`dine deploy-check`, docs/deploy.md)
#          notes every sandbox and agent and checks the new dined still
#          shows them as they were. If dined, the gate or the base fails,
#          the previous release is put back.
#   web:   the app's files replace the web root's, config.json stays.
set -euo pipefail

read -r mode id sum extra <<<"${SSH_ORIGINAL_COMMAND:-}"
[[ ${extra:-} == "" && $mode =~ ^(fleet|web)$ && $id =~ ^[0-9A-Za-z._-]{1,64}$ && $sum =~ ^[0-9a-f]{64}$ ]] ||
	{ echo "deploy: expected '<fleet|web> <id> <sha256>'" >&2; exit 2; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cat >"$work/in.tar.gz"
[ "$(sha256sum "$work/in.tar.gz" | cut -d' ' -f1)" = "$sum" ] || { echo "deploy: the upload does not match its checksum; nothing installed" >&2; exit 1; }
mkdir "$work/files"
tar -xzf "$work/in.tar.gz" -C "$work/files" --no-same-owner

sctl() { "${DINE_DEPLOY_SYSTEMCTL:-systemctl}" --user "$@"; }

fleet() {
	local lib=${DINE_DEPLOY_LIB:-$HOME/.local/lib} bin=${DINE_DEPLOY_BIN:-$HOME/.local/bin}
	export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)} DINE_DEPLOY_BIN=$bin
	[ -f "$work/files/dine" ] && [ -f "$work/files/dine-guest" ] || { echo "deploy: dine and dine-guest expected" >&2; exit 1; }
	mkdir -p "$lib" "$bin"
	# The deploy gate, run with the new dine as a client of the dined that
	# runs: what every sandbox and agent looks like before the restart.
	gate() { bash -c "${DINE_DEPLOY_GATE:-$work/files/dine deploy-check} $1 $work/gate.json"; }
	local gated=
	if sctl is-active --quiet dined.service; then
		gate save || { echo "deploy: could not note the sandboxes and agents before the restart; nothing installed" >&2; exit 1; }
		gated=1
	fi
	local dest=$lib/dine-$id previous
	previous=$(readlink "$bin/dine" 2>/dev/null || true)
	rm -rf "$dest.tmp" && mkdir "$dest.tmp"
	cp "$work/files/dine" "$work/files/dine-guest" "$dest.tmp/"
	chmod 755 "$dest.tmp/dine" "$dest.tmp/dine-guest"
	# No silent downgrade, and never a build that cannot read this
	# machine's state (docs/design/grants.md). The new dine decides.
	check() { bash -c "${DINE_DEPLOY_INSTALL_CHECK:-$1 install-check} $2 $3"; }
	if [ -e "$bin/dine" ]; then
		check "$dest.tmp/dine" --over "$bin/dine" ||
			{ rm -rf "$dest.tmp"; echo "deploy: $id refused; nothing installed" >&2; exit 1; }
	fi
	rm -rf "$dest" && mv "$dest.tmp" "$dest"
	ln -sfn "$dest/dine" "$bin/dine.new" && mv -T "$bin/dine.new" "$bin/dine"
	restart_and_check() {
		sctl restart dined.service
		local i=0
		until bash -c "${DINE_DEPLOY_READY:-$bin/dine ls}" >/dev/null 2>&1; do
			i=$((i + 1)); [ $i -lt 100 ] || return 1
			sleep 0.2
		done
		local pid
		pid=$(sctl show -p MainPID --value dined.service)
		[ "${pid:-0}" != 0 ] && [ "$(sha256sum "/proc/$pid/exe" | cut -d' ' -f1)" = "$(sha256sum "$dest/dine" | cut -d' ' -f1)" ]
	}
	put_back() {
		if [ -n "$previous" ] && ! check "$dest/dine" --put-back "$previous"; then
			echo "deploy: did not put back $previous: it cannot read the state $id may have moved on; $id stays" >&2
			sctl restart dined.service || true
		elif [ -n "$previous" ]; then
			ln -sfn "$previous" "$bin/dine.new" && mv -T "$bin/dine.new" "$bin/dine"
			sctl restart dined.service || true
			echo "deploy: put back $previous" >&2
		fi
		exit 1
	}
	restart_and_check || { echo "deploy: dined did not come up as $id" >&2; put_back; }
	if [ -n "$gated" ]; then
		gate compare || { echo "deploy: the restart to $id disturbed running sandboxes or agents" >&2; put_back; }
	fi
	# A no-op when the base for this release exists; otherwise builds it now
	# (minutes), so no new sandbox waits for it. Its output streams here.
	bash -c "${DINE_DEPLOY_SETUP:-$bin/dine setup}" ||
		{ echo "deploy: $id could not build the sandbox base image" >&2; put_back; }
	echo "dined-sha256 $(sha256sum "$dest/dine" | cut -d' ' -f1)"
	# Keep the newest three releases; never the one in use.
	# shellcheck disable=SC2012
	ls -dt "$lib"/dine-* 2>/dev/null | tail -n +4 | { grep -vxF "$dest" || true; } | xargs -r rm -rf
}

web() {
	local root=${DINE_DEPLOY_WEB:?DINE_DEPLOY_WEB is the web root}
	local f
	[ -f "$work/files/index.html" ] && [ -d "$work/files/assets" ] || { echo "deploy: the web app expected" >&2; exit 1; }
	mkdir -p "$root"
	# Assets first, the page that references them last; config.json is the
	# host's own and never replaced.
	rm -f "$work/files/config.json"
	(cd "$work/files" && tar --exclude=./index.html -cf - .) | tar -xf - -C "$root" --no-same-owner
	cp "$work/files/index.html" "$root/index.html"
	(cd "$root" && find . -type f ! -path ./config.json) | while read -r f; do
		[ -e "$work/files/$f" ] || rm -f "$root/$f"
	done
	find "$root" -mindepth 1 -type d -empty -delete
	chmod -R a+rX "$root"
	# The page names this build's files by their content hashes, so it identifies the build.
	echo "web-app-sha256 $(sha256sum "$root/index.html" | cut -d' ' -f1)"
}

"$mode"
