#!/usr/bin/env bash
# Runs deploy.sh against receivers on this machine: ssh is replaced by a
# function that runs deploy-receive.sh the way a forced command would.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
t=$(mktemp -d)
trap 'kill $(cat "$t"/pid.* 2>/dev/null) 2>/dev/null || true; rm -rf "$t"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# A build: a "dine" that is a real executable (a copy of sleep), a guest, a web dist.
mkdir -p "$t/build/release" "$t/build/dist/assets"
cp "$(command -v sleep)" "$t/build/release/dine"
printf 'guest-%s' "$RANDOM" >"$t/build/release/dine-guest"
printf 'app-%s' "$RANDOM" >"$t/build/dist/assets/app-1.js"
printf '<script src="/assets/app-1.js?%s"></script>' "$RANDOM" >"$t/build/dist/index.html"
echo old >"$t/build/dist/assets/a-1.js"

# Fake systemctl: "restart" starts the installed dine, "show" prints its pid.
cat >"$t/systemctl" <<SH
#!/bin/sh
host=\$(basename "\$PWD_HOST")
case "\$*" in
*restart*) kill \$(cat "$t/pid.\$host" 2>/dev/null) 2>/dev/null || true
  "\$DINE_DEPLOY_BIN/dine" 600 >/dev/null 2>&1 </dev/null & echo \$! >"$t/pid.\$host" ;;
*show*) cat "$t/pid.\$host" ;;
*is-active*) [ -s "$t/pid.\$host" ] ;;
esac
SH
chmod +x "$t/systemctl"

# Fake base build: says which dine it ran with; fails when FAIL_SETUP is set.
cat >"$t/setup" <<'SH'
#!/bin/sh
echo "base built with $(readlink "$DINE_DEPLOY_BIN/dine")"
[ -z "${FAIL_SETUP:-}" ]
SH
chmod +x "$t/setup"

# Fake deploy gate (dine deploy-check): compare finds a disturbed agent
# when FAIL_GATE is set.
cat >"$t/gate" <<'SH'
#!/bin/sh
case "$1" in
save) echo saved >"$2" && echo "gate save ok" ;;
compare) [ -f "$2" ] || { echo "gate: no snapshot" >&2; exit 1; }
	[ -z "${FAIL_GATE:-}" ] || { echo "agent abcd1234 was working, now exited (code -1)" >&2; exit 1; }
	echo "gate compare ok" ;;
esac
SH
chmod +x "$t/gate"

# Fake install check (dine install-check): refuses replacing the installed
# dine when FAIL_OVER is set, putting the previous one back when
# FAIL_PUTBACK is set.
cat >"$t/icheck" <<'SH'
#!/bin/sh
case "$1" in
--over) [ -z "${FAIL_OVER:-}" ] || { echo "dine: a downgrade" >&2; exit 1; } ;;
--put-back) [ -z "${FAIL_PUTBACK:-}" ] || { echo "dine: reads older state" >&2; exit 1; } ;;
esac
SH
chmod +x "$t/icheck"

# Fake ssh: ssh <opts> target "<command>" with the tarball on stdin.
cat >"$t/ssh" <<SH
#!/usr/bin/env bash
while [ \$# -gt 2 ]; do shift; done
target=\$1; export SSH_ORIGINAL_COMMAND=\$2
export PWD_HOST=$t/\${target#*@}
mkdir -p "\$PWD_HOST"
case "\$SSH_ORIGINAL_COMMAND" in
fleet*) export DINE_DEPLOY_LIB=\$PWD_HOST/lib DINE_DEPLOY_BIN=\$PWD_HOST/bin ;;
web*) export DINE_DEPLOY_WEB=$t/webroot ;;
esac
export DINE_DEPLOY_SYSTEMCTL=$t/systemctl DINE_DEPLOY_READY=true DINE_DEPLOY_SETUP=$t/setup DINE_DEPLOY_GATE=$t/gate DINE_DEPLOY_INSTALL_CHECK=$t/icheck
exec "$root/scripts/deploy-receive.sh"
SH
chmod +x "$t/ssh"

