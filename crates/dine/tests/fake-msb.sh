#!/bin/sh
# A stand-in for the msb CLI, so a real dined can be restarted in the middle
# of creating a sandbox without KVM. Each VM is a directory under
# $FAKE_MSB/vms; a guest path /workspace/x is $FAKE_MSB/vms/<name>/fs/workspace/x.
# Clones, agent launches and session checks are what dined's create steps
# depend on, so those behave like the real thing and are logged to
# $FAKE_MSB/events, one line each, in order. Everything else succeeds quietly.
#
# A clone (or msb modify, start, stop, rm, ls) waits while $FAKE_MSB/hold-clone
# (hold-modify, hold-start, hold-stop, hold-rm, hold-ls) exists, so a test can restart dined
# in the middle of it; an attach to a session, before its first frame, while
# hold-attach does.
#
# Secret rules are kept as msb keeps them: `modify` changes the saved ones
# (vms/<name>/saved), and a VM boots with them (vms/<name>/active) when it
# starts or `modify --restart` restarts it. One line per secret,
# "S<tab>name<tab>options<tab>hosts", and per variable, "E<tab>key<tab>value".
#
# A VM's host folders are vms/<name>/mounts, one "-v" guest side per line
# (/mnt/data, or /mnt/data:ro,uid=1001,gid=1001 with options). As in msb 0.7.15, a snapshot of its disk
# records their guest paths (snapshot-mounts/<group>:<member>), and a
# restore from it refuses unless each one is mounted again, or the restore
# passes --allow-missing-resources.
#
# What a running VM swaps each placeholder for is vms/<name>/values, one
# "name<tab>value" per secret, as msb's proxy holds them: read from msb's
# environment when the VM boots, and for a running VM changed only by a live
# `modify --secret`, which msb refuses when the variable is unset or empty.
set -u
D=$FAKE_MSB
mkdir -p "$D/vms"
event() { echo "$*" >>"$D/events"; }
# A VM's processes end with it: its services keeper too, and every
# process that runs in it (marked DINE_FAKE_VM=<its folder>, as each
# command run in it is and a test's real Chrome), gone before this
# returns, so nothing writes into its folder after (an rm of it).
end_keeper() {
	# $2: where the folder is now, when it was moved out of vms.
	[ -f "${2:-$1}/fs/run/dine/services.pid" ] && kill "$(cat "${2:-$1}/fs/run/dine/services.pid")" 2>/dev/null
	while :; do
		in=$(grep -lzx "DINE_FAKE_VM=$1" /proc/[0-9]*/environ 2>/dev/null | cut -d/ -f3)
		[ -n "$in" ] || break
		kill -KILL $in 2>/dev/null
		sleep 0.02
	done
	return 0
}
# A VM's real session servers (real-sessions) end with it, and what
# they kept in its /run goes, as a stopped VM's /run does; what they kept
# in its home stays.
end_real() {
	for p in "$1/fs/run/dine/"*.server; do
		[ -f "$p" ] || continue
		kill "$(cat "$p")" 2>/dev/null
		s=${p%.server}
		rm -f "$p" "$s.sock" "$s.took"
	done
	return 0
}
# One byte, and one terminal frame of a type and a short text payload.
oct() { printf "\\$(printf '%03o' "$1")"; }
frame() {
	oct "$1"; oct 0; oct 0; oct $((${#2} / 256)); oct $((${#2} % 256))
	printf '%s' "$2"
}
# Waits while $D/hold-$1 exists, after touching $D/$1-started. A step whose
# dined died ends with it, unfinished.
hold() {
	[ -e "$D/hold-$1" ] || return 0
	touch "$D/$1-started"
	while [ -e "$D/hold-$1" ]; do
		kill -0 "$PPID" 2>/dev/null || exit 1
		sleep 0.05
	done
}
echo "$*" >>"$D/calls"
TAB=$(printf '\t')
# What a session's program left running: each line of file $1, as JSON.
busy_json() {
	printf '['
	[ -f "$1" ] && awk 'BEGIN { sep = "" } { gsub(/"/, ""); printf "%s\"%s\"", sep, $0; sep = "," }' "$1"
	printf ']'
}
# The build of dine-guest installed in the VM whose files are in $fs.
installed_build() {
	[ -f "$fs/usr/local/bin/dine-guest" ] && sha256sum "$fs/usr/local/bin/dine-guest" | cut -d' ' -f1
}
# Writes the values VM dir $1 boots with: each saved secret's, from msb's
# environment.
boot_values() {
	: >"$1/values"
	for var in $(awk -F"$TAB" '$1 == "S" { print $2 }' "$1/active" 2>/dev/null); do
		eval "val=\${$var:-}"
		printf '%s\t%s\n' "$var" "$val" >>"$1/values"
	done
}
# Rules file $1 without the line of kind $2 named $3.
drop() {
	[ -f "$1" ] || return 0
	awk -F"$TAB" -v k="$2" -v n="$3" '!($1 == k && $2 == n)' "$1" >"$1.new" && mv "$1.new" "$1"
}
# Rules file $1 as msb inspect shows a config's env and secrets.
rules_json() {
	awk -F"$TAB" '
	function hosts(list, n, a, i, out) {
		n = split(list, a, ",")
		for (i = 1; i <= n; i++)
			out = out (i > 1 ? "," : "") (a[i] == "*" ? "\"any\"" : "{\"exact\":\"" a[i] "\"}")
		return "[" out "]"
	}
	function strs(list, n, a, i, out) {
		n = split(list, a, ",")
		for (i = 1; i <= n; i++) out = out (i > 1 ? "," : "") "\"" a[i] "\""
		return "[" out "]"
	}
	$1 == "S" {
		hf = ""; pt = ""
		if (match($3, /headers=\[[^]]*\]/)) hf = strs(substr($3, RSTART + 9, RLENGTH - 10))
		if (match($3, /passthrough=\[[^]]*\]/)) pt = substr($3, RSTART + 13, RLENGTH - 14)
		else if (match($3, /passthrough=[^,]*/)) pt = substr($3, RSTART + 12, RLENGTH - 12)
		sec = sec (sec ? "," : "") "{\"env_var\":\"" $2 "\",\"value\":\"\",\"placeholder\":\"$MSB_" $2 "\",\"allowed_hosts\":" hosts($4) ",\"substitution\":{\"headers\":true" (hf ? ",\"header_fields\":" hf : "") "},\"passthrough_hosts\":" (pt ? hosts(pt) : "[]") "}"
	}
	$1 == "E" { env = env (env ? "," : "") "{\"key\":\"" $2 "\",\"value\":\"" $3 "\"}" }
	END {
		printf "{\"resources\":{\"max_cpus\":64,\"max_memory_mib\":4096},\"env\":[%s],\"network\":{\"secrets\":{\"secrets\":[%s]}}}", env, sec
	}' "$@" </dev/null
}

cmd=$1
shift
case $cmd in
ls)
	hold ls
	printf '['
	sep=
	for v in "$D"/vms/*; do
		[ -d "$v" ] || continue
		printf '%s{"name":"%s","status":"%s"}' "$sep" "${v##*/}" "$(cat "$v/status")"
		sep=,
	done
	printf ']'
	;;
