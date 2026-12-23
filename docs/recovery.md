---
title: Recovery
weight: 4
description: What survives each kind of crash, checkpoints, the watchdog, and how to get an agent's work back.
---

# Recovery and checkpoints

No crash loses an agent's work. This is what keeps it, and how each crash is survived.

## Where the work lives

- **Files and conversations** are on the sandbox's disk: `/workspace` (the projects) and `/home/dine` (the harnesses' session files, such as `~/.claude/projects/*/<session>.jsonl`) are on the root overlay, whose upper layer is the sandbox's disk image on the host. Nothing of either is on a tmpfs or only in VM memory (`/dev/shm` is the only tmpfs). A VM that is killed, or a host that reboots, keeps them.
- **Checkpoints** (`crates/dine/src/checkpoint.rs`) save each project's working tree, committed or not, untracked files included and ignored files left out, as a commit on `refs/dine/checkpoints/<unix ms>` whose parent is HEAD. HEAD, the index and the files are untouched. `git push` sends branches and tags, never `refs/dine/*`, so a checkpoint never reaches a remote. Each sandbox keeps the newest 100.
- **The host's copy.** After each new checkpoint, `dined` copies it out as a git bundle (only what is new since the last one) into a bare repository per project under `<data>/checkpoints/<workspace>/`, with the agents' session files (`home.tar.gz`). Objects from the guest are checked (`transfer.fsckObjects`), and a bundle must carry exactly the one checkpoint taken. The host copy of one sandbox is kept within a quota (8 GiB): past it the oldest checkpoints go (each project keeps its newest 10) and what nothing points to is pruned, and a checkpoint that still does not fit, or would take the disk under its floor, is not taken. So a sandbox whose disk is gone can still be rebuilt, and its files downloaded.
- **A guest cannot hang them.** The save runs none of the project's own git commands (fsmonitor, hooks and every filter driver are switched off for it), and each guest step (save, bundle, session files) is stopped after five minutes. The five-minute checkpoint pass runs each sandbox on its own, so one that hangs holds up no other, nor the idle and memory pauses. Every command `dined` runs in a guest has a deadline (30 minutes at most).

Checkpoints are taken at the end of every turn (an agent going from working to idle, needing input, or exiting), every five minutes, before an automatic restart, before a restore and before a download. A sandbox removed on purpose takes its host copy with it.

## What happens on each crash

| Crash | What dinery does |
|---|---|
| The harness dies (killed, out of memory, a crash) | Its exit with a non-zero code is seen at once. dinery saves a checkpoint, ends the dead session (`dine-guest session end`), starts the harness again on the same conversation and, once it waits for input, shows it **Cut short** with what happened ("exited unexpectedly (exit code 137 ...)"), for its owner to ask it to continue. |
| The VM is killed or runs out of memory | `poll_ports` sees the VM is down. dinery boots it again on its own disk and resumes each agent; one that was mid-turn is shown cut short. |
| `dined` is killed, restarted or deployed | Sandboxes run in units of their own (see [sandbox-units.md](notes/sandbox-units.md)) and keep running; agents never notice. A creation cut short is finished by the next `dined`. |
| The sandbox's disk is lost | dinery builds it again: a VM from the base with its secrets, each project from its newest host checkpoint (branch at the checkpoint's parent, the checkpoint's files on top as uncommitted changes, `origin` set again), and the session files. The agents resume their conversations and are shown cut short with how old the checkpoint is. |
| A host reboot | The VMs boot again when `dined` starts and the agents resume, as above. |
| The harness's terminal session vanishes without an exit (its server killed, say by the OOM killer) | The watchdog sees no session answer on two passes in a row. dinery ends whatever the session left running (`dine-guest session reap`), starts the harness again on its conversation and shows it cut short: its session ended without an exit code. |
| The harness stalls: it reports working, but makes no progress for the stall window (3 minutes; Settings > Machines). Progress is its screen changing beyond its spinner glyph and elapsed timer (a token counter that moves, a new tool line), or the tool it runs using 1% of a CPU or writing anything | The agent shows **Stalled** with why (`no progress for 12 minutes; tool \`sleep 600\` running`), and its owner's bell rings. dinery types nothing into it and stops nothing: its owner may **Interrupt** it (the app, or `dine interrupt AGENT`), which sends Esc to its terminal. |
| The guest kernel kills a process for want of memory | The agent page shows what was killed, with **Give it more memory** (the Resize panel). Under the machine's auto-grow ceiling (Settings > Machines), dinery doubles the sandbox's memory first, when that applies live. A working agent is not typed into; one whose harness was the victim (exit 137) is started again and shown cut short, killed for running out of memory, and how much memory it has now. |

Automatic restarts back off (1 s, 10 s, 60 s) and stop after three within 30 minutes. The agent or sandbox then needs someone: the agent's note (or the sandbox's failure) says why, and the app shows **Recover**. Agents run as a plain command line have no session to resume and are not restarted automatically; Recover starts them again.

