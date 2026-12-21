---
title: Transcripts
weight: 21
description: Read any agent's conversation, also after its sandbox is deleted.
---

# Transcripts

At the end of this guide you read what an agent was asked, what it did and what it reported, after its sandbox is gone.

## Steps

1. Start an agent and let it work. At the end of every turn, dine copies its conversation to the control plane.
2. Delete the sandbox when you are done (`dine rm WS`, or Delete in the app). dine copies the conversation a last time first.
3. Open **Transcripts** in the app's sidebar, or run:

   ```sh
   dine transcript ls
   dine transcript show k3x9ab2q
   ```

**What you should see:** the workspace in the list, marked Deleted, and its conversation: your prompt, the agent's replies, each tool call folded under its turn, and the messages you sent it with `dine send`.

## What is kept

- The harness's own log, scrubbed of secrets: Claude Code's session file and its subagents', Codex's rollouts, Pi's sessions. Other harnesses keep the prompt, the messages and the facts below, not yet their conversation.
- Its facts: name, machine, repositories and branches, the names of the credentials it held (never their values), its agents, the artifacts it published, when it started and when it was deleted.
- One copy per workspace, sealed in the control plane's database like credentials.

## Find and download

- The list searches titles, repositories, machines, prompts, messages and final reports. `dine transcript ls flaky test` does the same.
- On a transcript's page, **Download .md** saves the conversation as Markdown, **Download log** the harness's raw log. On the command line: `dine transcript export WS -o chat.md`, or `--raw` for the log.
- `dine transcript rm WS` (or Delete on its page) deletes a transcript for good. The sandbox, if it still exists, is not touched, and its later turns are not copied again.

## When a delete is refused

`dine rm` deletes nothing when the last copy cannot be stored: the control plane cannot be reached, the sandbox does not answer, or the transcript store is full. It says why. `dine rm --force WS` waits at most 15 seconds for a last copy, then deletes the sandbox anyway; what earlier turn ends stored stays. In the app the agent's menu then offers **Delete without transcript**.

## Secrets

Real credential values never enter a sandbox, so a log holds only placeholders. dine also masks anything that looks like a secret before it stores a log: values of fields named like `password`, `token` or `api_key`, passwords in URLs, and tokens by their look (GitHub, Anthropic, OpenAI, AWS, Slack, Google and more). A secret you typed as plain words, with no name beside it, is not recognised.

## Limits

- One log keeps at most 64 MiB: past that its first 4 MiB and its last 60 MiB, with a line saying how much was left out.
- One transcript keeps at most 256 MiB (a log past that is left out and named on its page); all transcripts together 20 GiB.
- Prompts, messages and final reports are scrubbed too, and kept up to 16 KiB each in the list; the log keeps all of it.
- Only the workspace's owner reads its transcript, as only they see the workspace ([users](users.md)).

## Related

- [Artifacts](artifacts.md)
- [Design notes](design/transcripts.md)
