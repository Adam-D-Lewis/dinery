#!/usr/bin/env python3
"""A stand-in for Claude Code 2.1.324 in dine's tests: only what dine's
message delivery depends on, as the real one does it.

- Arguments as dine passes them: `--session-id ID [-- PROMPT]` for a first
  start, `--resume ID` to continue (dine's resume script picks this when
  ~/.claude/projects/*/ID.jsonl exists, which a first start writes).
- Its screen: the conversation, then the input box between two rules, an
  empty box drawn as the line "❯", text as "❯" NBSP text, a paste of more
  than three lines as "[Pasted text #N +M lines]", as 2.1.324 draws it.
- Hooks from the managed settings dine writes (/etc/claude-code in the
  sandbox): UserPromptSubmit with {"prompt": ...} on stdin when a prompt
  is submitted, PreToolUse when it works on its own, Stop when a turn ends;
  none for a command to itself (a line starting with "/" or "!").
- A prompt submitted while it works is queued: its hook runs at once, as
  2.1.324's does, and its turn comes once the turn under way ends.
- Esc twice clears what the input box holds.

What a test turns on, as files in ~/standin:
- `dialog-on-resume`: a resumed conversation shows a select dialog, as
  2.1.324's "Resume this conversation?" for an old one: a paste is dropped
  and Enter answers it. ~/standin/answer answers it as its owner would.
- `slow-start`: it shows a banner, then for that many seconds takes no
  input and drops what was typed (a program still loading).
- `turn-on-resume`: a resumed conversation starts a turn of its own (a
  background task from before the stop reporting in), that many seconds.
- `turn-on-paste`: the same, once, as a paste arrives in the input box: a
  prompt submitted then waits for the end of that turn.
- `hook-delay`: that many seconds between taking a prompt and its hook.
- `crash-on-paste`: it exits with code 1 as a paste arrives (once: the
  flag goes with it).
- `paste-waits`: a paste shows in the input box late, as a busy program
  draws it: only once ~/standin/show-paste exists (once: the flag goes
  with it).
- `paste-shows-with-next`: a paste shows only as the next one arrives,
  just before it (once: the flag goes with it).

What it did is ~/standin/events.jsonl, one JSON object per line.
"""

import json
import os
import select
import subprocess
import sys
import termios
import time
import tty

HOME = os.environ["HOME"]
ST = os.path.join(HOME, "standin")
os.makedirs(ST, exist_ok=True)
SETTINGS = os.path.join(HOME, "..", "..", "etc", "claude-code", "managed-settings.json")
RULE = "─" * 60


def now_ms():
    return int(time.time() * 1000)


def flag(name):
    p = os.path.join(ST, name)
    if not os.path.exists(p):
        return None
    text = open(p).read().strip()
    return float(text) if text else 0.0


def log(event, **kw):
    kw.update(event=event, t=now_ms(), pid=os.getpid())
    with open(os.path.join(ST, "events.jsonl"), "a") as f:
        f.write(json.dumps(kw) + "\n")


args = sys.argv[1:]
session = None
resumed = False
prompt = None
for i, a in enumerate(args):
    if a in ("--session-id", "--resume"):
        session = args[i + 1]
        resumed = a == "--resume"
    if a == "--":
        prompt = " ".join(args[i + 1 :]) or None
        break
transcript = os.path.join(HOME, ".claude", "projects", "-workspace", f"{session}.jsonl")
os.makedirs(os.path.dirname(transcript), exist_ok=True)


def hooks(event, payload):
    try:
        settings = json.load(open(SETTINGS))
    except OSError:
        settings = {}
    payload = dict(payload, session_id=session, hook_event_name=event, transcript_path=transcript)
    for group in settings.get("hooks", {}).get(event, []):
        for h in group.get("hooks", []):
            subprocess.run(["sh", "-c", h["command"]], input=json.dumps(payload).encode(), timeout=10)


conversation = ["Claude Code (stand-in)"]
mode = "loading"
buf = ""
shown = ""
pastes = 0
queue = []
working_until = None
pending = b""


def draw():
    out = ["\x1b[H\x1b[2J"]
    lines = conversation[-12:]
    if mode == "dialog":
        lines += ["Resume this conversation?", "❯ 1. Resume", "  2. Start a new conversation"]
    elif mode == "input":
        text = shown.split("\n")
        lines += [RULE, "❯" + ("\u00a0" + text[0] if shown else "")] + ["  " + t for t in text[1:]] + [RULE]
        if queue:
            lines.append(f"  {len(queue)} queued")
    out.append("\r\n".join(lines))
    os.write(1, "".join(out).encode())


def run_hook(text):
    log("submitted", text=text)
    delay = flag("hook-delay")
    if delay:
        time.sleep(delay)
    hooks("UserPromptSubmit", {"prompt": text})
    log("hooked", text=text)