snapshot)
	event "snapshot $*"
	# A snapshot of a VM's disk is a copy of its directory, under
	# snapshots/<group>:<member>, so a VM restored from it has its files.
	case $1 in
	create)
		member=$3 sandbox= group=
		while [ $# -gt 0 ]; do
			case $1 in
			--sandbox) sandbox=$2 ;;
			--group) group=$2 ;;
			esac
			shift
		done
		# As msb: never over a snapshot of the same name.
		if [ -d "$D/snapshots/$group:$member" ]; then
			echo "error: snapshot $group:$member already exists" >&2
			exit 1
		fi
		mkdir -p "$D/snapshots" "$D/snapshot-mounts" &&
			cp -a "$D/vms/$sandbox/fs" "$D/snapshots/$group:$member" || exit 1
		sed 's/:.*//' "$D/vms/$sandbox/mounts" >"$D/snapshot-mounts/$group:$member" 2>/dev/null
		;;
	rm) rm -rf "${D:?}/snapshots/$2" "$D/snapshot-mounts/$2" ;;
	# The base is always there (it is built elsewhere); any other
	# snapshot once made here.
	inspect) case $2 in dine-base:*) ;; *) [ -d "$D/snapshots/$2" ] || exit 1 ;; esac ;;
	esac
	;;
restore)
	name= mounts= missing_ok=no
	while [ $# -gt 1 ]; do
		case $1 in
		--name) name=$2 ;;
		-v) mounts="$mounts${2#*:}
