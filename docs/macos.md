---
title: Mac
weight: 2
description: Run dined and its sandboxes on an Apple-silicon Mac, and what differs from Linux.
---

# Running dinery on a Mac

At the end of this guide your Mac runs agents in sandboxes, alone or as one machine of a fleet, and you know where to look when something goes wrong.

On a Mac, dinery works as on Linux: each sandbox is a small Linux virtual machine (arm64 Linux, through Apple's Hypervisor.framework), secrets stay out of it, and its traffic goes through dinery's checks ([sandboxes](concepts/sandboxes.md)). Nothing needs an admin password: everything lives in your home folder.

This page is about running `dined` on the Mac. For the Mac app (a window onto your agents), see [Desktop app](desktop.md#mac).

## Prerequisites

- An Apple-silicon Mac (M1 or newer). Intel Macs are not supported.
- macOS 14 or newer.

## Steps

1. Install dinery: follow [Install](install.md). The installer puts `dine` and `msb` in `~/.local/bin`, starts `dined` as a launchd agent, and builds the sandbox image (a few minutes, once).
2. Check it:

   ```sh
   dine doctor
   ```

3. Start an agent, as on Linux:

   ```sh
   dine new https://github.com/octocat/Hello-World --agent claude "explain this repo"
   ```

4. Optional: make the Mac one machine of an existing fleet. See [Add a second machine](second-machine.md).

**What you should see:** `dine doctor` reports `dined` answering, and `dine ls` lists the new agent.

## Keep the Mac logged in

`dined` is a launchd agent: it starts when you log in and stops when you log out. A locked screen is fine; a logged-out Mac runs no agents.

## Where things are

| What | Where |
| --- | --- |
| `dined`'s log | `~/Library/Logs/dine/dined.log` |
| The launchd agent | `~/Library/LaunchAgents/io.github.aktech.dine.dined.plist` |
| Programs | `~/.local/bin/dine`, `~/.local/bin/msb` |
| Data | `~/.local/share/dine` |

Follow the log:

```sh
tail -f ~/Library/Logs/dine/dined.log
```

Restart `dined` (running sandboxes keep running):

```sh
launchctl kickstart -k gui/$(id -u)/io.github.aktech.dine.dined
```

## What differs from Linux

- **Updating:** `dine update` does not work on a Mac yet. Run the installer again to update ([Install](install.md)).
- **Memory:** one sandbox can have at most 61 GB of memory, on any Mac. dinery refuses a bigger sandbox or resize.
- **Agents:** Google Antigravity (`agy`) is not available on a Mac; `dine presets` says so. Every other agent works.
- **No gVisor:** every sandbox is a virtual machine; `DINE_BACKEND=gvisor` is refused.
- **Network audit log** (`DINE_NET_AUDIT=1`) is not available. The rules that keep secrets out and block traffic still apply to every connection.
- **Snapshots** made on an x86 machine do not restore on a Mac. dinery never moves them between machines, so this changes nothing in practice.

Known issues in microsandbox on macOS, open upstream: memory a sandbox frees is not given back to the Mac, and a sandbox can lose DNS after the Mac changes network.

## Credentials on a Mac that joined a fleet

A Mac that joined a fleet is a worker. Its sandboxes get credentials only when a signed-in device asks, such as the app. So starting an agent with credentials from the app works, while `dine new --cred` typed on the Mac is refused until you sign its command line in:

```sh
dine device key
```

On a worker that prints the key and the command the owner then runs on the control plane, which alone lets a device in: `dine device add KEY --name 'CLI on mac'`. Once admitted, that lets anything running as your user on the Mac grant credentials to the Mac's sandboxes and read and change the fleet's credentials, as a device can. Do it only if you want that. See [credentials](concepts/credentials.md).

## Check a Mac from a checkout

`scripts/macos-verify.sh` checks, step by step, that this Mac runs sandboxes correctly: the installed `dined`, a restart, arm64 sandboxes, their internet access, that they cannot reach your local network, and that a credential is only a placeholder inside. It stops at the first failure and says why. Run it from a checkout of the repository (it builds `dine` with cargo); with `DINE_JOIN_TOKEN=<token>` (from `dine invite` on another machine) it also joins the fleet.

```sh
sh scripts/macos-verify.sh
```

## Uninstall

First delete each sandbox: `dine ls`, then `dine rm <workspace>` for each. A sandbox still running when `dined` stops keeps running on its own. Then:

```sh
launchctl bootout gui/$(id -u)/io.github.aktech.dine.dined
rm ~/Library/LaunchAgents/io.github.aktech.dine.dined.plist
rm -rf ~/Library/Logs/dine
rm -rf ~/.local/bin/dine ~/.local/bin/msb ~/.local/lib/dine-* ~/.local/lib/microsandbox-*
rm -rf ~/.local/share/dine ~/.config/dine
```

The last line deletes every credential and sandbox on this Mac. microsandbox keeps its images in `~/.microsandbox`; remove it too if nothing else uses microsandbox.

## Related

- [Sandboxes](concepts/sandboxes.md)
- [Machines](concepts/machines.md)
- [Install](install.md)