After three, or when dinery cannot start the agent again, the agent reads **Needs you**: its note says why (the last reason, such as "exit code 137: killed, often for want of memory" or "no progress for 10 minutes"), and the bell of whoever started it rings with the same reason.

## The watchdog

`dined` checks every running sandbox every 15 seconds (`daemon/watchdog.rs`; the judgements are in `watchdog.rs`):

- its VM runs (otherwise it is handled as a VM that went down), and its status, port and branch monitors run (otherwise they are started again);
- every agent that has not exited has a terminal session that answers, and a working one makes progress. `dine-guest health` reports, per session, whether its server answers, the program's pid or exit code, how long since it last printed anything or a hook reported, and the CPU time of every process in its session; and, for the sandbox, the OOM kills in the guest kernel's log (`/dev/kmsg`), counted per boot so none is told twice;
- an exit the status monitor missed is recorded;
- every 20 passes, the sandbox runs with the secret rules dinery generates now (see below);
- tunnel slots are left.

The host's usage page shows when it last looked, what it did since `dined` started (agents started again, stalls, OOM kills, repairs) and what is wrong now.

Status is never only what the harness last said: an agent whose session is gone reads **Lost** until it is back, and a stalled one reads **Stalled**, not working.

## When `dined` itself is stuck

A plain OS thread outside `dined`'s runtime (`stuck.rs`) checks it every 2 seconds. It asks the runtime to run a tiny task, and it watches each worker's park count and busy time. `dined` gives up when either check fails for 30 seconds:

- the runtime runs no task, because every worker is blocked;
- one worker is not parked and its numbers stay frozen, because it has spent the whole time inside one task. That is a blocking lock or call, and it is how a deadlock starts before it takes the other workers.

The thread then writes to stderr (the journal) why it gave up, the runtime's task counts, and every thread's state and the kernel function it waits in. It bypasses the log subscriber and Rust's stderr lock, since a blocked thread may hold either. Then `dined` exits with code 70, and the unit's `Restart=on-failure` starts it again.

## The terminal in the app

`dined` refuses to attach to a session that does not answer, with an error that says so, and keeps the full story as the sandbox's failure log (what `dine-guest health` said, and the sandbox's own logs). The terminal counts only output as a healthy stream: a stream that opens and ends at once is a failed try. After eight failed tries in a row (backing off to 10 s) it stops and shows the error, **Retry** and **Show full log**; it tries again by itself when the agent's status changes (dinery started it again).

## In the app

- **Recover** on a failed sandbox, or on an agent that crashed: starts it again with its files and conversation, after clearing the crash count. A VM that will not boot is never replaced; its files stay downloadable.
- **Restore checkpoint** lists every checkpoint, newest first. Restoring saves how the project is now as a checkpoint first, then puts the files back; HEAD stays, and the changes show as uncommitted.
- **Download files** gives every project's files as of its newest checkpoint, as one `.tar.gz`, also while the sandbox is down. Nothing is unpacked on the host: git's tar of each project goes straight into the compressed file, which stops at 8 GiB before compression, and the guest's `.gitattributes` (`export-subst`, `export-ignore`) are turned off for it.
- **Show full log** on a failed sandbox shows, and downloads, everything about the failure, so no one needs a shell on the host: the error, the exact command dinery ran (the `systemd-run` around `msb` included), how it ended (exit status or signal), all it printed on stdout and stderr, the journal of the systemd unit it ran in, and the last 200 lines of the sandbox's own `runtime.log` and `kernel.log` (gVisor: `runsc.log`). `dine logs WS` prints the same on the machine. `dined` keeps the last failure's log per sandbox in `failures/` under its data directory. The message on the page is never empty: a command that printed nothing still says how it ended. Secret values are never in it: dinery passes them to msb only in its environment.

The requests are `Recover`, `Checkpoints`, `RestoreCheckpoint`, `FilesArchive` (pieces of the archive, like `ProfileBlob`) and `FailureLog`.

## Why a stopped sandbox could fail to start

msb keeps a sandbox's secrets as it was made with them and, at every boot, reads each one's value from its own environment before it starts the VM, so a secret whose variable `dined` no longer sets fails the boot before the VM writes any log. Renaming one (`CLAUDE_CODE_OAUTH_TOKEN_REST` became `REST_OF_CLAUDE_CODE_OAUTH_TOKEN`, then a fixed-length `DINE_SECRET_<hash>`) broke the next start of every sandbox stopped across the change, while new ones booted. `dined` now gives a stopped sandbox the secret rules it generates now, removing the ones it no longer sets, before every start (`daemon/rules.rs`). That failure also said nothing: `msb start -q` (like `rm -q` and `snapshot rm -q` in msb 0.7.15) prints no error, so dinery runs those without `-q`.

