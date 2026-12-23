#!/bin/sh
# dine: carries this clone's work and its newest Claude Code conversation
# into a new dine sandbox, whose agent resumes it. In your clone:
#   curl -fsSL @APP@/handoff | sh
#   curl -fsSL @APP@/handoff | sh -s -- [options] ["first message"]
#     --session ID   that conversation instead of the newest
#     --no-session   the code only; the agent starts a new conversation
#     --full         the whole history, even of a public repository
#     --yes          send it without asking
# It needs only sh, curl, git, tar and awk, and changes nothing here.
main() {
  set -eu
  app=@APP@
  session= nosession= full= yes= prompt=
  while [ $# -gt 0 ]; do
    case $1 in
    --session)
      [ $# -ge 2 ] || die "--session needs an id"
      session=$2; shift 2 ;;
    --no-session) nosession=yes; shift ;;
    --full) full=yes; shift ;;
    --yes | -y) yes=yes; shift ;;
    -h | --help) usage; exit 0 ;;
    -*) die "unknown option $1 (see --help)" ;;
    *) prompt=$1; shift ;;
    esac
  done
  for c in git curl awk; do
    command -v $c >/dev/null 2>&1 || die "this needs $c"
  done
  top=$(git rev-parse --show-toplevel 2>/dev/null) || die "run this in your clone of the project"
  cd "$top"
  abs=$(pwd -P)
  umask 077
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/dine-handoff.XXXXXX")
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 130' INT TERM

  # The history the sandbox lacks. It fetches only what the project's
  # remote shows anyone over HTTPS (a public repository; an SSH remote is
  # asked at its HTTPS address), so the pack leaves out the branches the
  # remote has now. Anything else (a private repository, a host the
  # sandbox cannot reach) gets the whole history from here.
  origin=$(git remote get-url origin 2>/dev/null | sed -E 's#^([A-Za-z][A-Za-z0-9+.-]*://)[^/@]*@#\1#' || true)
  public= tips=
  if [ -z "$full" ] && public=$(https_remote "$origin"); then
    tips=$(heads "$public") || public=
  fi
  # The work: the branch checked out and the working tree, nothing here changed.
  if [ -n "$public" ]; then
    sh -c "$(snapshot)" sh "$abs" current commits $tips >"$tmp/repo.bundle" 2>"$tmp/err"
  else
    sh -c "$(snapshot)" sh "$abs" current none >"$tmp/repo.bundle" 2>"$tmp/err"
  fi || die "could not pack the work: $(cat "$tmp/err")"

  # The conversation: Claude Code's newest for this folder, or the one named.
  folder=${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/$(printf '%s' "$abs" | sed 's/[^A-Za-z0-9]/-/g')
  if [ -n "$nosession" ]; then
    session=
  elif [ -n "$session" ]; then
    uuid "$session" && [ -f "$folder/$session.jsonl" ] || die "no Claude Code session $session in $folder"
  else
    session=
    for f in $(ls -t "$folder" 2>/dev/null); do
      case $f in *.jsonl) id=${f%.jsonl}; if uuid "$id" && [ -f "$folder/$f" ]; then session=$id; break; fi ;; esac
    done
  fi
  mkdir "$tmp/claude"
  if [ -n "$session" ]; then
    mask <"$folder/$session.jsonl" >"$tmp/claude/$session.jsonl"
    if [ -d "$folder/$session" ]; then
      (cd "$folder" && find "$session" -type f) |
        grep -E '^[0-9a-f-]{36}(/[A-Za-z0-9_-][A-Za-z0-9._-]{0,199}){1,4}$' |
        while IFS= read -r f; do
          mkdir -p "$tmp/claude/$(dirname "$f")"
          mask <"$folder/$f" >"$tmp/claude/$f"
        done
    fi
  fi

  # What goes, and a question before anything leaves (then, once it is
  # approved, another naming who approved it, before the work goes).
  branch=$(git symbolic-ref -q --short HEAD || echo "a detached HEAD")
  {
    echo "Going to a new dine sandbox, its conversation scrubbed of secrets dine recognizes:"
    echo "  $abs on $branch, with these uncommitted and untracked files:"
    git status --porcelain | sed -n '1,50s/^/    /p'
    n=$(git status --porcelain | wc -l | tr -d ' ')
    [ "$n" -le 50 ] || echo "    ... and $((n - 50)) more"
    if [ -n "$session" ]; then echo "  the Claude Code conversation $session"; else echo "  no conversation"; fi
    if [ -n "$public" ]; then
      echo "  the history $public does not have (the sandbox fetches the rest from there)"
    else
      echo "  the whole history"
    fi
    echo "Untracked files are sent as they are: read the list."
    [ -z "$prompt" ] || echo "  and the first message: $prompt"
  } >&2
  if [ -z "$yes" ]; then
    ( exec </dev/tty ) 2>/dev/null || die "no terminal to ask in: add --yes (curl ... | sh -s -- --yes) to send it without being asked"
    ask "Sign in to dine to send it?"
  fi

  # The upload: each part as `<size> <name>` and its bytes. The remote the
  # sandbox fetches from is the address that answered.
  [ -z "$public" ] || origin=$public
  up=$tmp/upload
  : >"$up"
  word folder "$abs"
  word project "$(basename "$abs")"
  word branch "$branch"
  [ -z "$origin" ] || word origin "$origin"
  [ -z "$session" ] || word session "$session"
  part repo.bundle "$tmp/repo.bundle"
  (cd "$tmp" && find claude -type f) | while IFS= read -r f; do part "$f" "$tmp/$f"; done

  # Sign in: approve this terminal in the app (OAuth 2.0 device grant).
  # The first message and the repository go now, so the person approving
  # sees them.
  r=$(curl -fsS -X POST --data-urlencode "client_id=dine-handoff" --data-urlencode "folder=$abs" \
    --data-urlencode "branch=$branch" --data-urlencode "origin=$origin" \
    --data-urlencode "prompt=$prompt" "$app/handoff/device") ||
    die "could not reach $app"
  device_code=$(field "$r" device_code)
  user_code=$(field "$r" user_code)
  complete=$(field "$r" verification_uri_complete)
  interval=$(field "$r" interval)
  [ -n "$device_code" ] && [ -n "$user_code" ] || die "unexpected answer from $app: $r"
  {
    echo
    echo "Approve this terminal in dine: open"
    echo "  $complete"
    echo "and check the code there is  $user_code"
    echo
    echo "Waiting for approval..."
  } >&2
  # The device code goes in a file, never on a command line others can read.
  printf '%s' "$device_code" >"$tmp/device_code"
  token=
  while [ -z "$token" ]; do
    sleep "${interval:-5}"
    out=$(curl -sS -X POST -w '\n%{http_code}' \
      --data-urlencode "grant_type=urn:ietf:params:oauth:grant-type:device_code" \
      --data-urlencode "device_code@$tmp/device_code" "$app/handoff/token") || die "could not reach $app"
    status=$(printf '%s\n' "$out" | tail -n 1)
    body=$(printf '%s\n' "$out" | sed '$d')
    if [ "$status" = 200 ]; then
      token=$(field "$body" access_token)
      by=$(field "$body" approved_by)
      [ -n "$token" ] || die "unexpected answer from $app: $body"
      break
    fi
    case $(field "$body" error) in
    authorization_pending) ;;
    slow_down) interval=$((${interval:-5} + 5)) ;;
    access_denied) die "the request was denied in the app; nothing was sent" ;;
    expired_token) die "the code expired before it was approved; run this again" ;;
    *) die "signing in failed: $body" ;;
    esac
  done
  # Who approved it, before anything leaves: a code someone else saw and
  # approved first would send the work to them.
  echo "Approved by ${by:-someone}." >&2
  [ -n "$yes" ] || ask "Send it?"
  # The token goes in a header file, never on a command line others can read.
  printf 'Authorization: Bearer %s\n' "$token" >"$tmp/auth"

  # Sent in pieces of 8 MiB, each a request of its own.
  size=$(wc -c <"$up" | tr -d ' ')
  sent=0 i=0
  while [ "$sent" -lt "$size" ]; do
    dd if="$up" of="$tmp/piece" bs=1048576 skip=$((i * 8)) count=8 2>/dev/null
    n=$(wc -c <"$tmp/piece" | tr -d ' ')
    [ "$n" -gt 0 ] || die "could not read the upload"
    curl -fsS -o /dev/null -H @"$tmp/auth" -H 'Content-Type: application/octet-stream' \
      --data-binary @"$tmp/piece" "$app/handoff/upload?offset=$sent" || die "sending the work failed"
    sent=$((sent + n)) i=$((i + 1))
    printf '\rdine: sent %s of %s KiB' "$(((sent + 1023) / 1024))" "$(((size + 1023) / 1024))" >&2
  done
  echo >&2
  echo "dine: starting the agent..." >&2
  # The sandbox's own progress as it starts and brings the work in, then
  # `ok <url>` once the agent runs, or `error <why>` lines.
  : >"$tmp/url"
  : >"$tmp/failed"
  curl -sS -N -H @"$tmp/auth" -X POST "$app/handoff/finish" | while IFS= read -r l; do
    case $l in
    ("ok "*) printf '%s\n' "${l#ok }" >"$tmp/url" ;;
    ("error "*) printf '%s\n' "${l#error }" >>"$tmp/failed" ;;
    (*) printf 'dine: %s\n' "$l" >&2 ;;
    esac
  done
  [ ! -s "$tmp/failed" ] || die "starting the agent failed:
