---
title: Pause a sandbox
weight: 23
description: Give an idle sandbox's memory back to the machine, keeping its disk and its agents' conversations.
---

# Pause a sandbox

At the end of this guide an idle sandbox has given its memory back to the machine, and it comes back by itself, with its agents in their own conversations, as soon as you open it again.

A paused sandbox keeps its disk: every file in `/workspace` and `/home/dine`, and each agent's conversation. Programs other than the agents (a dev server, a watcher, a database the agent ran) end with it and do not start again by themselves ([sandboxes](concepts/sandboxes.md)).

## Steps

1. Pause a sandbox by its id or any agent's in it:

   ```sh
   dine pause <workspace>
   ```

2. Check:

   ```sh
   dine ls
   ```

**What you should see:** the sandbox listed as **paused**. Opening one of its agents in the app (or `dine attach <agent>`) starts it again; its agents come back as they were, and nothing is typed into them.

## When a sandbox may be paused

dinery refuses to pause a sandbox, and says which agent and why, while:

- an agent is working, waiting for input, or has a message to act on;
- a terminal is attached to one of its agents;
- an agent left a build, test run or watcher running in the background, until the sandbox has been quiet for 15 minutes (see below);
- a scheduled run works in it;
- one of its agents is a plain command line (a shell, `make watch`), which could not resume where it was.

## Idle pause

`dined` pauses a sandbox by itself after 2 hours with no activity: no status change, no typing, no terminal attached. A sandbox serving a port, or running something an agent left in the background, is not paused while that is work: while the sandbox uses more than a tenth of a CPU.

Agents often leave things behind when their turn ends: a `python3 -m http.server`, a Chrome, a loop polling CI (`gh run watch`), a test service. Kept running, they hold the sandbox's memory for good. So once the whole sandbox has used under a tenth of a CPU for 15 minutes (`DINE_IDLE_STRAY`), what its idle agents left running counts as left over. A build or a test run uses far more than a tenth of a CPU, so it keeps the sandbox running.

A sandbox whose agents' turns have all ended, and in which only left-over work runs, is paused as soon as it is left over and has had no activity for that long: after 15 minutes, not 2 hours, because that work would otherwise hold its memory for nothing. A sandbox whose idle agents left nothing running waits for the full idle time: it gives its page cache back after 10 minutes anyway (`DINE_IDLE_RECLAIM`), so it holds little more than its agents' own programs, and coming back from a pause costs a boot.

What a pause ends is never lost from sight: `dined`'s log names each process, the pause keeps the list (`paused.ended` in `dine --json ls`), and each agent whose work was ended is told with the next message it gets through dine (`dine send`, the app's message box), before that message: what was stopped, so it can start again what it still needs. dine still never types into an agent on its own. Work an agent waits on in the foreground is never ended: a working agent keeps its sandbox running, whatever the CPU.

The same rule decides every pause: `dine pause`, the idle pause, the pause for memory, the app's pause button, and the sandboxes a refusal for memory ("cannot back a sandbox of 8 GB ... dine pause X Y") offers. So a refusal only names sandboxes `dine pause` takes, and `dine pause` ends left-over work in a quiet sandbox, as the idle pause does; while that work still uses the CPU, it refuses and names it. `DINE_IDLE_STRAY=off` keeps every sandbox with left work or a port running.

`dined` restarts with each update it installs. A restart does not start these clocks over: the idle time counts from the agents' last status change, which `dined` keeps, and the quiet time is read back from each sandbox's kept CPU readings ([vitals](usage.md)).

Change the idle time with `DINE_IDLE_PAUSE` in `dined`'s environment (`90m`, `30s`; `off` turns it off), in a systemd drop-in:

```sh
systemctl --user edit dined
```

Add these lines, save, then restart `dined` (`systemctl --user restart dined`):

```ini
[Service]
Environment=DINE_IDLE_PAUSE=4h
Environment=DINE_IDLE_STRAY=30m
```

When the machine runs short of memory, `dined` also pauses the sandbox that has been quiet longest, whatever the idle time (never one with an agent working, waiting for input or attached). A sandbox paused that way while it still had work comes back by itself once memory is free again.

## What starts it again

Anything that needs it: opening or attaching to an agent, a preview, adding an agent or project, sending files, changing its settings. dinery waits until it runs, then goes on. Listing does not start it, nor does a `dined` restart.

If the machine has no room for it right now, the request fails with that reason and the sandbox stays paused.

## Related

- [Resize a sandbox](resize.md)
- [Resource use](usage.md)
- [Sandboxes](concepts/sandboxes.md)