" ;;
		--allow-missing-resources) missing_ok=yes ;;
		esac
		shift
	done
	if [ -f "$D/snapshot-mounts/$1" ] && [ $missing_ok = no ]; then
		missing=
		for g in $(cat "$D/snapshot-mounts/$1"); do
			printf '%s' "$mounts" | sed 's/:.*//' | grep -qxF "$g" || missing="${missing:+$missing, }mount $g"
		done
		if [ -n "$missing" ]; then
			echo "error: invalid config: restore requires destination bindings for: $missing; provide a destination mount for each path or explicitly allow missing resources" >&2
			exit 1
		fi
	fi
	# $1 is the snapshot: a disk snapshotted here, or the base (empty).
	if [ -d "$D/snapshots/$1" ]; then
		mkdir -p "$D/vms/$name" && cp -a "$D/snapshots/$1" "$D/vms/$name/fs" || exit 1
		rm -f "$D/vms/$name/fs/run/sessions/"*
	fi
	mkdir -p "$D/vms/$name/fs/run/sessions" "$D/vms/$name/fs/workspace"
	printf '%s' "$mounts" >"$D/vms/$name/mounts"
	echo "$1" >"$D/vms/$name/from"
	: >"$D/vms/$name/saved"
	: >"$D/vms/$name/active"
	: >"$D/vms/$name/values"
	echo running >"$D/vms/$name/status"
	# Where msb keeps each sandbox's own logs ($MSB_HOME is $FAKE_MSB here).
	mkdir -p "$D/sandboxes/$name/logs"
	echo "runtime: booted $name" >>"$D/sandboxes/$name/logs/runtime.log"
	echo "kernel: Linux booted" >>"$D/sandboxes/$name/logs/kernel.log"
	event "restore $name"
	;;
modify)
	hold modify
	event "modify $*"
	vm=$D/vms/$1
	shift
	saved=$vm/saved
	restart=no
	live=
	while [ $# -gt 0 ] && [ -d "$vm" ]; do
		case $1 in
		--secret)
			name=${2%%@*} hosts=${2##*@} opts=
			case $name in *:*) opts=${name#*:} name=${name%%:*} ;; esac
			# A secret named without options keeps its rule, as in msb.
			[ -n "$opts" ] || opts=$(awk -F"$TAB" -v n="$name" '$1 == "S" && $2 == n { print $3 }' "$saved" 2>/dev/null)
			drop "$saved" S "$name"
			printf 'S\t%s\t%s\t%s\n' "$name" "$opts" "$hosts" >>"$saved"
			# What value msb got for it, as a hash prefix: tests check a
			# credential's value reached the host's msb without writing it.
			eval "val=\${$name:-}"
			event "secret-value $name $(printf %s "$val" | sha256sum | cut -c1-16)"
			live="$live $name"
			;;
		--secret-rm) drop "$saved" S "$2" ;;
		--env) drop "$saved" E "${2%%=*}" && printf 'E\t%s\t%s\n' "${2%%=*}" "${2#*=}" >>"$saved" ;;
		--env-rm) drop "$saved" E "$2" ;;
		--restart)
			restart=yes
			shift
			continue
			;;
		*)
			shift
			continue
			;;
		esac
		shift 2
	done
	if [ $restart = yes ]; then
		# As at start: msb resolves every saved secret before it boots.
		for var in $(awk -F"$TAB" '$1 == "S" { print $2 }' "$saved" 2>/dev/null); do
			eval "val=\${$var:-}"
			[ -n "$val" ] || {
				echo "error: invalid config: secret $var: host environment variable $var is not set" >&2
				exit 1
			}
		done
		cp "$saved" "$vm/active"
		boot_values "$vm"
	elif [ "$(cat "$vm/status" 2>/dev/null)" = running ]; then
		# A live rotation: msb resolves each value first and changes none
		# when one is unset or empty.
		for name in $live; do
			eval "val=\${$name:-}"
			[ -n "$val" ] || {
				echo "error: secret $name: host environment variable $name is not set" >&2
				exit 1
			}
		done
		for name in $live; do
			eval "val=\${$name:-}"
			awk -F"$TAB" -v n="$name" '$1 != n' "$vm/values" >"$vm/values.new" && mv "$vm/values.new" "$vm/values"
			printf '%s\t%s\n' "$name" "$val" >>"$vm/values"
		done
	fi
	echo '{"applied": true, "conflicts": [], "changes": []}'
	;;
inspect)
	vm=$D/vms/$1
	if [ -d "$vm" ] && [ "$(cat "$vm/status")" = running ]; then
		printf '{"status":"Running","config":%s,"active_config":%s}' "$(rules_json "$vm/saved")" "$(rules_json "$vm/active")"
	elif [ -d "$vm" ]; then
		printf '{"status":"Stopped","config":%s,"active_config":null}' "$(rules_json "$vm/saved")"
	else
		echo "sandbox $1 not found" >&2
		exit 1
	fi
	;;
