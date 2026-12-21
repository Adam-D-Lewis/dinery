# The orchestrator: one chat that runs your agents

Status: built (see [Slices](#slices)); reviewed (see [Review](#review)). This note records the decisions.

## Goal

The owner talks to one chat. Behind it, an agent of their choosing (Claude Code, Codex, Pi, any preset) runs their other agents for them: it picks a machine with room, writes a good prompt, starts agents and gives the owner their links, watches them, reads their screens, unblocks them or says what it needs, reviews what they did and answers "status?" across all running work. Anything that deletes work, hands out a credential, answers another agent's question or spends money waits for the owner's tap in the chat.

## What it is

An ordinary dine sandbox with one flag, `orchestrator`, and one agent in it.

- **Any harness.** The owner picks the preset when it is first started (Claude Code by default). It drives dine only with the `dine` command inside its sandbox, the same channel [delegation](../delegation.md) uses (`SandboxRequest` over the sandbox's uplink, answered by `dined`, never a key or token in the sandbox). Shell commands are the one tool every coding agent has, so nothing depends on one harness.
- **Taught by a skill.** `dine-orchestrate` (`crates/dine-guest/src/orchestrate-guide.md`) is written into `.claude/skills`, `.codex/skills` and `.agents/skills` like the other guides. Its first prompt tells it to read that file, so a harness that has no skills still gets it.
- **No credentials but the account picked.** It holds exactly the model sign-in the owner picks at setup (`chat_start` with `credential`, which must be a stored sign-in of the agent it runs), and nothing else; none picked, it holds nothing and signs in inside its terminal. dine never picks an account for the owner. The chat's head shows the account and changes it (the app sends `update_policy` revoke and grant, signed by the device, with the owner's rights; the sandbox restarts and its harness resumes). Its one other power is the set of `dine` requests below, checked by `dined` on every request. Nothing it sends can widen them: there is no request that changes its own policy, and a proposal that names its own sandbox is refused.
- **One per owner.** The owner is the signed-in person (`User { email }`), or, on a fleet without people, the fleet's owner (sandboxes with no `owner`). `chat_start` refuses a second one.
- **On the control plane.** The machine that already holds the fleet's state and is meant to be always on. The chat's record lives in that machine's `dined`, beside the sandbox. Its size is 1 CPU and 2 GiB.
- **Always available, resumable.** It is never paused for being idle. Sending it a message starts its sandbox if it was stopped or paused for memory; its harness resumes its own conversation, as every preset does after a restart.

## What it may do, and what needs a yes

What it does on its own (checked in `crate::delegate`, refused otherwise):

| `dine` inside it | What | Reach |
| --- | --- | --- |
| `dine ls` | every sandbox of its owner on every machine but untrusted ones (below): state, agents, status and since when, the screen's last line, stalls, unpushed work, pause, CPU, work left running | its owner's sandboxes |
| `dine show AGENT` | an agent's status and the end of its screen | its owner's |
| `dine new`, `dine agent` | start an agent holding no more than the orchestrator itself (of the defaults, at most its model sign-in; its network), never on a Fly Sprite; at most 16 of its own running | any machine of the fleet |
| `dine send AGENT` | a follow-up, typed in when the agent is idle | its owner's, not while the agent waits for an answer, and not into a sandbox it did not start that holds more than a model sign-in |
| `dine pause`, `dine stop`, `dine start`, `dine kill`, `dine interrupt` | pause or stop a sandbox, start it again, stop one agent, press Esc | its owner's |
| `dine say` | a message in the chat | its own chat |
| `dine ask` | a proposal in the chat, for the owner to approve or decline | its own chat |

What needs the owner's tap (`dine ask`): typing into an agent it did not start whose sandbox holds any credential beyond a model sign-in, or a Chrome profile or host folder (`--send`; the card lists what the sandbox holds, as dine reads it, and approving queues the text for when the agent is idle), deleting a sandbox, giving a sandbox a credential it does not hold, starting an agent with any credential beyond the defaults, and typing an answer into an agent that waits for input (a permission prompt, a question). Fly Sprites are refused outright for agents already (`lifecycle.rs`), so spending money on them cannot happen even with a yes from this channel; a cloud credential only arrives through a proposal.

**How a yes works.** A proposal is a typed request (`Remove`, `Grant`, `New`, `Answer`, `Send`), never free text. The chat shows it from its fields in fixed words ("Delete sandbox k3x9ab2q (app) and everything in it"), with the orchestrator's reason below, marked as its words. **Approve** is the owner's own app sending the ordinary request (`remove`, `update_policy` signed by the device, `new` signed, `send_message`) with the owner's own rights, exactly as if they had tapped it elsewhere in the app. Then the app records the outcome in the chat and the orchestrator is told. So the orchestrator never holds the power it asks for, a proposal approves at most once (`chat_decide` claims it first), and every grant still goes through the grant ledger with a device signature. A typed "yes" in the chat is just text: the skill says so, and nothing in `dined` acts on it.

What dine cannot enforce: what the agents it starts do with the credentials they get (pushing to a repository's `main`, for one). The skill tells it to name the repositories and branches the owner allowed in every prompt, and agents get only the default credentials unless the owner approves more. The owner keeps that risk small with narrow default credentials ([credentials](../concepts/credentials.md)).

## How it knows what an agent is doing

Status alone misleads: an idle agent may be waiting on a build it started in the background; an agent that "needs input" may have sat at a login screen for a week. `dine ls` for the orchestrator carries, per agent, its status and since when (`since`), the screen's last line (`activity`), `stalled_since` and why, `unpushed` work, and per sandbox its pause, its latest CPU reading (`vitals`) and the work its agents left running (`left`, from `dine-guest health`). The skill's rules: "unused" means idle or waiting for days with no CPU, no left-over work, and a screen that shows no progress (a login prompt counts as stuck); idle with CPU or left-over work is busy; read the screen (`dine show`) before calling anything stuck.

## The chat

A page of the app at `/chat`, inside the same shell as Agents and Workflows: the sidebar (Chat first under Core), the same header (search, New agent, theme, notifications) and the same components. Messages as bubbles, the owner's on the right, the orchestrator's on the left rendered as Markdown (the app's own sanitising renderer), links to agents (`/a/<machine>/<agent>`) opening the agent's page, and a text box at the bottom. No terminal is ever shown in it. The iPhone app runs this same web app, so the chat is there too.

- **Messages.** `chat_send` stores the owner's message and queues it for the orchestrator (`send_message`, delivered when it is ready). The orchestrator answers with `dine say`, as many times as it likes in one turn. For Claude Code, Codex and Pi, dine also reads the turn's final answer from the harness's own record (`agent_answer`) and posts it when the turn ended without any `dine say`, so an answer is never lost.
- **Streaming.** `chat_get { after, wait_ms }` is a long poll: it answers at once when something newer than `after` exists, else waits up to 25 s. Each `dine say` therefore shows within a moment, and while the orchestrator works the page shows its live activity line ("Running dine ls") as a typing indicator. Token by token streaming is not possible across harnesses (dine sees a turn's text only when the harness writes it), so the stream is per message plus live activity.
- **The text box.** Built to the practices of "the life of a composer" (composer.pablostanley.com), with the app's own pieces (the dictation box, file chips, the dropdown's rows): one line that grows upward to five, then scrolls; one button that is the microphone while the box is empty, Send once something is in it and Stop while the orchestrator works; Enter sends, Shift+Enter (and a phone's Enter) makes a new line, and Enter that confirms an input method's word never sends; + and "/" offer the same actions, "@" names an agent inside the sentence; files go in as chips inside the box (no x until a file is up), a pasted wall of text becomes one and a file dropped anywhere on the page joins them; they are written into the orchestrator's sandbox (`file_upload`, `file_place`) and the message lists their paths. An empty chat shows a welcome with the box in the middle of the page; the first message slides it to the foot. The logic is in `web/src/chat-compose.ts`, tested; the e2e is `web/tests/chat.mjs`.
- **The messages.** The owner's in bubbles with their files as chips; the orchestrator's on the page with Copy, an agent it links keeping its words, with the agent's card under that paragraph or list item (logo tile, title over its last activity, state, as the agents table has them), never inside the sentence; one reading column (768px), centred over the text box, at the app's body size and Markdown style; a time over the first message and after each pause; what arrives while the page is open rises in once. A message the machine refused stays, marked, with Retry; one that never reached it (the control plane restarting) stays, says so, and goes by itself when the machine answers again. The chat says nothing about a restart for its first 20 s, then shows the orchestrator as Reconnecting in its head, never the raw error. The messages scroll in their own pane under the head, which stays; reading further up stops the following, and a button back down counts what arrived meanwhile.
- **The head.** The page's own bar, as an agent's page names its agent (one compact row, no separate page title): the harness's logo tile, the orchestrator's title (a link to its terminal) and state mark, and under them its harness, its model and the account it signs in with (the app's dropdowns, switched in place).
- **The layout check.** `web/tests/chat-layout.mjs`, in CI (`chat-layout`): every state of the chat on a desktop (1440) and a phone (375), light and dark; it fails on clipped or overflowing text, identifiers broken across lines, elements overlapping or touching, text flush in its box, sideways scroll, content within 8px of the window's edge, missing icons and contrast below WCAG AA.
- **Front door.** Once complete, the app opens on the chat; the agents list stays one tap away.

## The watch loop

Every 20 s the control plane lists the owner's sandboxes on every machine and compares with the last look (`crate::orchestrate::events`, pure and tested): an agent finished a turn (working then idle, or idle since a later time), started waiting for input, stalled, exited, or its sandbox failed. Agents that appeared since the last look are recorded, not told. New events are batched into one message for the orchestrator ("dine: k3x9ab2q (app) finished its turn; ..."), queued like any message, at most one waiting at a time, so a busy fleet costs it one turn per batch, not one per event. The first look after `dined` starts only records. The orchestrator decides what to tell the owner.

## Security

Threat model: a prompt-injected agent, page or repository (anything the orchestrator reads) tries to make it delete work, grant credentials or approve a prompt.

- Everything destructive, granting or answering is a proposal, and only the owner's app acts on one (above). A proposal is shown from its fields, not from text the orchestrator wrote.
- Its reach is its owner's sandboxes (what the person who started it sees, `profile::owns`), checked on the machine each sandbox runs on, from that machine's own record. It never reaches another orchestrator, and never stops or pauses its own sandbox. It cannot reach another person's agents, change any policy, mount anything, touch credentials or settings. A machine too old to know the `orchestrator` flag gives it no more than any delegating sandbox.
- **Untrusted sandboxes are out of its reach.** A bare sandbox, a workflow whose definition reads untrusted input (Inbox triage), and every child of one are marked untrusted (`Workspace::untrusted`). What they print may be a stranger's orders, and the orchestrator reaches every other sandbox, so it never lists, reads, types into or proposes anything about them (`sandbox_reaches`, on the machine the sandbox runs on). The owner reads them in the app.
- **Typing into a credentialed sandbox is the owner's.** Messaging an agent lets the orchestrator use what its sandbox holds. Into its own children (which hold no more than it does) it types freely; into any other sandbox that holds a credential beyond a model sign-in, or a Chrome profile or host folder, `dine send` is refused and `dine ask --send` makes a card naming each of them (`delegate::orchestrator_may`). Adding an agent works only in sandboxes it started.
- **What it starts holds no more than it does** (`delegate::child_policy`): of the defaults, only what the orchestrator holds (its model sign-in at most), its network, its size. A child with a credential is a `dine ask --new` card.
- Links in its messages open in the app only when they are an agent's page (`/a/<machine>/<agent>`); it cannot send the owner to another screen of the app filled in by it.
- `send` to an agent that waits for input is refused, and a message it queued earlier is not typed in while the target waits for input, so it cannot answer a permission prompt by timing. This rests on the agent's status, which is exact for presets that report it with hooks and a guess for those that report terminal activity.
- It holds no credential but its model sign-in.

The independent security review's findings and what was done about each: [Review](#review).

## Review

An independent review of the whole change (a separate agent, reading the code against the threat model above) found the following. What was done about each:

| # | Finding | Severity | Done |
| --- | --- | --- | --- |
| 1 | `dine agent SANDBOX --agent "sh -c ..."` ran any command, with the sandbox's credentials, in every sandbox of the owner; a shell agent also answers a sibling's permission prompt through its session socket | high | An orchestrator starts and types into agent presets only (`delegate::may_run`, `may_send`); it adds agents only to sandboxes it started itself (`orchestrator_may`) |
| 2 | A compromised worker could say its sandbox is an orchestrator and reach every sandbox of the fleet | high | Another machine's word that a caller is an orchestrator counts only from the control plane, where orchestrators are made (`delegate::trusted_from`, checked in `from_sandbox`) |
| 3 | A device-started orchestrator reached every person's sandboxes; proposals were not checked against its reach | medium | It reaches the fleet owner's sandboxes only (`owner` none); a viewer's orchestrator reaches nothing; `dine ask` refuses a sandbox it does not reach |
| 4 | It could start or keep awake a Fly Sprite, which bills while awake | medium | On a Sprite it may only stop or pause (`orchestrator_may`) |
| 5 | "Needs input" is a guess for harnesses that report status by terminal activity | medium | Kept, and said here: the rule is best effort for those presets (Codex, opencode, aider, amp), which run with their own approvals off |
| 6 | An answer card did not show what is answered; an approved answer could be held behind an earlier message, and was reported as typed when only queued | medium | `dine ask --answer` needs the agent to wait for input now, and dine puts the agent's screen into the proposal itself (shown as dine's reading); the app sends it only while the agent still waits; a message sent at once is no longer held behind an orchestrator's; the outcome says "sent" |
| 7 | The owner's message could be typed into the orchestrator's own permission prompt | low | Messages and dine's notes to it go in only while it is idle; the chat says when it waits for input |
| 8 | Stopping and starting its children got past the limit of 16 | low | `Start` of its own child counts against the limit |
| 9 | Agents it adds show as started by the owner | low | Not changed: it adds agents only to sandboxes it started, which already show it as their starter |
| 10 | Flooding the chat with `dine say` pushes old items out of the kept 1000 | low | Not changed: waiting proposals are never dropped, and every decision is also told to the orchestrator and kept in the app's actions |
| 11 | Remote images in its Markdown load, names can be alike, the prompt of a new agent was folded away, `https://github.com@evil.example/` read as GitHub | low | Only inline images show (cleaned before anything loads); cards name the machine too; the prompt is shown open; git URLs with a user part are refused |

Known limits that stay: moving the control plane leaves an existing orchestrator on the old machine, and a new one can then be started on the new control plane; a removed orchestrator's chat file stays in the data directory.

## Slices

1. This note.
2. Chat store and requests (`chat_start`, `chat_get`, `chat_send`), the `orchestrator` sandbox, `dine say`.
3. Its reach and its controls: `dine ls/show/send/pause/stop/start/kill/interrupt` for the owner's sandboxes; the needs-input rule.
4. Proposals: `dine ask`, `chat_decide`, `chat_outcome`.
5. The chat page in the web app, with streaming and proposal cards.
6. The watch loop and the answer fallback.
7. The chat as the front door.

All seven are on `main`. Checked end to end on one machine: a real `dined` in LAN-open mode (sandboxes from the test stand-in for msb, with the real `dine-guest` uplink inside), the built web app, headless Chromium. Done there: open `/`, land on the chat, start the orchestrator, send "status?", `dine say` from inside its sandbox, `dine new` on a public repository, `dine stop`, a `dine ask --remove` card approved in the browser, the watch loop's note. The orchestrator's model was not run: the replies were typed through its `dine` command.
