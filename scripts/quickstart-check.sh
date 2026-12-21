#!/usr/bin/env bash
# Follows docs/quickstart.md on a fresh Linux machine, command by command,
# and fails where it breaks. Each step first checks the guide still gives
# the command it runs, so the guide and this check cannot drift apart.
#
#   QUICKSTART_FRESH_MACHINE=1 scripts/quickstart-check.sh --dist DIR
#
# DIR holds release files as scripts/package.sh makes them. The one
# difference from the guide: the installer comes from DIR, not from the
# newest release. Before installing, it checks DIR the way docs/install.md
# says to check a download; at the end it uninstalls the way
# docs/install.md says, and fails if anything of dine is left. It installs into this user's home and starts dined, so it
# refuses to run unless QUICKSTART_FRESH_MACHINE=1 says the machine is a
# throwaway one. Needs KVM, systemd, Node 24 and Chrome (google-chrome, or
# CHROME=...). Optional, for the steps that need real accounts:
# QUICKSTART_GITHUB_TOKEN (a fine-grained token that can read
# octocat/Hello-World) and QUICKSTART_CLAUDE_TOKEN (from claude setup-token);
# without them the agent starts with no credentials, and says so.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
doc=$repo/docs/quickstart.md
install_doc=$repo/docs/install.md

dist=
while [ $# -gt 0 ]; do
	case $1 in
	--dist) dist=$(cd "$2" && pwd) && shift 2 ;;
	*) echo "unknown argument $1" >&2 && exit 2 ;;
	esac
done
[ -n "$dist" ] || { echo "--dist DIR is required" >&2; exit 2; }
[ "${QUICKSTART_FRESH_MACHINE:-}" = 1 ] || { echo "Run only on a throwaway machine, with QUICKSTART_FRESH_MACHINE=1." >&2; exit 2; }

step() { printf '\n=== %s\n' "$*"; }
die() { printf 'quickstart-check: %s\n' "$*" >&2; exit 1; }
# The guide still says this, word for word.
doc_has() { grep -qF -- "$1" "$doc" || die "docs/quickstart.md no longer says: $1"; }
install_has() { grep -qF -- "$1" "$install_doc" || die "docs/install.md no longer says: $1"; }
until_ok() {
	local secs=$1; shift
	for _ in $(seq 1 "$secs"); do "$@" && return 0; sleep 1; done
	return 1
}

step "0. What the computer needs"
doc_has 'ls -l /dev/kvm'
ls -l /dev/kvm
[ -r /dev/kvm ] && [ -w /dev/kvm ] || die "/dev/kvm is not usable by $(id -un)"
command -v dine >/dev/null && die "this machine already has dine"

# Every file dine makes from here on is newer than this one (the uninstall
# check looks for any left over).
since=$(mktemp)

step "1. Install (checking the download first, as docs/install.md says)"
install_has 'sha256sum -c --ignore-missing SHA256SUMS'
(cd "$dist" && sha256sum -c --ignore-missing SHA256SUMS)
doc_has 'curl -fsSL https://dinery.aktech.app/install.sh | sh'
DINE_FROM=$dist sh "$dist/install.sh"
doc_has 'export PATH="$HOME/.local/bin:$PATH"'
export PATH="$HOME/.local/bin:$PATH"
doc_has 'dine doctor'
dine doctor

step "2. Open the app"
doc_has 'Run `dine app` and keep it running'
dine app >"${TMPDIR:-/tmp}/quickstart-app.log" 2>&1 &
app=$!
trap 'kill $app $open 2>/dev/null || true' EXIT
open=
until_ok 30 curl -fsS -o /dev/null http://127.0.0.1:7433/ || die "dine app does not serve http://127.0.0.1:7433/: $(cat "${TMPDIR:-/tmp}/quickstart-app.log")"

step "3. Sign in"
doc_has 'dine device approve BCDF-GHJK'
node "$repo/scripts/quickstart-signin.mjs" http://127.0.0.1:7433/
dine fleet

step "4. Add credentials"
creds=(--no-creds)
doc_has 'dine cred add github      # paste the token when asked'
doc_has 'dine cred add claude      # paste the token it printed'
if [ -n "${QUICKSTART_GITHUB_TOKEN:-}" ] && [ -n "${QUICKSTART_CLAUDE_TOKEN:-}" ]; then
	printf '%s\n' "$QUICKSTART_GITHUB_TOKEN" | dine cred add github
	printf '%s\n' "$QUICKSTART_CLAUDE_TOKEN" | dine cred add claude
	dine cred ls
	creds=(--cred github --cred claude)
else
	echo "skipped: QUICKSTART_GITHUB_TOKEN and QUICKSTART_CLAUDE_TOKEN are not both set; the agent starts with no credentials"
fi

step "5. Start an agent"
doc_has 'dine new https://github.com/<you>/<repo> --agent claude --cred github --cred claude "explain this repo"'
doc_has 'https://github.com/octocat/Hello-World'
# --no-attach: no terminal to type Ctrl-] into here.
id=$(dine new https://github.com/octocat/Hello-World --agent claude "${creds[@]}" --no-attach "explain this repo")
echo "agent $id"
# dine ls: the agent's id, then its state (working, idle, needs input...).
state() { dine ls | awk -v id="$id" '$1 == id && !done { print ($2 == "needs" ? $2 " " $3 : $2); done = 1 }'; }
running() { case $(state) in working | idle | "needs input") return 0 ;; failed | lost | stopped | exited*) dine ls; die "the agent is $(state)" ;; *) return 1 ;; esac; }
until_ok 600 running || { dine ls; die "the agent did not start in 10 minutes (state: $(state))"; }
doc_has 'dine ls'
dine ls
dine screen "$id" || true