start)
	hold start
	# As msb 0.7.15: -q hides the error too, so a failed start says nothing.
	quiet=no
	[ "$1" = -q ] && quiet=yes && shift
	fail() {
		[ $quiet = yes ] || echo "error: $*" >&2
		exit 1
	}
	vm=$D/vms/$1
	# $FAKE_MSB/fail-start makes the next start fail: its text on stdout,
	# nothing on stderr, exit 1.
	if [ -f "$D/fail-start" ]; then
		cat "$D/fail-start"
		exit 1
	fi
	# msb resolves every saved secret from its own environment before it
	# spawns the VM, so a secret whose variable is not set fails the boot
	# before the VM writes any log.
	for var in $(awk -F"$TAB" '$1 == "S" { print $2 }' "$vm/saved" 2>/dev/null); do
		eval "val=\${$var:-}"
		[ -n "$val" ] || fail "invalid config: secret $var: host environment variable $var is not set"
	done
	echo running >"$vm/status"
	cp "$vm/saved" "$vm/active" 2>/dev/null
	boot_values "$vm"
	event "start $1"
	;;
stop)
	hold stop
	echo stopped >"$D/vms/$2/status"
	end_keeper "$D/vms/$2"
	rm -f "$D/vms/$2/fs/run/sessions/"*
	end_real "$D/vms/$2"
	;;
rm)
	hold rm
	shift $(($# - 1))
	# Gone at once, as msb's own rm is: the folder is moved out of vms
	# first, so a command alongside (a live secret change, a copy) writes
	# into nothing instead of into a folder rm -rf is emptying, which it
	# then cannot remove.
	gone=$D/removed-$1-$$
	mv "$D/vms/$1" "$gone" 2>/dev/null || exit 0
	end_keeper "$D/vms/$1" "$gone"
	rm -rf "$gone" 2>/dev/null || { end_keeper "$D/vms/$1" "$gone"; rm -rf "$gone"; }
	;;
cp)
	# cp -q HOST NAME:GUEST copies into the VM's directory, as msb does.
	[ "$1" = -q ] && shift
	case $2 in *:*)
		vm=$D/vms/${2%%:*}
		dest=$vm/fs${2#*:}
		# As in a guest, a program's file cannot be opened for writing
		# while it runs (ETXTBSY): in a running VM, each session's server
		# is dine-guest, so a copy straight over it fails as msb's does.
		if [ "${2#*:}" = /usr/local/bin/dine-guest ] && [ "$(cat "$vm/status" 2>/dev/null)" = running ] &&
			[ -n "$(ls -A "$vm/fs/run/sessions" 2>/dev/null)" ]; then
			echo "error: sandbox fs error: open: Text file busy (os error 26)" >&2
			exit 1
		fi
		mkdir -p "$(dirname "$dest")" && cp "$1" "$dest" || exit 1
		;;
	esac
	;;
exec)
	# -e K=V sets a variable of the program's environment, as msb does;
	# the session keeps them, so a test can read what its program got.
	guest_env=
	while [ "$1" != -- ]; do
		if [ "$1" = -e ]; then
			guest_env="$guest_env$2
