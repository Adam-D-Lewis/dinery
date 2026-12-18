---
title: The chat
weight: 4
description: Talk to one agent that runs your other agents for you; anything risky waits for your tap.
---

# The chat

At the end of this guide you talk to one agent, your orchestrator, in a plain chat, and it starts, watches and reports on your other agents for you.

## Steps

1. Open the app. It opens on the chat (also at `/chat`, and **Chat** in the sidebar).
2. The first time, pick the agent that runs it (Claude Code by default) and tap **Start**. It runs in a small sandbox of its own on your control plane, with only its model sign-in.
3. Ask it something: "status?", or "start an agent on https://github.com/example/app to fix the failing login test, push to a branch, not main".

**What you should see:** its answers in the chat, with links to each agent it names (tap one to open that agent), and while it works, a line saying what it is doing.

## What it does on its own, and what it asks

It starts agents with your default credentials, sends them follow-ups, reads their screens, and pauses, stops or starts your sandboxes. When an agent finishes, waits for input or stalls, dine tells it, and it tells you.

It asks first, with a card in the chat, for anything risky: deleting a sandbox, giving a sandbox a credential, starting an agent with more than your default credentials, or answering an agent's question or permission prompt. The card says exactly what **Approve** does; your app then does it with your own rights. Typing "yes" is not an approval.

It sees only your own sandboxes, never another person's, and holds no credential of its own. How it works: [design](design/orchestrator.md).

## Related

- [Agents that start agents](delegation.md)
- [Security model](security-model.md)