mkdir -p "$t/webroot"
echo '{"websocket":"wss://example.org/ws"}' >"$t/webroot/config.json"
echo stale >"$t/webroot/stale.js"

run() {
	DEPLOY_SSH="$t/ssh" DEPLOY_RELEASE_DIR="$t/build/release" DEPLOY_DIST_DIR="$t/build/dist" \
		DEPLOY_FLEET_HOSTS="agent@machine-a agent@machine-b" DEPLOY_WEB_HOST=web@srv \
		DEPLOY_WEB_URL="file://$t/webroot" DEPLOY_ID=$1 "$root/scripts/deploy.sh"
}

run abc123 >"$t/out" 2>&1 || { cat "$t/out"; fail "deploy failed"; }
for h in machine-a machine-b; do
	cmp "$t/build/release/dine" "$t/$h/bin/dine" || fail "$h has a different dine"
	cmp "$t/build/release/dine-guest" "$t/$h/lib/dine-abc123/dine-guest" || fail "$h guest"
done
cmp "$t/build/dist/index.html" "$t/webroot/index.html" || fail "web index.html"
cmp "$t/build/dist/assets/app-1.js" "$t/webroot/assets/app-1.js" || fail "web assets"
grep -q example.org "$t/webroot/config.json" || fail "config.json lost"
[ ! -e "$t/webroot/stale.js" ] || fail "stale file kept"
grep -q "machine-a: dined matches" "$t/out" || fail "no dined verification printed"
grep -q "machine-a: base built with $t/machine-a/lib/dine-abc123/dine" "$t/out" || fail "the base was not built with the new dine"

# A second deploy keeps only the newest releases. With dined running, each
# goes through the deploy gate around its restart.
for id in r2 r3 r4 r5; do run $id >"$t/out-$id" 2>&1 || { cat "$t/out-$id"; fail "deploy $id"; }; done
grep -q "machine-a: gate save ok" "$t/out-r2" || { cat "$t/out-r2"; fail "no snapshot before the restart"; }
grep -q "machine-a: gate compare ok" "$t/out-r2" || fail "no comparison after the restart"
n=$(ls -d "$t"/machine-a/lib/dine-* | wc -l)
[ "$n" -le 3 ] || fail "kept $n releases"
[ -e "$t/machine-a/lib/dine-r5" ] || fail "newest pruned"

# A base that fails to build fails the deploy and puts the previous dine back.
if FAIL_SETUP=1 run r6 >"$t/out3" 2>&1; then fail "failed base build passed"; fi
[ "$(readlink "$t/machine-a/bin/dine")" = "$t/machine-a/lib/dine-r5/dine" ] || fail "previous dine not restored"
grep -q "base image" "$t/out3" || fail "base failure not explained"

# A restart that disturbed a running agent fails the deploy, names the
# agent, and puts the previous dine back.
if FAIL_GATE=1 run r6b >"$t/out5" 2>&1; then fail "a disturbing restart passed"; fi
[ "$(readlink "$t/machine-a/bin/dine")" = "$t/machine-a/lib/dine-r5/dine" ] || fail "previous dine not restored after the gate"
grep -q "agent abcd1234 was working" "$t/out5" || { cat "$t/out5"; fail "the difference is not shown"; }
grep -q "disturbed" "$t/out5" || fail "gate failure not explained"

# A build the installed dine refuses (a downgrade) installs nothing.
before=$(readlink "$t/machine-a/bin/dine")
if FAIL_OVER=1 run r6c >"$t/out6" 2>&1; then fail "a refused build was installed"; fi
[ "$(readlink "$t/machine-a/bin/dine")" = "$before" ] || fail "a refused build replaced dine"
[ ! -e "$t/machine-a/lib/dine-r6c" ] || fail "a refused build was kept"
grep -q "a downgrade" "$t/out6" || { cat "$t/out6"; fail "the refusal is not explained"; }

