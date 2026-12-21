---
title: Configuration files
weight: 3
description: Every file dined reads, where it lives, what sets it and which ones to back up.
---

# Configuration files

dinery has no single config file. Most settings are made with a `dine` command or in the app, and `dined` keeps them in files of its own. This page lists every one, so you know what is where. Environment variables are on [their own page](environment.md).

> [!TIP]
> Change settings with the command named for each file, not by editing it. `dined` checks what a command gives it; a hand-edited file it cannot read is ignored with an error in its log.

## Where files are

| Path | What it is |
| --- | --- |
| `~/.local/bin/dine` | A link to the `dine` binary (CLI and daemon) in `~/.local/lib/dine-VERSION/`, with `dine-guest` beside it. `~/.local/bin/msb` (microsandbox) or `runsc` (gVisor) link into `~/.local/lib` the same way. |
| `~/.local/share/dine/` | `dined`'s data directory (`$XDG_DATA_HOME/dine`), mode 0700. `dined` is its only writer. |
| `~/.config/dine/` | Secrets kept apart from the data directory: the database key and the LAN-open proxy files. |
| `~/.config/systemd/user/dined.service` | `dined`'s service. The installer writes it again on every run; put your own settings in a drop-in ([environment.md](environment.md#how-to-set-one-for-dined)). |
| `$XDG_RUNTIME_DIR/dine/dined.sock` | The socket the CLI talks to `dined` on, mode 0600. |
| `~/.local/share/dine-gvisor/` | The gVisor backend's base image and sandbox disks (machines without KVM only). |

`DINE_HOME` moves all of it into one directory ([environment.md](environment.md#where-things-live)).

## Files you set

| File | Set with | What it holds |
| --- | --- | --- |
| `~/.config/dine/db.key` | `dine machine set --control-plane` | The 32-byte key that seals every secret in the control plane's database. Mode 0600. `dined` refuses a key others can read, a key inside the data directory, and a wrong key. **Back it up apart from your data.** [control-plane.md](../control-plane.md) |
| `~/.config/systemd/user/dined.service.d/control-plane.conf` | `dine machine set --control-plane` | The drop-in that hands the key to `dined` through systemd's `LoadCredential=`. |
| `<data>/machine.json` | `dine machine set`, Settings > Machines | This machine's settings for new sandboxes: Pi's extra models (`pi_models`) and default model (`pi_default_model`), hosts on its network sandboxes may reach on TCP 443 (`lan_hosts`), the memory a sandbox may grow to after an out-of-memory kill (`memory_grow_max_mib`), the stall window (`stall_minutes`, default 3), and the private networks it is on (`networks`). |
| `<data>/update.json` | `dine update` | Self-update: on or off (default off), channel (`edge` or `stable`), how often to check (default 120 s), paused, the GitHub repository and API, the credential that reads releases, and the gap and wait between installs (default 120 s each). |
| `~/.config/dine/update-keys.pem` (beside the database key) | by hand | Extra public keys self-update accepts, besides the one built into the binary. Never read from the data directory. |
| `<data>/token-providers.json` | `dine connect provider add` | API token services of your own. Read when `dined` starts. [connectors.md](../connectors.md#a-service-of-your-own) |
| `<data>/lan-app` | `dine lan-app on` | Whether the web app is also served on the machine's private address. |
| `<data>/relay/` | `dine relay enable` | The fleet's own relay on this host: the pinned `iroh-relay` binary, `iroh-relay.toml` and its certificates. [relay.md](../relay.md) |
| `~/.config/dine/lan-proxy-secret`, `lan-proxy-addresses` | made by `dined`, `dine lan-proxy` | LAN-open mode: the secret the sign-in proxy must send, and the proxy's pinned addresses. [users.md](../users.md) |

## Files `dined` keeps

You never edit these. They are listed so you know what a backup holds.

| File | What it holds |
| --- | --- |
| `identity` | This machine's iroh secret key, sealed. |
| `fleet.json` | The signed fleet log: machines, devices, revocations, the fleet relay, the control plane claim. |
| `state.db` | On the control plane only: the fleet's state (credentials, connectors, the agent profile, workflows, schedules and their runs). Every secret in it is sealed on its own. |
| `workspaces/<id>.json` | Each sandbox's spec, policy and agents. |
| `push.sealed` | The fleet's Web Push key pair and push subscriptions, sealed. |
| `checkpoints/<workspace>/` | The host's copy of each project's checkpoints and the agents' session files. [recovery.md](../recovery.md) |
| `failures/` | The last failure log of each sandbox (`dine logs`). |
| `lan-gateway` | The LAN gateway key, with `--lan-open` only. Sealed. |
| `files/`, `artifacts/`, `calls/`, `vitals/`, `netaudit/` and others | Dropped files, published pages, phone calls, CPU and memory history, the network audit log. |

## What to back up

On the control plane, `~/.local/share/dine` and `~/.config/dine/db.key`, **kept apart**: a copy of the data directory alone opens no secret, which is the point. On a worker, the data directory holds its sandboxes and checkpoints but no fleet state. [self-hosting.md](../self-hosting.md#backups) has the steps.

## The web app's config

`dine web-config` prints the `config.json` the web app reads: the fleet's machines, each with its id, name and relay. Put it next to the app's files when you host the app yourself. `dine app` serves it for you.
