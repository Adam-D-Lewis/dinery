---
title: Environment variables
weight: 4
description: Every environment variable the installer, dined and the dine CLI read.
---

# Environment variables

What the installer, `dined` and `dine` read from their environment. Found by searching `scripts/install.sh.in` and every `env::var` in `crates/`.

## How to set one for `dined`

`dined` runs as a systemd user service. The installer writes `~/.config/systemd/user/dined.service` again on every run, so put your own variables in a drop-in, which it leaves alone:

```sh
systemctl --user edit dined.service
```

Add the variables under a `[Service]` line, one `Environment=` each:

```ini
[Service]
Environment=DINE_IDLE_PAUSE=4h
```

Then restart `dined`. Running sandboxes keep running through the restart.

```sh
systemctl --user restart dined.service
```

On a Mac, `dined` is a launchd agent; see [macos.md](../macos.md).

## The installer

Set these in front of the install command, like `curl -fsSL .../install.sh | DINE_APP_URL=https://dine.example.com/ sh`. The ones marked "kept" are written into `dined`'s unit and kept when you run the installer again.

| Variable | What it does |
| --- | --- |
| `DINE_APP_URL` | The web app's address, with the trailing slash, like `https://dine.example.com/`. LAN-open mode accepts only this Origin. Default `http://127.0.0.1:7433/`. Kept. |
| `DINE_LAN_ADDR` | The address for previews on the home network (a private or tailnet IPv4 address), or `off`. Default: the machine's private address. Kept. [previews.md](../previews.md) |
| `DINE_PREVIEW_DOMAIN` | Serve previews at `https://<port>-<sandbox>.<domain>/` behind your HTTPS proxy. `off` removes it and the two below. Kept. |
| `DINE_PREVIEW_LISTEN` | `ip:port` where that preview server listens, on the machine the proxy reaches: a private, link-local or loopback address (a public one is refused), or every address, answering only those. Kept. |
| `DINE_PREVIEW_PROXY` | With `DINE_PREVIEW_LISTEN`: the only addresses (comma separated) that may connect to it, the proxy's. Kept. |
| `DINE_LAN_OPEN` | `1` starts `dined` with `--lan-open`: the app's requests on port 7435 with no sign-in, only behind an authenticating proxy. Kept; `0` turns it off. [users.md](../users.md) |
| `DINE_NO_SETUP` | `1` skips building the sandbox base image during install. |
| `DINE_FROM` | Install from release files in this directory instead of downloading them. |

## `dined`

### Where things live

| Variable | What it does |
| --- | --- |
| `DINE_HOME` | Keep everything in this one directory: data in `DINE_HOME/data`, the socket at `DINE_HOME/dined.sock`, the database key at `DINE_HOME/db.key`. For a second `dined` on one machine, and for tests. |
| `XDG_DATA_HOME` | `dined`'s data directory is `$XDG_DATA_HOME/dine` (default `~/.local/share/dine`). |
| `XDG_RUNTIME_DIR` | The CLI socket is `$XDG_RUNTIME_DIR/dine/dined.sock` (without it, in the data directory). |
| `XDG_CONFIG_HOME` | The database key is `$XDG_CONFIG_HOME/dine/db.key` (default `~/.config/dine/db.key`), and systemd user units are under `$XDG_CONFIG_HOME/systemd/user`. |
| `DINE_DB_KEY_FILE` | Read the control plane's database key from this file instead. It must be mode 0600 and outside the data directory. |
| `CREDENTIALS_DIRECTORY` | Set by systemd (`LoadCredential=`): `dined` reads the database key from `dine-db-key` in it first. [control-plane.md](../control-plane.md) |
| `DINE_GVISOR_DIR` | Where the gVisor backend keeps its base image and sandboxes. Default `$XDG_DATA_HOME/dine-gvisor`. |
| `MSB_HOME` | microsandbox's own home; `dined` reads it to find where sandbox disks live. |
| `DINE_UNIT_DIR` | Where `dine machine set --control-plane` writes its systemd drop-in. Default `$XDG_CONFIG_HOME/systemd/user`. |

