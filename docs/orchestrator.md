---
title: The chat
weight: 4
description: Talk to one agent that runs your other agents for you; anything risky waits for your tap.
---

# The chat

At the end of this guide you talk to one agent, your orchestrator, in a plain chat, and it starts, watches and reports on your other agents for you.

## Steps

1. Open the app. It opens on the chat (also at `/chat`, and **Chat** in the sidebar).
2. The first time, pick the agent that runs it (Claude Code by default) and the account it signs in with (each stored account of that agent is listed, with its tags; or none, to sign in inside its terminal), then tap **Start orchestrator**. It runs in a small sandbox of its own on your control plane, holding only that account. The chat's head shows the account; change it there.
3. Ask it something: "status?", or "start an agent on https://github.com/example/app to fix the failing login test, push to a branch, not main".

**What you should see:** its answers in the chat, with links to each agent it names (tap one to open that agent), and while it works, a line saying what it is doing.

## The text box

- **Enter** sends, **Shift+Enter** starts a new line. On a phone, Enter starts a new line and the arrow button sends.
- The box grows to five lines, then scrolls. An empty box suggests a question; **Tab** takes it.
- **@** names one of your agents in the sentence; **/** at the start, or **+**, offers the actions: attach files, ask for status, stop its turn, open Agents, New agent.
- Files: pick them with **+**, drop them anywhere on the page, or paste them. A long pasted text goes in as a file. They land in the orchestrator's sandbox and the message lists their paths.
- While it works, the empty box's button is **Stop** (Esc in its terminal). You can still send: your message waits until its turn ends.
- The microphone, in the empty box's button, types what you say.

## What it does on its own, and what it asks

It starts agents with your default credentials, sends them follow-ups, reads their screens, and pauses, stops or starts your sandboxes. When an agent finishes, waits for input or stalls, dine tells it, and it tells you.

It asks first, with a card in the chat, for anything risky: deleting a sandbox, giving a sandbox a credential, starting an agent with more than your default credentials, or answering an agent's question or permission prompt. The card says exactly what **Approve** does; your app then does it with your own rights. Typing "yes" is not an approval.

It sees only your own sandboxes, never another person's, and holds no credential of its own. How it works: [design](design/orchestrator.md).

## Related

- [Agents that start agents](delegation.md)
- [Security model](security-model.md)
