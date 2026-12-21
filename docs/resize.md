---
title: Resize a sandbox
weight: 24
description: Change a sandbox's CPUs, memory and disk, live where the machine allows it.
---

# Resize a sandbox

At the end of this guide a sandbox has the CPUs, memory or disk the work needs (a big build, say), usually without stopping its agents.

New sandboxes start with half the machine's CPUs (4 to 16), a quarter of its memory (4 to 16 GB) and a 20 GB disk, never more than the machine can give one sandbox. A 24-thread machine with 94 GB gives each new sandbox 12 CPUs and 16 GB, so builds and test runs use real cores. CPUs are shared: an idle sandbox costs others nothing. Disks are sparse: the machine pays only for what is written.

To choose the size for every new sandbox on a machine instead, set it there; `dine new --cpus/--memory` still wins for one sandbox, and `none` goes back to the share:

```sh
dine machine set --sandbox-cpus 8 --sandbox-memory 12G
dine machine set --sandbox-cpus none --sandbox-memory none
```

Settings > Machines has the same two fields.

## Steps

1. See what would happen, without changing anything:

   ```sh
   dine set <workspace> --memory 8G --dry-run
   ```

   It says whether the change applies live, restarts the sandbox, or applies on its next start, and how much room the machine has.
2. Apply it:

   ```sh
   dine set <workspace> --cpus 8 --memory 8G --disk 40G
   ```

In the app: the sandbox's **Resize** panel does the same, with sliders that stop at what the machine can give.

**What you should see:** `dine ls` shows the new size under MEM. A live change keeps the agents running; a restart brings them back in their own conversations.

## What applies live

| Change | Running sandbox |
| --- | --- |
| CPUs or memory, up or down | Live, in most cases. Memory goes in steps of 128 MB. |
| Disk bigger | Live |
| Disk smaller | Refused: a disk only grows |
| Any change on a stopped sandbox | Applies on the next start |

On machines without KVM (gVisor), CPU and memory changes restart the sandbox, and a disk size is refused: a gVisor sandbox's disk is an image of 20 GiB (or `DINE_GVISOR_DISK_MIB`), fixed when it is made.

## What is refused

dinery never promises more memory than the machine has, so one sandbox cannot get the others killed:

- Memory that, with what the other sandboxes hold, passes what the machine can back. The message says how much this one can have.
- A memory increase larger than what is free right now.
- Shrinking memory live below what the sandbox is using.
- More CPUs than the machine has. CPUs shared between sandboxes only slow them down, so going over the total gives a warning, not a refusal.
- A disk larger than the free space where sandbox disks live.
- On a Mac, more than 61 GB of memory.

An agent killed for running out of memory exits with 137; the app says so and offers the Resize panel.

## Related

- [Pause a sandbox](pause.md)
- [Resource use](usage.md)