step "6. Open a preview"
# A server in the agent's sandbox, as an agent would start one: a second
# agent in the same sandbox, running only that server.
doc_has 'dine open <agent-id>'
ws=${id%%.*}
dine agent "$ws" --agent "python3 -m http.server 8000 --bind 0.0.0.0" --no-attach >/dev/null
# As the guide gives it: no port (the only one listening) and the id dine
# new printed. Until the sandbox reports the port, dine open says nothing
# is listening yet and exits; the reader would run it again.
opened() {
	dine open "$id" --no-browser >"${TMPDIR:-/tmp}/quickstart-open.log" 2>&1 &
	open=$!
	for _ in $(seq 1 10); do
		grep -q ' is at ' "${TMPDIR:-/tmp}/quickstart-open.log" && return 0
		kill -0 "$open" 2>/dev/null || return 1
		sleep 1
	done
	kill "$open" 2>/dev/null || true
	return 1
}
until_ok 60 opened || die "dine open printed no address: $(cat "${TMPDIR:-/tmp}/quickstart-open.log")"
url=$(sed -n 's/.* is at \([^ ]*\).*/\1/p' "${TMPDIR:-/tmp}/quickstart-open.log" | head -1)
echo "preview at $url"
# The address is a one-time link: opened once, it leaves a cookie the
# page needs from then on, as in a browser.
jar="${TMPDIR:-/tmp}/quickstart-open.cookies"
curl -fsS -o /dev/null -c "$jar" "$url" || die "the preview link $url did not open"
base="${url%%/__dine/*}/"
served() { curl -fsS -b "$jar" "$base" | grep -q 'Directory listing'; }
until_ok 120 served || die "the preview at $url does not show the sandbox's server"

step "7. Use it from your phone"
doc_has 'dine lan-app on     # prints the address'
dine lan-app on | tee "${TMPDIR:-/tmp}/quickstart-lan.log"
phone=$(grep -oE 'http://[0-9.]+:[0-9]+/' "${TMPDIR:-/tmp}/quickstart-lan.log" | head -1)
[ -n "$phone" ] || die "dine lan-app on printed no address"
# What the phone loads: the app, and config.json naming this machine.
until_ok 30 curl -fsS -o /dev/null "$phone" || die "nothing serves the app at $phone"
curl -fsS "${phone}config.json" | grep -q '"machines"' || die "$phone serves no config.json with the machines"
dine lan-app off

step "Add a second machine later"
doc_has 'dine invite          # on this computer'
dine invite | tee "${TMPDIR:-/tmp}/quickstart-invite.log"
grep -q 'dine join dine-invite-' "${TMPDIR:-/tmp}/quickstart-invite.log" || die "dine invite printed no join line"

step "Uninstall (docs/install.md)"
kill "$open" "$app" 2>/dev/null || true
open= app=
install_has 'then `dine rm <workspace>` for each'
dine rm "$ws"
dine ls | grep -q '^No agents yet' || { dine ls; die "dine rm left an agent"; }
# Step 3 of the uninstall: the commands exactly as the page gives them.
install_has '3. Stop and remove the services:'
services=$(awk '/^3\. Stop and remove the services:/ { f = 1; next } f && /^ *```sh/ { c = 1; next } c && /^ *```/ { exit } c' "$install_doc")
[ -n "$services" ] || die "docs/install.md has no commands under step 3 of Uninstall"
printf '%s\n' "$services"
bash -c "$services" || echo "(step 3 exited $?)"
install_has 'rm -rf ~/.local/bin/dine ~/.local/lib/dine-*'
rm -rf ~/.local/bin/dine ~/.local/lib/dine-*
install_has '~/.local/bin/msb ~/.local/lib/microsandbox-*'
rm -rf ~/.local/bin/msb ~/.local/lib/microsandbox-*
install_has 'rm -rf ~/.local/share/dine ~/.local/share/dine-gvisor ~/.config/dine'
rm -rf ~/.local/share/dine ~/.local/share/dine-gvisor ~/.config/dine
install_has 'microsandbox keeps its VMs and images in `~/.microsandbox`'
rm -rf ~/.microsandbox
# Step 6 (lingering off) is optional and skipped: it stops this user's
# systemd, which would also stop anything left over and hide it.
left=
# dine-sandboxes.slice may stay active, empty: a slice has no file and no
# process, and goes at the next logout or reboot.
for u in $(systemctl --user list-units --all --plain --no-legend 'dine*' | awk '$1 !~ /\.slice$/ { print $1 }'); do
	case $(systemctl --user is-active "$u" || true) in active | activating | reloading) left="$left unit:$u" ;; esac
done
for f in $(systemctl --user list-unit-files --plain --no-legend 'dine*' | awk '{ print $1 }'); do
	left="$left unit-file:$f"
done
procs=$(ps -u "$(id -u)" -o pid=,args= | grep -E 'dine|msb|microsandbox|runsc' | grep -vE 'grep|quickstart-check' || true)
[ -z "$procs" ] || { printf 'still running:\n%s\n' "$procs"; left="$left processes"; }
# Anything made since the install whose path names dine or microsandbox.
files=$(find "$HOME" "${XDG_RUNTIME_DIR:-/nonexistent}" -newer "$since" 2>/dev/null | grep -iE 'dine|msb|microsandbox' | grep -vF "$repo" || true)
[ -z "$files" ] || { printf 'still on disk:\n%s\n' "$files"; left="$left files"; }
[ -z "$left" ] || die "the uninstall steps of docs/install.md left:$left"
echo "nothing of dine is left"

printf '\nquickstart-check: every step of docs/quickstart.md, and checking, installing and uninstalling as docs/install.md says, worked\n'
