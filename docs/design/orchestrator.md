# The orchestrator: one chat that runs your agents

Status: being built in slices (see [Slices](#slices)). This note records the decisions.

## Goal

The owner talks to one chat. Behind it, an agent of their choosing (Claude Code, Codex, Pi, any preset) runs their other agents for them: it picks a machine with room, writes a good prompt, starts agents and gives the owner their links, watches them, reads their screens, unblocks them or says what it needs, reviews what they did and answers "status?" across all running work. Anything that deletes work, hands out a credential, answers another agent's question or spends money waits for the owner's tap in the chat.

## What it is

An ordinary dine sandbox with one flag, `orchestrator`, and one agent in it.

- **Any harness.** The owner picks the preset when it is first started (Claude Code by default). It drives dine only with the `dine` command inside its sandbox, the same channel [delegation](../delegation.md) uses (`SandboxRequest` over the sandbox's uplink, answered by `dined`, never a key or token in the sandbox). Shell commands are the one tool every coding agent has, so nothing depends on one harness.
- **Taught by a skill.** `dine-orchestrate` (`crates/dine-guest/src/orchestrate-guide.md`) is written into `.claude/skills`, `.codex/skills` and `.agents/skills` like the other guides. Its first prompt tells it to read that file, so a harness that has no skills still gets it.
- **No credentials.** It starts with its model sign-in only (`new` with `credentials: []`, `sign_in: true`). Its one other power is the set of `dine` requests below, checked by `dined` on every request. Nothing it sends can widen them: there is no request that changes its own policy, and a proposal that names its own sandbox is refused.
- **One per owner.** The owner is the signed-in person (`User { email }`), or, on a fleet without people, the fleet's owner (sandboxes with no `owner`). `chat_start` refuses a second one.
- **On the control plane.** The machine that already holds the fleet's state and is meant to be always on. The chat's record lives in that machine's `dined`, beside the sandbox. Its size is 1 CPU and 2 GiB.
- **Always available, resumable.** It is never paused for being idle. Sending it a message starts its sandbox if it was stopped or paused for memory; its harness resumes its own conversation, as every preset does after a restart.

## What it may do, and what needs a yes

What it does on its own (checked in `crate::delegate`, refused otherwise):

| `dine` inside it | What | Reach |
| --- | --- | --- |
| `dine ls` | every sandbox of its owner on every machine: state, agents, status and since when, the screen's last line, stalls, unpushed work, pause, CPU, work left running | its owner's sandboxes |
| `dine show AGENT` | an agent's status and the end of its screen | its owner's |
| `dine new`, `dine agent` | start an agent, with the machine's default credentials only, never on a Fly Sprite; at most 16 of its own running | any machine of the fleet |
| `dine send AGENT` | a follow-up, typed in when the agent is idle | its owner's, not while the agent waits for an answer |
| `dine pause`, `dine stop`, `dine start`, `dine kill`, `dine interrupt` | pause or stop a sandbox, start it again, stop one agent, press Esc | its owner's |
| `dine say` | a message in the chat | its own chat |
| `dine ask` | a proposal in the chat, for the owner to approve or decline | its own chat |

What needs the owner's tap (`dine ask`): deleting a sandbox, giving a sandbox a credential it does not hold, starting an agent with any credential beyond the defaults, and typing an answer into an agent that waits for input (a permission prompt, a question). Fly Sprites are refused outright for agents already (`lifecycle.rs`), so spending money on them cannot happen even with a yes from this channel; a cloud credential only arrives through a proposal.

**How a yes works.** A proposal is a typed request (`Remove`, `Grant`, `New`, `Answer`), never free text. The chat shows it from its fields in fixed words ("Delete sandbox k3x9ab2q (app) and everything in it"), with the orchestrator's reason below, marked as its words. **Approve** is the owner's own app sending the ordinary request (`remove`, `update_policy` signed by the device, `new` signed, `send_message`) with the owner's own rights, exactly as if they had tapped it elsewhere in the app. Then the app records the outcome in the chat and the orchestrator is told. So the orchestrator never holds the power it asks for, a proposal approves at most once (`chat_decide` claims it first), and every grant still goes through the grant ledger with a device signature. A typed "yes" in the chat is just text: the skill says so, and nothing in `dined` acts on it.

What dine cannot enforce: what the agents it starts do with the credentials they get (pushing to a repository's `main`, for one). The skill tells it to name the repositories and branches the owner allowed in every prompt, and agents get only the default credentials unless the owner approves more. The owner keeps that risk small with narrow default credentials ([credentials](../concepts/credentials.md)).

## How it knows what an agent is doing

Status alone misleads: an idle agent may be waiting on a build it started in the background; an agent that "needs input" may have sat at a login screen for a week. `dine ls` for the orchestrator carries, per agent, its status and since when (`since`), the screen's last line (`activity`), `stalled_since` and why, `unpushed` work, and per sandbox its pause, its latest CPU reading (`vitals`) and the work its agents left running (`left`, from `dine-guest health`). The skill's rules: "unused" means idle or waiting for days with no CPU, no left-over work, and a screen that shows no progress (a login prompt counts as stuck); idle with CPU or left-over work is busy; read the screen (`dine show`) before calling anything stuck.

## The chat

A full page in the web app at `/chat`: messages as bubbles, the owner's on the right, the orchestrator's on the left rendered as Markdown (the app's own sanitising renderer), links to agents (`/a/<machine>/<agent>`) opening the agent's page, a text box at the bottom, nothing else by default. A small link reaches the agents list and the rest of the app. No terminal is ever shown in it. The iPhone app runs this same web app, so the chat is there too.

- **Messages.** `chat_send` stores the owner's message and queues it for the orchestrator (`send_message`, delivered when it is ready). The orchestrator answers with `dine say`, as many times as it likes in one turn. For Claude Code, Codex and Pi, dine also reads the turn's final answer from the harness's own record (`agent_answer`) and posts it when the turn ended without any `dine say`, so an answer is never lost.
- **Streaming.** `chat_get { after, wait_ms }` is a long poll: it answers at once when something newer than `after` exists, else waits up to 25 s. Each `dine say` therefore shows within a moment, and while the orchestrator works the page shows its live activity line ("Running dine ls") as a typing indicator. Token by token streaming is not possible across harnesses (dine sees a turn's text only when the harness writes it), so the stream is per message plus live activity.
- **Front door.** Once complete, the app opens on the chat; the agents list stays one tap away.

## The watch loop

Every 20 s the control plane lists the owner's sandboxes on every machine and compares with the last look (`crate::orchestrate::events`, pure and tested): an agent finished a turn (working then idle, or idle since a later time), started waiting for input, stalled, exited, or its sandbox failed. Agents that appeared since the last look are recorded, not told. New events are batched into one message for the orchestrator ("dine: k3x9ab2q (app) finished its turn; ..."), queued like any message, at most one waiting at a time, so a busy fleet costs it one turn per batch, not one per event. The first look after `dined` starts only records. The orchestrator decides what to tell the owner.

## Security

Threat model: a prompt-injected agent, page or repository (anything the orchestrator reads) tries to make it delete work, grant credentials or approve a prompt.

- Everything destructive, granting or answering is a proposal, and only the owner's app acts on one (above). A proposal is shown from its fields, not from text the orchestrator wrote.
- Its reach is its owner's sandboxes (what the person who started it sees, `profile::owns`), checked on the machine each sandbox runs on, from that machine's own record. It never reaches another orchestrator, and never stops or pauses its own sandbox. It cannot reach another person's agents, change any policy, mount anything, touch credentials or settings. A machine too old to know the `orchestrator` flag gives it no more than any delegating sandbox.
- Messaging an agent, or adding one to a sandbox, lets the orchestrator use what that sandbox already holds. That is the point of it, and it is limited to its owner's own sandboxes; holding more needs a `grant` proposal.
- Links in its messages open in the app only when they are an agent's page (`/a/<machine>/<agent>`); it cannot send the owner to another screen of the app filled in by it.
- `send` to an agent that waits for input is refused, and a message it queued earlier is not typed in while the target waits for input, so it cannot answer a permission prompt by timing.
- It holds no credential but its model sign-in.

The independent security review's findings and what was done about each: [Review](#review).

## Review

To be filled in after the review.

## Slices

1. This note.
2. Chat store and requests (`chat_start`, `chat_get`, `chat_send`), the `orchestrator` sandbox, `dine say`.
3. Its reach and its controls: `dine ls/show/send/pause/stop/start/kill/interrupt` for the owner's sandboxes; the needs-input rule.
4. Proposals: `dine ask`, `chat_decide`, `chat_outcome`.
5. The chat page in the web app, with streaming and proposal cards.
6. The watch loop and the answer fallback.
7. The chat as the front door.