## Unfinished business

dinery never types into an agent's conversation on its own: not into an agent its owner drives, not into one that waits for its owner's decision, not into any. What it notices is a notice: a line in the bar above the agent's terminal, with a button its owner clicks, and the owner's bell. Nothing reaches the agent until that click. On watchdog passes (`daemon/leftover.rs`, judgements in `leftover.rs` and `dine_proto::turn_end`):

- **A turn cut short.** When an agent goes idle or waits for input, dinery reads the end of its screen. An API, auth, rate-limit, server or network error there (Claude Code's `API Error: 401 ...`, Codex's `unexpected status 401`, `stream disconnected`, and the like) means the turn did not finish. So does a restart, crash, stall or disk rebuild that cut its turn off (above). The agent then shows **Cut short** with why (`cut_short` in its info: why, and the words **Ask it to continue** sends), and its owner's bell rings. A turn cut short while `dined` was down is found when it is back. The notice goes once the agent works again.
- **Finished work on no remote.** Every minute, while no agent of the sandbox works, `dine-guest git unpushed /workspace` lists each project's local branches with commits on no remote branch (a subagent's worktree branch included), linked worktrees on a detached HEAD with such commits, and uncommitted changes. What has been untouched for 10 minutes counts (a branch whose worktree still changes does not). dinery shows it on the agent ("2 finished branches not pushed: tree-lines, gh-filters", `unpushed` in its info) with **Ask it to push**, and rings its owner's bell once per new finding (a new commit is a new finding). A project with no remote is left out.
- **An OOM kill** of a command shows on the sandbox's page (above); nothing is typed into its agents.

**Automatic nudges, only by choice.** A workflow's or schedule's owner can turn on "dine may nudge its agents" (`auto_nudge`, off by default; only the owner sets it). Only then, and only in that workflow's or schedule's runs, does dinery type these itself: "Continue from where you stopped" after a cut-short turn (after 30 s, 2 and 5 minutes; 5, 15 and 30 for rate limits; at most three in a row within an hour, then the agent reads **Needs you**), the resume notes, the OOM note to working agents, and the request to integrate and push finished work, with the owner's bell 30 minutes later if it is still there. An agent someone started by hand is never nudged.

## Messages for agents