def submit(text, hooked=False):
    global working_until
    # A command to the program runs without the prompt hook, as 2.1.324's
    # slash and shell commands do.
    if text.lstrip()[:1] in ("/", "!"):
        log("command", text=text)
        conversation.append("❯ " + text)
        draw()
        return
    with open(transcript, "a") as f:
        f.write(json.dumps({"type": "user", "message": text}) + "\n")
    if not hooked:
        run_hook(text)
    conversation.append("❯ " + text.split("\n")[0])
    conversation.append("● Done.")
    working_until = time.time() + 1.0
    draw()


def own_turn(secs):
    global working_until
    log("own-turn")
    hooks("PreToolUse", {"tool_name": "Monitor"})
    conversation.append("● A background task reported in.")
    working_until = time.time() + secs
    draw()


def on_enter():
    global buf, shown, mode
    if mode == "dialog":
        log("dialog-answered", by="keyboard")
        mode = "input"
        draw()
        return
    if mode != "input" or not buf:
        return
    text, buf, shown = buf, "", ""
    if working_until is not None:
        if text.lstrip()[:1] not in ("/", "!"):
            run_hook(text)
        queue.append(text)
        draw()
    else:
        submit(text)


pasted_turn = False
late_paste = None
held_paste = None


def add_text(text, paste):
    global buf, shown, pastes
    buf += text
    if paste and text.count("\n") >= 3:
        pastes += 1
        shown += f"[Pasted text #{pastes} +{text.count(chr(10))} lines]"
    else:
        shown += text
    draw()
last_esc = 0.0


def on_text(text, paste):
    global buf, shown, pastes, pasted_turn
    if mode != "input":
        log("input-dropped", mode=mode, text=text)
        return
    global late_paste, held_paste
    if paste and held_paste is not None:
        earlier, held_paste = held_paste, None
        add_text(earlier, True)
    elif paste and flag("paste-shows-with-next") is not None:
        held_paste = text
        os.remove(os.path.join(ST, "paste-shows-with-next"))
        log("paste-held")
        return
    if paste and flag("paste-waits") is not None:
        late_paste = text
        os.remove(os.path.join(ST, "paste-waits"))
        log("paste-late")
        return
    if paste and flag("crash-on-paste") is not None:
        os.remove(os.path.join(ST, "crash-on-paste"))
        log("crashed")
        termios.tcsetattr(fd, termios.TCSADRAIN, old)
        os._exit(1)
    add_text(text, paste)
    turn = flag("turn-on-paste")
    if paste and turn is not None and not pasted_turn and working_until is None:
        pasted_turn = True
        own_turn(turn)


def feed(data):
    """Handles terminal input; returns what is left of an unfinished paste."""
    global buf, shown
    while data:
        if data.startswith(b"\x1b[200~"):
            end = data.find(b"\x1b[201~")
            if end < 0:
                return data
            on_text(data[6:end].decode(errors="replace").replace("\r\n", "\n").replace("\r", "\n"), True)
            data = data[end + 6 :]
        elif data[:1] == b"\r":
            on_enter()
            data = data[1:]
        elif data[:1] == b"\x15":
            buf = shown = ""
            draw()
            data = data[1:]
        elif data == b"\x1b" or (data[:1] == b"\x1b" and data[1:2] != b"["):
            global last_esc
            if time.time() - last_esc < 1.0 and buf:
                buf = shown = ""
                log("cleared")
                draw()
            last_esc = time.time()
            data = data[1:]
        elif data[:1] == b"\x1b":
            data = data[1:]
        else:
            ch = data[:1].decode(errors="replace")
            if ch.isprintable():
                on_text(ch, False)
            data = data[1:]
    return b""


fd = 0
old = termios.tcgetattr(fd)
tty.setraw(fd)
try:
    log("started", resumed=resumed, session=session)
    if resumed:
        for line in open(transcript):
            conversation.append("❯ " + json.loads(line)["message"].split("\n")[0])
            conversation.append("● Done.")
    slow = flag("slow-start")
    draw()
    if slow is not None:
        end = time.time() + slow
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.05)
            if r:
                log("input-dropped", mode="loading", text=os.read(fd, 65536).decode(errors="replace"))
    mode = "dialog" if resumed and flag("dialog-on-resume") is not None else "input"
    draw()
    if prompt and not resumed:
        submit(prompt)
    turn = flag("turn-on-resume")
    if resumed and turn is not None and mode == "input":
        own_turn(turn)
    while True:
        if late_paste is not None and os.path.exists(os.path.join(ST, "show-paste")):
            text, late_paste = late_paste, None
            add_text(text, True)
        if mode == "dialog" and os.path.exists(os.path.join(ST, "answer")):
            os.remove(os.path.join(ST, "answer"))
            log("dialog-answered", by="owner")
            mode = "input"
            draw()
            if resumed and turn is not None:
                own_turn(turn)
        if working_until is not None and time.time() >= working_until:
            working_until = None
            hooks("Stop", {})
            log("turn-ended")
            if queue:
                submit(queue.pop(0), hooked=True)
            draw()
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            pending = feed(pending + chunk)
finally:
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