$(cat "$tmp/failed")"
  url=$(cat "$tmp/url")
  [ -n "$url" ] || die "starting the agent failed: $app stopped answering before the agent started"
  if [ -n "$session" ]; then
    echo "The agent resumes Claude Code session $session in a new sandbox:"
  else
    echo "The agent starts in a new sandbox:"
  fi
  echo "  $url"
}

# A yes or no from the terminal; anything but yes stops it.
ask() {
  printf '%s [y/N] ' "$1" >&2
  read -r answer </dev/tty || answer=
  case $answer in y | Y | yes) ;; *) die "nothing was sent" ;; esac
}

die() {
  printf 'dine: %s\n' "$*" >&2
  exit 1
}

usage() {
  cat <<'USAGE'
Carries this clone's work and its newest Claude Code conversation into a
new dine sandbox, whose agent resumes it. In your clone:
  curl -fsSL @APP@/handoff | sh -s -- [options] ["first message"]
    --session ID   that conversation instead of the newest
    --no-session   the code only; the agent starts a new conversation
    --full         the whole history, even of a public repository
    --yes          send it without asking
USAGE
}

# The HTTPS address of a remote given as https://, ssh:// or host:path,
# or nothing (and a failure) for any other.
https_remote() {
  printf '%s\n' "$1" | sed -n -E \
    -e 's#^https://([A-Za-z0-9.-]+)/([A-Za-z0-9._~/-]+)$#https://\1/\2#p' \
    -e 's#^ssh://([A-Za-z0-9._-]+@)?([A-Za-z0-9.-]+)/([A-Za-z0-9._~/-]+)$#https://\2/\3#p' \
    -e 's#^([A-Za-z0-9._-]+@)?([A-Za-z0-9.-]+):([A-Za-z0-9._~-][A-Za-z0-9._~/-]*)$#https://\2/\3#p' |
    head -n 1 | grep .
}