`dine send AGENT "message"` (and the app, a notice's button, a schedule's prompt, `dine send` inside a sandbox, and dinery's own notes only under automatic nudges) queues a message in the agent's record on its machine (`daemon/messages.rs`). It is typed in once the agent is ready (idle or waiting for input for a second, its sandbox running, not unseen; one sent with `--now` goes in while it works, stalled too, but never while its program is still starting: after a pause or a restart it waits until the program waits for input), one at a time: the next waits until the agent took the last one or five minutes passed.

What counts as taken: the agent submitting that text, proven, for every agent dine ships. Its session (dine-guest) tells dined the hash of each prompt the program submitted, with the typings that came before it, so a message is read only when the agent submitted its text after it was typed in. Until then it is typed in again, once the agent has been idle five seconds and as long since the last try, up to five tries (then it stays unread and the next one may go), and the next message waits behind it. The typing is recorded before its first key goes in, and the session keeps what the program submitted in the agent's home, across its own restarts and a sandbox stop, so a dined that dies mid-typing neither loses nor repeats the message.

Where each proof comes from, each checked live on the pinned version:

| Agent | Proof | Typed while it works |
|---|---|---|
| Claude Code | UserPromptSubmit hook (`hook claude-prompt`), in /etc | yes (its hook fires as it queues it) |
| Codex | UserPromptSubmit hook in /etc/codex/config.toml, managed, so no hook review; that file also turns off its update check and trusts the sandbox's folders, whose dialogs took the first message | yes |
| opencode | its plugin's `chat.message` (`~/.config/opencode/plugin/dine.js`) | yes |
| Pi | dine's extension, on `message_start` of a user message | yes |
| Gemini CLI | BeforeAgent hook (`hook gemini-prompt`: the prompt as typed, from its logs.json, as the hook's own has `@file` expanded) | no: it joins queued prompts |
| Qwen Code | UserPromptSubmit hook, its `submitted_prompt`; pasted in parts of at most 9 lines and 900 characters, as it folds a longer paste | no: queued prompts reach no hook |
| Kimi Code | UserPromptSubmit hook, its prompt parts | yes |
| Antigravity | PreInvocation hook, its `lastUserInput` on the first model call of a turn (it has no submit hook) | no: it joins queued prompts |
| Cursor | beforeSubmitPrompt hook; typed only into its empty input box, as a failed turn puts its prompt back there | yes |
| Copilot | userPromptSubmitted hook (`~/.copilot/hooks/dine.json`) | no: it joins queued prompts |
| aider | no hook: what it appends to `.aider.chat.history.md` (`#### ` lines) before its model call | yes |
| Amp | no hook dine could check: what it appends to `~/.local/share/amp/history.jsonl` for its folder; it skips a repeat, so a message the same as the one before is typed in once | yes |

An agent marked "no" is typed into only while idle, so each message is its own prompt. Each hook reports under its agent's name, so another agent run in the session as a tool (whose own hook dine also wrote) never stands for it. A program started by a dine from before these proofs has none of their hooks loaded, so its messages keep the turn rule until it next starts. aider and Amp read a file several agents of one folder share: there, a second agent of the same program in the same folder keeps the turn rule. Gemini CLI, Qwen Code, Kimi Code, Antigravity and Cursor keep their hooks in files dine writes only when missing (`settings.json` and the like, which their owners may change): a sandbox made before these hooks has none, so for those agents a message waits for its proof only once the agent's hook has reported a prompt; until then the turn rule below applies. A command to the program itself (a message that starts with `/` or `!`) reaches no hook: it is typed in once and read only if a turn starts after it (aider records those too). For Claude Code, dine types only when its screen shows its empty input box and presses Enter only once the text shows there; what a typing left in that box without its Enter is cleared (Esc twice) before the next, and anyone else's draft is left alone. For the other agents, a message typed in again whose text still shows at the bottom of the screen gets Enter alone (its paste went in and only the Enter was lost, as while a program still starts), never its text twice. Dialogs that took the first message on a start are kept away: Gemini CLI's sign-in choice (`security.auth.selectedType`), Cursor's folder trust (`--trust`), Copilot's folder trust (`COPILOT_ALLOW_ALL`), Amp's welcome tour, Codex's hook review, and opencode's install of its plugin package before it shows anything. A session from an older dine-guest (until its program next starts) has no proofs: the turn rule applies.

An agent whose hooks report its status (Claude Code, Pi, Gemini CLI, Antigravity, Cursor, Copilot, Qwen Code, Kimi) is working only when a hook says so: after a start, before its first hook, its output says only starting, then idle, so a program drawing itself again (or echoing what is typed into it) is no turn and reads no message. Agents with no such hooks (Codex, OpenCode, Aider, Amp) have only their output to go by. What a typing left in Claude Code's input box without its Enter (dined stopped mid-typing, or the paste showed too late) is cleared (Esc twice) before the message goes in again; any other draft there is left alone, and messages wait until the box is empty. While the agent waits on a question, a message not taken holds back nothing, as the owner's next message may be its answer; one sent with `--now` is never held back by it. What the program submitted is kept in the agent's home, so it is still told after a stop that dined did not see coming. It survives `dined` restarts. `dine send` prints queued, delivered and read; `dine messages AGENT` lists them. Up to 50 wait per agent; the last 20 delivered are kept.

## The rule every agent gets

The agent profile's instructions (`.claude/CLAUDE.md` and `.codex/AGENTS.md`, set with `dine profile put` on the control plane) carry:

> Never end your turn while a background subagent or task you started is still running, or while finished work (commits on any branch or worktree, or uncommitted changes) is not integrated and pushed. Wait for every background subagent to finish, merge its work into the branch you ship, run the tests, push, and only then stop. If an API or tool error stops you, retry or say what failed; never stop silently.

## Tests

`crates/dine/tests/checkpoint.rs` runs the guest scripts and the host store against real git. `crates/dine/tests/recovery.rs` drives a real `dined` against the stand-in `msb` (`tests/fake-msb.sh`), whose sessions can crash and whose VMs can be killed or lose their disk: the harness killed mid-turn, the VM killed, the sandbox out of memory, `dined` killed, the disk lost, an agent that keeps crashing, a restore, and a download while the sandbox is down; and for the watchdog: a session that vanishes, a stall, a quiet but busy agent left alone, an OOM kill of the harness (with auto-grow) and of a command, the bell past the restart limit, and an attach to a vanished session. `crates/dine/tests/finish_work.rs` covers an agent waiting for its owner's answer while a finished worktree branch sits unpushed (shown, the owner told once, nothing typed until the owner asks), one stopped by a 401 (also while `dined` is down: shown cut short, nothing typed), and one that finished; `crates/dine/tests/messages.rs` the message queue across a `dined` restart; `crates/dine-guest/tests/unpushed.rs` the scan against real git. `crates/dine-guest/tests/health.rs` runs `dine-guest health` and `session reap` against real sessions; `crates/dine/tests/watchdog.rs` tests the judgements. In each, the files and the conversation survive, and dinery types nothing into the agent: it waits, shown cut short, for its owner.

The chaos suite ([robustness.md](notes/robustness.md)) injects these crashes at other moments too (`dined` down while the VM dies, `dined` killed during the recovery itself, a full disk) and checks the same invariants on real VMs.
