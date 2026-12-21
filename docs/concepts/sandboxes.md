---
title: Sandboxes
weight: 1
description: "Each agent works inside a small virtual machine of its own, which cannot reach your computer or your network."
---

# Sandboxes

A sandbox is where agents work: a small virtual machine (a microVM) with its own Linux kernel, its own disk and its own network rules. dinery makes one when you start an agent on a repository (`dine new`, or **New agent** in the app), clones the repository into it under `/workspace`, and starts the agent there. The repository is cloned inside the sandbox, so `git` never runs on your machine in a working tree an agent wrote (dinery's own copies of checkpoints are bare repositories it checks: see [recovery](../recovery.md)).

## What a sandbox can and cannot reach

- **The internet: yes**, by default. You can narrow it when you start an agent: `--net dev` (a list of common developer hosts), `--net only --allow <host>` (only the hosts you name) or `--net none`.
- **Your machine and your network: no.** Calls from the sandbox to the host, the router, other computers on your network and the cloud metadata address fail. To let one address in, name it with `--allow 10.0.0.20`.
- **Your files: no.** No folder of your machine is inside the sandbox unless you mount one.
- **Your tokens: no.** The sandbox holds placeholders only ([Credentials](credentials.md)).

## What runs it

| Machine | Sandbox |
| --- | --- |
| Linux with KVM | A microVM run by [microsandbox](https://github.com/superradcompany/microsandbox). |
| Apple-silicon Mac | The same microVM, on Apple's Hypervisor.framework. |
| Linux without KVM (most cloud servers) | gVisor, a user-space kernel over the host's kernel: a weaker boundary. A gVisor sandbox cannot hold credentials, mount folders or take per-host network rules yet. |

## Its life

A sandbox keeps going when you close the app or your laptop: its agents and their terminals live inside it, not in your connection. It can hold several repositories and several agents at once. When `dined` restarts, running sandboxes keep running; after a reboot, dinery starts them again and each agent resumes its conversation.

An idle sandbox can be **paused**: its memory goes back to the machine, its disk is kept, and it starts again by itself when something needs it. Programs that are not an agent (a dev server, say) do not survive a pause or a restart. You can change a sandbox's CPUs, memory and disk later (`dine set`). `dine rm` deletes it with its disk.

## Read more

- [Agents](agents.md): what runs inside a sandbox.
- [Previews](previews.md): opening a web server that runs in a sandbox.
- [Pausing sandboxes](../pause.md), [resizing](../resize.md) and [mounting folders and other changes](../internals.md#changing-a-sandbox-from-outside).
- [Security](../security.md#a-malicious-agent-inside-a-sandbox): what the sandbox protects against, and what it does not.