"
			shift 2
			continue
		fi
		name=$1
		shift
	done
	shift
	# `env K=V... CMD`, as dined launches a session with a variable set:
	# CMD runs with them.
	if [ "$1" = env ]; then
		shift
		while case $1 in *=*) true ;; *) false ;; esac; do
			export "$1"
			shift
		done
	fi
	vm=$D/vms/$name
	[ -d "$vm" ] || {
		echo "sandbox $name not found" >&2
		exit 1
	}
	# $FAKE_MSB/hold-exec: the command waits here, before msb's own look
	# at the VM, and goes on even when dined is gone, as a msb exec that
	# was starting when dined died. Each waiting one's pid is in held-exec/.
	if [ -e "$D/hold-exec" ]; then
		mkdir -p "$D/held-exec" && : >"$D/held-exec/$$"
		while [ -e "$D/hold-exec" ]; do sleep 0.05; done
	fi
	# As msb 0.7.15: exec on a stopped sandbox boots it first, resolving
	# every saved secret from msb's environment.
	if [ "$(cat "$vm/status" 2>/dev/null)" != running ]; then
		event "exec-boot $name"
		for var in $(awk -F"$TAB" '$1 == "S" { print $2 }' "$vm/saved" 2>/dev/null); do
			eval "val=\${$var:-}"
			[ -n "$val" ] || {
				echo "error: invalid config: secret $var: host environment variable $var is not set" >&2
				exit 1
			}
		done
		echo running >"$vm/status"
		cp "$vm/saved" "$vm/active" 2>/dev/null
		boot_values "$vm"
	fi
	# $FAKE_MSB/fail-exec: msb cannot reach the guest at all (its agent
	# restarting, the VM's vsock wedged), so dined can see nothing in it.
	if [ -f "$D/fail-exec" ]; then
		echo "error: exec: the sandbox's agent did not answer" >&2
		exit 1
	fi
	fs=$vm/fs
	ses=$fs/run/sessions
	# Programs that run for real do so in the VM's directory, as its user.
	export HOME="$fs/home/dine"
	mkdir -p "$HOME"
	case "$1 ${2:-} ${3:-}" in
	"dine-guest session run")
		id=$4
		shift 5
		if [ -f "$ses/$id" ]; then
			echo "session $id is already running" >&2
			exit 1
		fi
		echo "$*" >"$ses/$id"
		printf '%s' "$guest_env" >"$ses/$id.env"
		# <session>.hooks-only: dined launched it hooks-only (DINE_HOOKS_ONLY).
		[ -n "${DINE_HOOKS_ONLY:-}" ] && : >"$ses/$id.hooks-only"
		# Each launch is its own program, with a pid of its own: counted
		# under a lock, as sandboxes launch at the same moment.
		n=$(flock "$D/next-pid.lock" sh -c 'n=$(($(cat "$1" 2>/dev/null || echo 1000) + 1)); echo "$n" >"$1"; echo "$n"' sh "$D/next-pid")
		echo "$n" >"$ses/$id.pid"
		# The build of dine-guest its server runs: the one installed now.
		installed_build >"$ses/$id.guest"
		# $fs/launch-status: what each program launched now first says.
		[ -f "$fs/launch-status" ] && cp "$fs/launch-status" "$ses/$id.status"
		event "launch $id $(echo "$*" | tr '\n' ' ')"
		# $D/real-sessions (with DINE_TEST_GUEST): the program also runs for
		# real, under a real session server in the VM's /run/dine, with
		# $D/bin first on its PATH (a test's stand-in agent there). Attaches
		# reach that server, so its status and hooks are the real ones.
		if [ -f "$D/real-sessions" ] && [ -n "${DINE_TEST_GUEST:-}" ]; then
			mkdir -p "$fs/run/dine"
			printf 'PATH="%s:$PATH"\n' "$D/bin" >"$HOME/.profile"
			(
				set -f
				IFS='
'
				# Its home is the VM's, as every program here has it.
				for kv in $guest_env; do
					case $kv in HOME=*) continue ;; esac
					export "$kv"
				done
				cd "$fs/workspace" || exit 1
				DINE_RUN="$fs/run/dine" exec "$DINE_TEST_GUEST" session run "$id" -- "$@"
			) </dev/null >/dev/null 2>>"$D/sessions.err" &
			k=$!
			echo "$k" >"$fs/run/dine/$id.server"
			# It ends with the stand-in VM's directory, as the keeper does.
			(while [ -d "$fs" ] && kill -0 "$k" 2>/dev/null; do sleep 1; done; kill "$k" 2>/dev/null) </dev/null >/dev/null 2>&1 &
			# Back once its server answers: every attach then reaches it.
			n=0
			while [ ! -S "$fs/run/dine/$id.sock" ] && [ $n -lt 200 ]; do
				sleep 0.05
				n=$((n + 1))
			done
		fi
		;;
	# The profile and guides for real when a test gives dine-guest, into
	# the VM's home, so a test can read what the sandbox got.
	"dine-guest profile have")
		[ -n "${DINE_TEST_GUEST:-}" ] || { echo '{}'; exit 0; }
		exec "$DINE_TEST_GUEST" profile have
		;;
	"dine-guest profile apply")
		[ -n "${DINE_TEST_GUEST:-}" ] || exec cat >/dev/null
		exec "$DINE_TEST_GUEST" profile apply
		;;
	"dine-guest guide "* | "dine-guest guide")
		[ -n "${DINE_TEST_GUEST:-}" ] || exec cat >/dev/null
		shift
		exec "$DINE_TEST_GUEST" "$@"
		;;
	# The uplink for real when a test gives dine-guest, so `dine` in the
	# sandbox (the test runs it on the VM's run dir) reaches dined.
	"dine-guest uplink ")
		[ -n "${DINE_TEST_GUEST:-}" ] || exec cat >/dev/null
		mkdir -p "$fs/run/dine"
		DINE_RUN="$fs/run/dine" exec "$DINE_TEST_GUEST" uplink
		;;
	# What a session's screen shows: <session>.screen.
	"dine-guest session screen") cat "$ses/$4.screen" 2>/dev/null ;;
	# Work on no remote, from the real dine-guest when a test gives one.
	"dine-guest git unpushed")
		[ -n "${DINE_TEST_GUEST:-}" ] || { echo '{"repos":[]}'; exit 0; }
		exec "$DINE_TEST_GUEST" git unpushed "$fs$4"
		;;
	# The ports listening in the guest: $fs/ports, as dine-guest prints them.
	"dine-guest ports ") cat "$fs/ports" 2>/dev/null || echo '[]' ;;
	# A tunnel into a guest port: the real dine-guest when a test gives one,
	# to the host port $D/port-<port> names (else the same port).
	"dine-guest connect "*)
		[ -n "${DINE_TEST_GUEST:-}" ] || exit 1
		p=$3
		[ -f "$D/port-$p" ] && p=$(cat "$D/port-$p")
		exec "$DINE_TEST_GUEST" connect "$p"
		;;
	"dine-guest ssh-relay ")
		# The real dine-guest when a test gives one, its run dir the VM's.
		[ -n "${DINE_TEST_GUEST:-}" ] || { cat >/dev/null; exit 0; }
		mkdir -p "$fs/run/dine"
		DINE_RUN="$fs/run/dine" exec "$DINE_TEST_GUEST" ssh-relay
		;;
	"dine-guest services "*)
		# Host services, for real when the test gives dine-guest: a guest
		# port listens where $D/port-<port> says, else on itself.
		shift 2
		for p in "$@"; do
			[ -f "$D/port-$p" ] && p="$p=$(cat "$D/port-$p")"
			set -- "$@" "$p"
			shift
		done
		[ -n "${DINE_TEST_GUEST:-}" ] || exec cat >/dev/null
		mkdir -p "$fs/run/dine"
		# The keeper is started detached (-d) and outlives the exec.
		if [ "$1" = keep ]; then
			DINE_RUN="$fs/run/dine" "$DINE_TEST_GUEST" services "$@" </dev/null >/dev/null 2>>"$D/services.err" &
			# The stand-in VM is its directory: the keeper ends with it, even
			# when it started after the test's cleanup looked for it.
			k=$!
			(while [ -d "$fs" ]; do sleep 1; done; kill "$k") </dev/null >/dev/null 2>&1 &
			exit 0
		fi
		DINE_RUN="$fs/run/dine" exec "$DINE_TEST_GUEST" services "$@" 2>>"$D/services.err"
		;;
	"dine-guest session attach")
		# A real session server the test started in the VM's /run/dine
		# (with DINE_TEST_GUEST): attached through the real dine-guest.
		if [ -n "${DINE_TEST_GUEST:-}" ] && [ -S "$fs/run/dine/$4.sock" ]; then
			DINE_RUN="$fs/run/dine" exec "$DINE_TEST_GUEST" session attach "$4"
		fi
		hold attach
		# Whatever is typed lands in <session>.typed. The session reports
		# the status in <session>.status (idle when there is none) while it
		# runs, and its exit once <session>.exit holds a code: a crash.
		# (A background job's own stdin is /dev/null, so it reads a copy.)
		# What the program printed is <session>.out: every attach gets all
		# of it first, then what is added, as the real session's scrollback.
		exec 3<&0
		cat <&3 >>"$ses/$4.typed" &
		sent=0
		# <session>.forge: the agent has put its own server on the session's
		# socket and sends running and exited frames as fast as it can.
		while [ -f "$ses/$4.forge" ]; do
			frame 3 '{"state":"working"}'
			frame 3 '{"state":"exited","code":1}'
			oct 4; oct 0; oct 0; oct 0; oct 4
			oct 0; oct 0; oct 0; oct 1
		done
		while [ -f "$ses/$4" ]; do
			# msb lost the guest: the stream breaks as every exec does.
			[ -f "$D/fail-exec" ] && exit 1
			size=$(wc -c <"$ses/$4.out" 2>/dev/null || echo 0)
			if [ "$size" -gt "$sent" ]; then
				frame 1 "$(tail -c +$((sent + 1)) "$ses/$4.out" | head -c "$((size - sent))")"
				sent=$size
			fi
			if [ -f "$ses/$4.exit" ]; then
				c=$(cat "$ses/$4.exit")
				frame 3 "{\"state\":\"exited\",\"code\":$c}"
				oct 4; oct 0; oct 0; oct 0; oct 4
				oct 0; oct 0; oct $((c / 256)); oct $((c % 256))
				while [ -f "$ses/$4.exit" ]; do sleep 0.1; done
				continue
			fi
			st=$(cat "$ses/$4.status" 2>/dev/null || echo idle)
			frame 3 "{\"state\":\"$st\"}"
			sleep 0.2
		done
		;;
	# <session>.noalive: the check fails though the session runs (a busy VM).
	# <session>.hangalive: the check never answers (a wedged VM).
	"dine-guest session alive")
		[ -f "$ses/$4.hangalive" ] && sleep 30
		test -f "$ses/$4" && [ ! -f "$ses/$4.noalive" ]
		;;
	"dine-guest session kill")
		# The program ends on SIGTERM, as a harness does.
		[ -f "$ses/$4" ] || exit 1
		event "kill $4"
		if [ -n "${DINE_TEST_GUEST:-}" ] && [ -S "$fs/run/dine/$4.sock" ]; then
			DINE_RUN="$fs/run/dine" "$DINE_TEST_GUEST" session kill "$4" || exit 1
		fi
		echo 143 >"$ses/$4.exit"
		;;
	"dine-guest session reap")
		[ -f "$ses/$4" ] && exit 1
		event "reap $4"
		rm -f "$ses/$4".*
		;;
	"dine-guest health "*)
		# Per session: its server answers while <session> exists, unless
		# <session>.noprobe does (a server from an older dine-guest, which
		# drops the probe: only `session alive` and attach reach it); it has
		# been quiet <session>.quiet ms and used <session>.cpu ms of CPU.
		# The kernel's OOM kills are lines "seq pid name" in $fs/oom-kills.
		shift 2
		# $fs/nohealth: the health check fails (an older dine-guest has none).
		[ -f "$fs/nohealth" ] && exit 1
		printf '{"boot":"%s","oom_kills":[' "$(cat "$fs/boot" 2>/dev/null || echo boot-1)"
		sep=
		[ -f "$fs/oom-kills" ] && while read -r seq pid pname; do
			printf '%s{"seq":%s,"pid":%s,"name":"%s"}' "$sep" "$seq" "$pid" "$pname"
			sep=,
		done <"$fs/oom-kills"
		printf '],"guest":"%s","sessions":{' "$(installed_build)"
		sep=
		for id in "$@"; do
			if [ -f "$ses/$id" ] && [ ! -f "$ses/$id.noprobe" ]; then
				ex=null pid=$(cat "$ses/$id.pid" 2>/dev/null || echo 100)
				[ -f "$ses/$id.exit" ] && ex=$(cat "$ses/$id.exit") && pid=null
				printf '%s"%s":{"server":true,"pid":%s,"exit":%s,"quiet_ms":%s,"cpu_ms":%s,"guest":"%s","busy":%s}' "$sep" "$id" "$pid" "$ex" \
					"$(cat "$ses/$id.quiet" 2>/dev/null || echo 0)" "$(cat "$ses/$id.cpu" 2>/dev/null || echo 0)" \
					"$(cat "$ses/$id.guest" 2>/dev/null)" "$(busy_json "$ses/$id.busy")"
			else
				printf '%s"%s":{"server":false}' "$sep" "$id"
			fi
			sep=,
		done
		printf '}}'
		# hold-health: what it read is answered only once released.
		hold health
		;;
	"dine-guest session end")
		# A real server ends for real; its program may have exited by itself.
		if [ -n "${DINE_TEST_GUEST:-}" ] && [ -S "$fs/run/dine/$4.sock" ]; then
			DINE_RUN="$fs/run/dine" "$DINE_TEST_GUEST" session end "$4" || exit 1
			rm -f "$ses/$4" "$ses/$4.exit" "$ses/$4.status" "$fs/run/dine/$4.server"
			event "end $4"
			exit 0
		fi
		[ -f "$ses/$4.exit" ] || exit 1
		rm -f "$ses/$4" "$ses/$4.exit" "$ses/$4.status"
		event "end $4"
		;;
	"git clone -q")
		hold clone
		# $FAKE_MSB/fail-clone: the guest cannot reach the repository.
		if [ -f "$D/fail-clone" ]; then
			cat "$D/fail-clone" >&2
			exit 128
		fi
		# git clone -q [--branch B] URL PATH
		br=
		if [ "$4" = --branch ]; then
			br=$5
			shift 2
		fi
		# A real repository, so checkpoints of it are real too.
		git init -q -b main "$fs$6" &&
			echo "# ${6##*/}" >"$fs$6/README.md" &&
			git -C "$fs$6" add README.md &&
			git -C "$fs$6" -c user.name=alice -c user.email=alice@example.com commit -q -m first ||
			exit 1
		event "clone $5 $6${br:+ branch $br}"
		;;
	"git init -q")
		git init -q -b main "$fs$4" || exit 1
		event "init $4"
		;;
	# The owner's setup script (copied to /root/dine-setup), run as dine
	# runs it, in the VM's directory with $ROOT naming it: a test's script
	# writes "$ROOT/usr/local/bin/tool".
	"sh -c chmod 700 /root/dine-setup"*)
		event "setup-script $name"
		(cd "$fs" && ROOT=$fs sh "$fs/root/dine-setup" </dev/null >"$fs/root/dine-setup.log" 2>&1)
		s=$?
		tail -c 16384 "$fs/root/dine-setup.log"
		rm -f "$fs/root/dine-setup" "$fs/root/dine-setup.log"
		echo
		echo "dine-setup: exit $s"
		;;
	*)
		# What is left of a session, as dined's probe asks the guest: its
		# server answers (alive), or its program runs on without it
		# (<session>.orphan: orphaned), or nothing of it is left (gone).
		if [ "$1" = sh ] && case "${3:-}" in *"dine: session seen"*) true ;; *) false ;; esac; then
			[ -f "$ses/$5.hangalive" ] && sleep 30
			if test -f "$ses/$5" && [ ! -f "$ses/$5.noalive" ]; then
				echo alive
			# Its program runs (the session's file is there) though its server
			# does not answer, or runs on after its server died (.orphan).
			elif [ -f "$ses/$5" ] || [ -f "$ses/$5.orphan" ]; then
				echo orphaned
			else
				echo gone
			fi
			exit 0
		fi
		# An agent's config file in its home, kept only when missing, as dined
		# writes it, so a test can read what the sandbox got.
		if [ "$1" = sh ]; then
			case "${3:-}" in 'f="$HOME/$1"'*)
				f=$fs/home/dine/$5
				# Read back, as dined reads a file it adds to (Pi's models.json).
				case "$3" in *'|| head -c '*) [ ! -f "$f" ] || head -c 262145 "$f"; exit 0 ;; esac
				# Kept when present, unless dined writes it on every start.
				case "$3" in *'exec cat >/dev/null'*) [ -e "$f" ] && { cat >/dev/null; exit 0; } ;; esac
				mkdir -p "${f%/*}" && cat >"$f" || exit 1
				event "home-file $5"
				exit 0
				;;
			esac
		fi
		# agy's token file, written for real from the variable the VM has,
		# as in a guest.
		if [ "$1" = sh ]; then
			case "${3:-}" in *antigravity-oauth-token*)
				rules=$vm/active
				[ -f "$rules" ] || rules=$vm/saved
				ANTIGRAVITY_OAUTH_TOKEN=$(awk -F"$TAB" '$1 == "E" && $2 == "ANTIGRAVITY_OAUTH_TOKEN" { print $3 }' "$rules")
				export ANTIGRAVITY_OAUTH_TOKEN
				DINE_FAKE_VM=$vm exec "$@"
				;;
			esac
		fi
		# An uploaded file, written as dined writes it: never over another.
		if [ "$1" = sh ] && [ "$3" = 'mkdir -p "$1" && set -C && cat > "$2"' ]; then
			mkdir -p "$fs$5" && (set -C && cat >"$fs$6") || exit 1
			event "file $6"
			exit 0
		fi
		# Commands on the guest's files run on the VM's directory: each
		# argument that is a guest path becomes the same path in it. A test
		# that runs the sandbox's Chrome for real names its DevTools port in
		# <vm>/chrome-port, which stands for the guest's 9222.
		real=no
		case $1 in rm | find | test | git) real=yes ;; esac
		n=$#
		for a in "$@"; do
			case $a in
			/workspace* | /home/dine* | /etc/profile.d/dine-* | /etc/claude-code/* | /etc/hosts | /usr/local/share/ca-certificates/* | /usr/local/bin/dine-guest*)
				a="$fs$a"
				[ "$1" = sh ] && real=yes
				;;
			9222) [ -f "$vm/chrome-port" ] && a=$(cat "$vm/chrome-port") ;;
			esac
			set -- "$@" "$a"
		done
		shift "$n"
		if [ $real = yes ]; then
			[ "$1" = sh ] && [ "$2" = -c ] && case $3 in *"dine checkpoint"*) event "checkpoint $5" ;; esac
			DINE_FAKE_VM=$vm exec "$@"
		fi
		[ "$1" = sh ] && [ "$2" = -c ] && case $3 in *drop_caches*) event "reclaim $name" ;; esac
		cat >/dev/null
		;;
	esac
	;;
metrics)
	# `metrics --follow`: with FAKE_MSB_METRICS set, every second a line for
	# each running sandbox a test gave a CPU use (vms/<name>/cpu, percent
	# of one CPU), until dined is gone. Otherwise none, as an msb without
	# metrics.
	[ -n "${FAKE_MSB_METRICS:-}" ] || exit 1
	while kill -0 "$PPID" 2>/dev/null; do
		for v in "$D"/vms/*; do
			[ -f "$v/cpu" ] && [ "$(cat "$v/status")" = running ] || continue
			printf '{"name":"%s","state":"running","cpu_percent":%s}\n' "${v##*/}" "$(cat "$v/cpu")"
		done
		sleep 1
	done
	;;
*) ;;
esac