### Network and sign-in

| Variable | What it does |
| --- | --- |
| `DINE_APP_URL` | The web app's address (see the installer). LAN-open mode accepts its Origin. |
| `DINE_LAN_OPEN` | `1` is the same as `dine daemon --lan-open`. |
| `DINE_LAN_ORIGINS` | More Origins LAN-open accepts, comma separated. |
| `DINE_APP_HOSTS` | Host names `dine app` and the home-network app answer besides addresses and `localhost`, comma separated (a proxy's name in front of `dine app`). Any other `Host` gets 421. |
| `DINE_LAN_PROXY_SECRET` | The secret the sign-in proxy must send in `X-Dine-Proxy-Secret`. Without it, `dined` makes one and keeps it in `lan-proxy-secret` beside the database key (`~/.config/dine/`). |
| `DINE_LAN_ADDR`, `DINE_PREVIEW_DOMAIN`, `DINE_PREVIEW_LISTEN`, `DINE_PREVIEW_PROXY` | Previews, as for the installer. |
| `DINE_RELAY` | Use this relay URL for this machine when the fleet has none set (`dine relay set` wins). Default: n0's public relays. |
| `DINE_RELAY_ACCESS` | Same as `dine daemon --relay-access ADDR`. |
| `DINE_RELAY_TARBALL` | For `dine relay enable` on a host that cannot reach GitHub: a copy of the iroh-relay release, checked against the same pinned SHA-256. |
| `DINE_NAME` | The name this machine gives itself on its first start. Default: the hostname. After that it keeps the name the fleet knows it by (`dine machine rename` changes it). |

### Sandboxes

| Variable | What it does |
| --- | --- |
| `DINE_BACKEND` | `msb` or `gvisor`. Default: `msb` when `/dev/kvm` works (and on a Mac), `gvisor` otherwise. |
| `DINE_SANDBOX_UNITS` | `systemd` (each sandbox in a systemd unit of its own, so it outlives `dined`) or `inline`. Default: systemd when it works. Ignored on macOS. |
| `DINE_SANDBOX_MEMORY` | Memory for new sandboxes, like `2048M`, instead of the default size or the machine's `--sandbox-memory`. |
| `DINE_CPU_OVERCOMMIT` | How many times the machine's CPUs may be promised to sandboxes. Default 4. |
| `DINE_MEMORY_RESERVE` | Memory kept for `dined` and the host, like `4096M`. Default a tenth of the host's memory, at least 1 GiB. |
| `DINE_IDLE_PAUSE` | How long a sandbox has no activity before it is paused, like `2h` or `90m`; `0` or `off` for never. Default `2h`. [pause.md](../pause.md) |
| `DINE_IDLE_RECLAIM` | How long a sandbox is quiet before its page cache is dropped. Default `10m`. |
| `DINE_IDLE_STRAY` | How long a sandbox with idle agents uses under a tenth of a CPU before the idle and memory pauses end what the agents left running (a server, a browser, a poller). Default `15m`; `off`: never. [pause.md](../pause.md#idle-pause) |
| `DINE_DISK_LOW_MIB` | Free disk below this (MiB) counts as low. Default 10% of the disk, at most 20 GiB. |
| `DINE_DISK_FLOOR_MIB` | No sandbox is made or grown when it would leave less than this free (MiB). Default 5%, at most 10 GiB. |
| `DINE_UPLOAD_MAX_MIB` | The largest file you can drop onto an agent, in MiB. Default 50. |
| `DINE_NET_AUDIT` | `1` turns on the network audit log (`dine audit net`). Off by default; Linux only. |
| `DINE_STALL_MS` | The stall window in milliseconds, instead of the machine's setting (default 10 minutes). |
| `DINE_SIGNIN_SECONDS` | How long a Chrome profile sign-in stays open, counted from when its sandbox is up. Default 30 minutes. |
| `DINE_DEPLOY_SMOKE` | `0`: the self-update health check does not boot a fresh sandbox. |

### Programs `dined` runs

Each names the program to run instead of the one on `PATH`: `DINE_MSB` (`msb`), `DINE_RUNSC` (`runsc`), `DINE_GUEST` (the `dine-guest` binary copied into sandboxes), `DINE_SYSTEMD_RUN`, `DINE_SYSTEMCTL`, `DINE_BUSCTL`, `DINE_JOURNALCTL`, `DINE_LOGINCTL`, `DINE_SUDO`, `DINE_SSH` (`ssh`), `DINE_SSH_KEYSCAN` (`ssh-keyscan`).

## The `dine` CLI

The CLI finds `dined`'s socket the same way `dined` does: `DINE_HOME`, else `XDG_RUNTIME_DIR`, else the data directory under `XDG_DATA_HOME`. `dine kube add` reads `KUBECONFIG` (default `~/.kube/config`).

## Inside a sandbox

dine-guest sets `DINE_SESSION` (the agent's session id) and `DINE_RUN` (its runtime directory, default `/run/dine`) for each agent it starts. The in-sandbox `dine` reads `DINE_SESSION` to know which agent asks. Credentials appear as their own variables (such as `GH_TOKEN`), each holding only a placeholder.

## For tests only

These point `dined` at stand-in services or shorten its waits. Do not set them on a real machine: `DINE_PEERS_FILE`, `DINE_CGROUP_ROOT`, `DINE_MEMORY_CAP`, `DINE_MEMORY_WARMUP`, `DINE_MEMORY_RESUME_CALM`, `DINE_UNPRIVILEGED_PORT_START`, `DINE_RELAY_BIN`, `DINE_AGY_ARCHIVE`, the service endpoints (`DINE_GITHUB_API`, `DINE_CLOUDFLARE_API`, `DINE_VAPI_API`, `DINE_AWS_ENDPOINT`, `DINE_AWS_ENDPOINT_CA`, `DINE_AWS_STS_URL`, `DINE_AWS_ROLESANYWHERE_URL`, `DINE_AZURE_ARM`, `DINE_AZURE_AUTHORITY`, `DINE_AZURE_GRAPH`, `DINE_GCP_STS`, `DINE_GCP_IAM`, `DINE_GCP_IAM_CREDENTIALS`, `DINE_GCP_RESOURCE_MANAGER`, `DINE_GCP_SERVICE_USAGE`, `DINE_GCP_REVOKE`, `DINE_GCP_OAUTH_TOKEN`), the connect callback (`DINE_CONNECT_CALLBACK_HOST`, `DINE_CONNECT_CALLBACK_PORT`), and the timings (`DINE_APP_BACK_MS`, `DINE_AWS_VERIFY_SECS`, `DINE_GCP_VERIFY_SECS`, `DINE_CALL_POLL_MS`, `DINE_DISK_BIGGEST_MS`, `DINE_DISK_EVERY_MS`, `DINE_GUEST_ROLLOUT_MS`, `DINE_MESSAGES_MS`, `DINE_MODEL_LIMITS_MS`, `DINE_OAUTH_EVERY_MS`, `DINE_PROFILE_KEEP_MS`, `DINE_RECOVERY_BACKOFF_MS`, `DINE_SEAL_AFTER_MS`, `DINE_SERVICES_WAIT_MS`, `DINE_TURN_ERROR_BACKOFF_MS`, `DINE_UNPUSHED_AFTER_MS`, `DINE_UNPUSHED_EVERY`, `DINE_UNPUSHED_OWNER_MS`, `DINE_WAIT_POLL_MS`, `DINE_WATCHDOG_MS`, `DINE_WATCHDOG_SANDBOX_MS`). Names starting `DINE_TEST_` are read by the test suites only.