# A failed deploy never puts back a dine that cannot read the state the new
# one may have moved on: the new one stays, and it says so.
if FAIL_GATE=1 FAIL_PUTBACK=1 run r6d >"$t/out7" 2>&1; then fail "a disturbing restart passed"; fi
[ "$(readlink "$t/machine-a/bin/dine")" = "$t/machine-a/lib/dine-r6d/dine" ] || fail "an older dine was put back onto newer state"
grep -q "did not put back" "$t/out7" || { cat "$t/out7"; fail "keeping the new dine is not explained"; }
run r6e >"$t/out8" 2>&1 || { cat "$t/out8"; fail "deploy after a kept build"; }

# A web server serving something else than the build fails the deploy.
echo different >"$t/webroot/index.html"
cp "$t/ssh" "$t/ssh.real"
sed -i 's|^exec .*|[ "${SSH_ORIGINAL_COMMAND%% *}" = web ] \&\& exit 0; exec "'"$root"'/scripts/deploy-receive.sh"|' "$t/ssh"
if DEPLOY_SSH="$t/ssh" DEPLOY_RELEASE_DIR="$t/build/release" DEPLOY_DIST_DIR="$t/build/dist" \
	DEPLOY_FLEET_HOSTS="agent@machine-a" DEPLOY_WEB_HOST=web@srv DEPLOY_WEB_URL="file://$t/webroot" \
	DEPLOY_ID=r7 "$root/scripts/deploy.sh" >"$t/out2" 2>&1; then fail "mismatched web passed"; fi
grep -q "index.html is not this build's" "$t/out2" || fail "mismatch not explained"

# A tarball that does not match the announced checksum installs nothing.
if printf 'junk' | SSH_ORIGINAL_COMMAND="fleet bad0 $(printf 0%.0s {1..64})" DINE_DEPLOY_LIB="$t/x/lib" \
	DINE_DEPLOY_BIN="$t/x/bin" "$root/scripts/deploy-receive.sh" >/dev/null 2>&1; then fail "bad checksum accepted"; fi
[ ! -e "$t/x/bin/dine" ] || fail "bad tarball installed"
# A host whose connection goes dead mid-deploy (it answers nothing, ever)
# fails the deploy within DEPLOY_HOST_TIMEOUT, naming the host, instead of
# hanging until the CI job is killed with nothing said.
cat >"$t/ssh-dead" <<SH
#!/usr/bin/env bash
case "\$*" in *machine-dead*) exec sleep 600 ;; esac
exec "$t/ssh.real" "\$@"
SH
chmod +x "$t/ssh-dead"
start=$(date +%s)
if DEPLOY_SSH="$t/ssh-dead" DEPLOY_HOST_TIMEOUT=3 DEPLOY_RELEASE_DIR="$t/build/release" DEPLOY_DIST_DIR="$t/build/dist" \
	DEPLOY_FLEET_HOSTS="agent@machine-a agent@machine-dead" DEPLOY_WEB_HOST=web@srv DEPLOY_WEB_URL="file://$t/webroot" \
	DEPLOY_ID=r8 "$root/scripts/deploy.sh" >"$t/out4" 2>&1; then fail "a dead host passed"; fi
took=$(($(date +%s) - start))
[ "$took" -lt 30 ] || fail "a dead host held the deploy for ${took}s"
grep -q "machine-dead: no answer in 3s" "$t/out4" || { cat "$t/out4"; fail "the dead host is not named"; }

