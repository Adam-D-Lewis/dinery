---
title: Agents that start agents
weight: 17
description: Let an agent hand work to other agents, each in a new sandbox, and follow them from its own.
---

# Agents that start agents

At the end of this guide an agent can split its work: it starts other agents, each in a new sandbox of its own, reads what they show, sends them follow-ups and waits for them, all with the `dine` command inside its sandbox.

It is off for every sandbox unless you allow it. Nothing of the parent's (files, terminal, conversation, credentials) is passed on to a child ([agents](concepts/agents.md)).

## Steps

1. Start the parent agent with delegation allowed. In the app, turn on **Allow agents to start other agents** in **New agent**. From the terminal:

   ```sh
   dine new https://github.com/example/app --agent claude --cred claude --allow-delegate "split the test suite across three agents and report which tests fail"
   ```

   `--allow-grandchildren` also lets the children start their own.
2. The agent now has a `dine-delegate` skill and uses the commands below on its own. You can watch the children in the app: each child's footer says "Started by agent ...", linked to the parent.

To change it on a running sandbox (it applies at once, without a restart):

```sh
dine delegate <workspace> children
```

The levels are `off`, `children` and `grandchildren`. The sandbox settings in the app have the same switch.

**What you should see:** the parent's footer says "Can start agents" and lists the sandboxes it started.

## What the agent can run

Inside its sandbox:

```sh
dine new https://github.com/example/app --agent codex "PROMPT"
dine new https://github.com/example/app --machine lab --agent claude "PROMPT"
dine ls
dine show <agent> --lines 80
dine wait <agent> --timeout 600
dine send <agent> "a follow-up prompt"
dine agent <workspace> --agent claude "PROMPT"
```

`dine new` prints the child's id and picks the fleet machine with the most free memory, unless `--machine` names one. `dine ls` lists the sandbox and the children it started, on every machine. `dine show` prints a child's status and the end of its terminal.

`dine wait <agent>` blocks until that agent is idle, needs input or has exited, then prints its state. It exits 0, or 1 when the agent exited with an error or its sandbox failed. With `--timeout N` it gives up after N seconds, prints `still <state>` and exits 124; without it, it waits as long as it takes. To run children in parallel, start them all, then `dine wait` on each one in turn: that is cheaper and more reliable than polling git or `dine show` in a loop.

Nothing else is possible from a sandbox: it cannot remove or stop sandboxes, touch credentials, network rules or settings, or reach anyone else's agents.

## What a child gets

Never more than its parent holds (`delegate::child_policy`, applied where the child is made and again by the control plane's grant ledger):

- Of the machine's default credentials (as a `dine new` with no `--cred` gives), only those its parent holds too (placeholders only). A parent started with `--no-creds` starts children with none. When its GitHub App connection is limited to its own repositories ([connectors.md](connectors.md#github)), its children hold that same limited one. If a signed-in person owns the parent, the child is theirs and gets only their credentials.
- Its parent's network, exactly: a parent limited to `example.com` cannot start a child on the open internet.
- No mounts and no Chrome profiles, and no more CPUs or memory than its parent.
- A child of a sandbox that reads untrusted input (a bare sandbox, or a workflow marked so) reads untrusted input too.
- One delegation level less than its parent: a child of a `children` sandbox cannot start agents.

Anything more takes the owner: they start the agent themselves, or approve the orchestrator's `dine ask --new` card.

## Limits

- **Depth:** at most two levels below the sandbox you started.
- **Width:** at most 4 running children per sandbox. Remove finished ones to start more.
- A workflow whose definition does not allow delegation stays off, whatever the level.
- The person who owns the sandbox is checked on every request that starts, stops or changes anything: once they are a viewer, or removed, it does nothing more.

## The orchestrator

Your orchestrator ([design](design/orchestrator.md)) is a sandbox started from the chat, not with these steps. Its agent uses the same `dine` command with a wider reach: `dine ls` and `dine show` cover every sandbox of its owner on every machine except those that read untrusted input (bare sandboxes, workflows marked as reading untrusted input, and their children), which it never lists, reads or types into. `dine send` works on any sandbox it reaches, but is refused while an agent waits for input, and into a sandbox it did not start that holds any credential beyond a model sign-in, or a Chrome profile or host folder: that takes your approval of a `dine ask --send` card naming what the sandbox holds. It may also `dine pause`, `dine stop`, `dine start`, `dine kill` and `dine interrupt` them, up to 16 agents of its own running at once. It talks to you with `dine say`, and asks for what it may not do (delete a sandbox, grant a credential, start an agent with credentials, type into a credentialed agent it did not start, answer an agent's question) with `dine ask`, which shows a card with Approve and Decline in the chat. It never reaches another person's sandboxes or another orchestrator.

## Related

- [Agents](concepts/agents.md)
- [Bare agents](bare.md): agents that may never delegate.
- [Workflows](workflows.md)