# The branch tips a remote shows anyone: asked with no sign-in and none of
# this computer's git settings (which may send it over SSH or sign in).
heads() {
  (cd "$tmp" && GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0 \
    GIT_ASKPASS=false SSH_ASKPASS=false git -c credential.helper= \
    -c http.lowSpeedLimit=1000 -c http.lowSpeedTime=10 ls-remote --heads -- "$1" >"$tmp/heads" 2>/dev/null) ||
    return 1
  awk '{ print $1 }' "$tmp/heads"
}

uuid() {
  case $1 in
  [0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]) return 0 ;;
  *) return 1 ;;
  esac
}

# A JSON answer's field (a string or a number with no quote in it).
field() {
  printf '%s' "$1" | sed -n 's/.*"'"$2"'":"\{0,1\}\([^",}]*\)"\{0,1\}[,}].*/\1/p' | head -n 1
}

word() {
  printf '%s' "$2" >"$tmp/word"
  part "$1" "$tmp/word"
}

part() {
  printf '%s %s\n' "$(wc -c <"$2" | tr -d ' ')" "$1" >>"$up"
  cat "$2" >>"$up"
}

# This computer's secrets dine can know of, masked before anything leaves:
# the values (8 characters or more, on one line) of environment variables
# whose names hold TOKEN, SECRET, KEY, PASS, AUTH, PAT, CREDENTIAL, COOKIE
# or SESSION, as they are and as they read inside a JSON string. Tokens by
# their look are masked by dine when the work arrives, before the sandbox.
mask() {
  awk '
    function stars(n,   s) { s = ""; while (n-- > 0) s = s "*"; return s }
    function esc(s,   out, i, c) {
      out = ""
      for (i = 1; i <= length(s); i++) {
        c = substr(s, i, 1)
        if (c == "\\" || c == "\"") out = out "\\"
        out = out c
      }
      return out
    }
    BEGIN {
      n = 0
      for (k in ENVIRON) {
        u = toupper(k); v = ENVIRON[k]
        if (u ~ /TOKEN|SECRET|KEY|PASS|AUTH|PAT|CREDENTIAL|COOKIE|SESSION/ && length(v) >= 8 && index(v, "\n") == 0) {
          known[++n] = v
          e = esc(v)
          if (e != v) known[++n] = e
        }
      }
    }
    {
      line = $0
      for (i = 1; i <= n; i++) {
        out = ""
        while ((p = index(line, known[i])) > 0) {
          out = out substr(line, 1, p - 1) stars(length(known[i]))
          line = substr(line, p + length(known[i]))
        }
        line = out line
      }
      print line
    }'
}

snapshot() {
  cat <<'DINE_SNAPSHOT'
@SNAPSHOT@
DINE_SNAPSHOT
}

main "$@"