# web-pull.sh installs a signed build's web app and nothing else.
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$t/release.key" 2>/dev/null
openssl pkey -pubout -in "$t/release.key" >"$t/release-key.pem"
mkdir -p "$t/rel" "$t/pullroot"
echo '{"websocket":"wss://example.org/ws"}' >"$t/pullroot/config.json"
publish() { # commit serial
	tar -C "$t/build/dist" -czf "$t/rel/dine-web-$1.tar.gz" .
	printf 'bins' >"$t/rel/dine-$1.tar.gz"
	DINE_RELEASE_SIGNING_KEY=$(cat "$t/release.key") "$root/scripts/release-manifest.sh" edge "$1" "$2" 0.1.3 \
		"$t/rel/dine-$1.tar.gz" "$t/rel/dine-web-$1.tar.gz" >"$t/rel/dine-update.json"
}
pull() { DINE_DEPLOY_WEB="$t/pullroot" DINE_PULL_FROM="$t/rel" DINE_PULL_KEYS="$t/release-key.pem" DINE_PULL_STATE="$t/pull-state" "$root/scripts/web-pull.sh"; }
c1=$(printf 'a%.0s' {1..40}) c2=$(printf 'b%.0s' {1..40})
publish "$c1" 5
pull >"$t/pull1" 2>&1 || { cat "$t/pull1"; fail "web-pull failed"; }
cmp "$t/build/dist/index.html" "$t/pullroot/index.html" || fail "web-pull did not install index.html"
grep -q example.org "$t/pullroot/config.json" || fail "web-pull lost config.json"
pull 2>&1 | grep -q "up to date" || fail "web-pull reinstalled the same build"
# A changed manifest, or an older build, installs nothing.
publish "$c2" 6
sed -i 's/serial\\":6/serial\\":7/' "$t/rel/dine-update.json"
grep -q 'serial\\":7' "$t/rel/dine-update.json" || fail "test did not change the manifest"
echo changed >"$t/build/dist/index.html"
tar -C "$t/build/dist" -czf "$t/rel/dine-web-$c2.tar.gz" .
if pull >"$t/pull2" 2>&1; then fail "web-pull accepted a changed manifest"; fi
grep -q "not signed" "$t/pull2" || fail "changed manifest not explained"
publish "$c2" 4
pull 2>&1 | grep -q "up to date" || fail "web-pull installed an older build"
cmp -s "$t/build/dist/index.html" "$t/pullroot/index.html" && fail "web-pull replaced the app with an older build"

# web-pull.sh through the API path, with a stand-in curl that records its
# command line: the token reaches curl, but never on its command line, which
# any local user can read in /proc while curl runs.
mkdir -p "$t/curlbin" "$t/pullroot2"
cat >"$t/curlbin/curl" <<'SH'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$FAKE_CURL_LOG.argv"
out= url= cfg=
while [ $# -gt 0 ]; do
	case $1 in
	-o) out=$2; shift 2 ;;
	-H | --proto) [ "${2#@}" != "$2" ] && cat "${2#@}" >>"$FAKE_CURL_LOG.headers"; shift 2 ;;
	-K | --config) [ "$2" = - ] && cat >>"$FAKE_CURL_LOG.headers" || cat "$2" >>"$FAKE_CURL_LOG.headers"; shift 2 ;;
	https://*) url=$1; shift ;;
	*) shift ;;
	esac
done
case $url in
*/releases/tags/edge) printf '{"assets":[{"name":"dine-update.json","url":"https://api.github.com/a/dine-update.json"},{"name":"%s","url":"https://api.github.com/a/%s"}]}' "$FAKE_WEB" "$FAKE_WEB" >"$out" ;;
https://api.github.com/a/*) cp "$FAKE_REL/${url##*/}" "$out" ;;
*) exit 22 ;;
esac
SH
chmod +x "$t/curlbin/curl"
printf 'CANARY-token-SUPPLY\n' >"$t/token"
chmod 600 "$t/token"
c3=$(printf 'c%.0s' {1..40})
echo third >"$t/build/dist/index.html"
publish "$c3" 9
PATH="$t/curlbin:$PATH" FAKE_CURL_LOG="$t/curl" FAKE_REL="$t/rel" FAKE_WEB="dine-web-$c3.tar.gz" \
	DINE_DEPLOY_WEB="$t/pullroot2" DINE_PULL_TOKEN_FILE="$t/token" DINE_PULL_KEYS="$t/release-key.pem" \
	DINE_PULL_STATE="$t/pull-state2" "$root/scripts/web-pull.sh" >"$t/pull3" 2>&1 || { cat "$t/pull3"; fail "web-pull through the API failed"; }
cmp "$t/build/dist/index.html" "$t/pullroot2/index.html" || fail "web-pull through the API did not install"
grep -q CANARY "$t/curl.argv" && fail "the token is on curl's command line"
grep -q "Authorization: Bearer CANARY-token-SUPPLY" "$t/curl.headers" || fail "the token never reached curl"
echo "ok: web-pull keeps the token off curl's command line"
echo "deploy tests passed"
