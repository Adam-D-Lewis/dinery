---
title: Install
weight: 3
description: "Install dinery on Linux or an Apple-silicon Mac, check the download, upgrade and uninstall."
---

# Install

How to install dinery on a machine, check what you downloaded, keep it up to date, and remove it.

> [!NOTE]
> **No release is published yet.** The first public release will be 0.2.0. Until it is out, the one-command install below finds nothing to download: build the release files from a checkout instead ([Install from a checkout](#install-from-a-checkout)).

## Requirements

Pick the row that matches the machine.

| Machine | Sandboxes run as | Install as | Also needs |
| --- | --- | --- | --- |
| **Linux x86_64 with KVM** (most laptops, desktops, bare-metal servers) | microVMs | your normal user | systemd, `curl`, `sha256sum`, read and write access to `/dev/kvm` |
| **Linux x86_64 without KVM** (most cloud VMs) | gVisor, a weaker boundary | **root** | systemd, `curl`, `sha256sum`, `ip`, `iptables`, `mount`, `tar`, `bzip2`, `sha512sum` |
| **Apple-silicon Mac** (M1 or newer) on macOS 14 or newer | microVMs (Hypervisor.framework) | your normal user | nothing: `curl`, `shasum` and `launchctl` come with macOS |

The installer refuses any other platform: no build exists for Linux on ARM or for Intel Macs. No port needs to be opened: machines and devices connect out through [relays](concepts/relays.md).

**Linux with KVM.** Check `ls -l /dev/kvm`. If your user cannot read and write it, run `sudo usermod -aG kvm $USER`, then log out and in again.

**Linux without KVM.** gVisor sandboxes cannot hold credentials, mount folders or take per-host network rules yet ([why](internals.md#what-the-gvisor-backend-refuses-for-now)). For agents that push code, use a machine with KVM (for a cloud VM, one with nested virtualisation on).

**Apple-silicon Mac.** `dined` runs as a launchd agent while you are logged in (a locked screen is fine), not after you log out. Self-update is Linux only: on a Mac, run the installer again to upgrade. The installer supports the Mac, but the Mac path has not been run on a real Mac yet; the build is made and started in CI on GitHub's macOS runners. [macos.md](macos.md) says piece by piece what works so far.

## Install with one command

```sh
curl -fsSL https://dinery.aktech.app/install.sh | sh
```

The same script installs on Linux and on a Mac. `https://dinery.aktech.app/install.sh` is the newest release's `install.sh`: the website copies it from the release, checked against the release's `SHA256SUMS`, every time a release is published. To install a specific version, or to read the script before running it (recommended), see [Verify the download](#verify-the-download).

### What the installer does

Everything goes into your home directory (on a gVisor machine, root's). Nothing is installed system-wide.

1. Checks the platform and picks the sandbox backend: microsandbox with KVM or on a Mac, gVisor on Linux without KVM.
2. Downloads microsandbox 0.7.15 (or gVisor release 20261102) and the dinery release, and checks each against a checksum written into the script. A mismatch stops the install.
3. Unpacks dinery into `~/.local/lib/dine-<version>/` and links `~/.local/bin/dine` to it (likewise `msb` into `~/.local/lib/microsandbox-0.7.15/`, or `runsc` into `~/.local/lib/gvisor-20261102/`).
4. Starts `dined`:
   - **Linux:** writes the systemd user units `dined.service` and `dined.socket` in `~/.config/systemd/user/` (and `dined-lan.socket` with `DINE_LAN_OPEN=1`), enables and starts them, and turns on lingering (`loginctl enable-linger`) so agents keep running after you log out.
   - **Mac:** writes the launchd agent `~/Library/LaunchAgents/io.github.aktech.dine.dined.plist` and starts it. `dined` logs to `~/Library/Logs/dine/dined.log`.
5. Waits for `dined` to answer, then runs `dine setup`, which builds the sandbox base image so your first agent starts quickly (a few minutes, once).
6. Prints the next steps of the [quick start](quickstart.md).

On a gVisor machine, `dined` also changes host networking when it runs sandboxes: an iptables chain `DINE-GVISOR`, an `INPUT` drop and a NAT masquerade rule for the sandbox links, and IPv4 forwarding turned on.

Installer options go in the environment of `sh`, for example `curl -fsSL <url> | DINE_NO_SETUP=1 sh`. Settings are kept on upgrade; `DINE_NO_SETUP` and `DINE_FROM` apply to one run.

| Variable | What it does |
| --- | --- |
| `DINE_APP_URL=https://dine.example.com/` | The address of a web app you host yourself. Default `http://127.0.0.1:7433/`, which `dine app` serves. |
| `DINE_LAN_ADDR=<ip>` or `off` | The address home-network previews listen on ([previews.md](previews.md)). |
| `DINE_PREVIEW_DOMAIN`, `DINE_PREVIEW_LISTEN`, `DINE_PREVIEW_PROXY` | Previews at their own HTTPS address under a domain of yours ([previews.md](previews.md#at-their-own-https-address)). `DINE_PREVIEW_DOMAIN=off` removes all three. |
| `DINE_LAN_OPEN=1` | Serve the web app's requests on TCP 7435 with no sign-in. Only behind an authenticating proxy ([users.md](users.md)). `DINE_LAN_OPEN=0` turns it off. |
| `DINE_NO_SETUP=1` | Do not build the base image now; the first agent builds it. |
| `DINE_FROM=<dir>` | Take the dinery release files from this folder instead of downloading them. |

### Install from a checkout

Until a release is published, build one on a Linux x86_64 machine set up as in [CONTRIBUTING.md](../CONTRIBUTING.md), then install it:

```sh
scripts/package.sh
DINE_FROM=dist sh dist/install.sh
```

`scripts/package.sh` writes `dist/dine-<version>-x86_64-linux.tar.gz`, `dist/install.sh` with that tarball's checksum written in, and `dist/SHA256SUMS`. It makes no Mac build; on a Mac, [macos.md](macos.md) installs the build of the `macos` CI workflow.

### Next

Follow the [quick start](quickstart.md) from step 2: open the app, sign in, add credentials and start an agent.

## Verify the download

A release carries:

| File | What |
| --- | --- |
| `install.sh` | The installer, with the version and the SHA-256 of both dinery tarballs written in. |
| `dine-<version>-x86_64-linux.tar.gz` | `dine` and `dine-guest` for Linux. |
| `dine-<version>-aarch64-macos.tar.gz` | The same for Apple-silicon Macs. |
| `dine-web-<version>.tar.gz` | The web app, to host yourself. |
| `dine-<version>-arm64.dmg` | The Mac app ([desktop.md](desktop.md)). |
| `SHA256SUMS` | The SHA-256 of every file above. |
| `dine-update.json` | The signed manifest for self-update, only once the project has a release signing key (below). |

The web app is also published as an image, `ghcr.io/aktech/dinery-web:<version>`. [The release workflow](https://github.com/aktech/dinery/blob/main/.github/workflows/release.yml) builds all of it from the version's tag.

The installer checks everything it downloads against the checksums written into it, so checking `install.sh` is the step that matters. Download it pinned to a version from the release itself:

```sh
v=0.2.1
curl -fsSLO https://github.com/aktech/dinery/releases/download/v$v/install.sh
curl -fsSLO https://github.com/aktech/dinery/releases/download/v$v/SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS
less install.sh
sh install.sh
```

`sha256sum -c` prints `install.sh: OK`. On a Mac, run `shasum -a 256 install.sh` and compare the result with the `install.sh` line of `SHA256SUMS`.

`SHA256SUMS` comes from the same place as the script, so it guards against a broken download, not a compromised release. Two stronger checks:

- **Build provenance.** A release built while the repository is public carries a GitHub artifact attestation for `install.sh`, the tarballs, the `.dmg` and the web app image, which ties each file to the workflow run that built it. With the [GitHub CLI](https://cli.github.com/):

  ```sh
  gh attestation verify install.sh --repo aktech/dinery
  ```

- **Signed manifest.** Not available yet: `crates/dine/release-key.pem` holds no key, so no release can carry `dine-update.json`. Once the project makes its key, each release carries the build's commit, version and the SHA-256 of the Linux tarball and the web app tarball, signed with an ECDSA P-256 key whose public half is in `crates/dine/release-key.pem`. To check it by hand (needs `jq` and `openssl`):

  ```sh
  curl -fsSLO https://github.com/aktech/dinery/releases/download/v$v/dine-update.json
  curl -fsSLO https://raw.githubusercontent.com/aktech/dinery/v$v/crates/dine/release-key.pem
  jq -j .manifest dine-update.json > manifest.json
  jq -r .signature dine-update.json | base64 -d > manifest.sig
  openssl dgst -sha256 -verify release-key.pem -signature manifest.sig manifest.json
  jq . manifest.json
  ```

  `openssl` prints `Verified OK`; then compare the `sha256` values in `manifest.json` with `SHA256SUMS`. During a key rotation `release-key.pem` can hold more than one key; if `openssl` refuses the file, split it and try each key.

## Upgrade

- **Run the installer again** (Linux and Mac). It replaces the binary, keeps your settings and data, and restarts `dined`. Running agents keep running across the restart.
- **Self-update** (Linux only, off by default). `dined` checks for new builds, verifies their signature, installs them on one machine of the fleet at a time, and rolls back if the new build does not come up or disturbs a running agent ([deploy.md](deploy.md)):

  ```sh
  dine update --enable --channel stable
  dine update --status
  dine update --now
  ```

  `--channel stable` takes tagged releases; the default, `edge`, takes every commit on `main` that passed CI. `--status` shows what runs, what is available and what it waits for; `--now` checks and installs at once. `dined` installs only builds signed by a key in `crates/dine/release-key.pem` of the build it runs, and no signed build exists yet (above), so for now self-update installs nothing. It also needs dinery where the installer put it (`~/.local/bin/dine` linked into `~/.local/lib/`, `dined` as the `dined.service` user unit); otherwise `dine update --status` says "Cannot update itself".

## Check the machine: `dine doctor`

`dine doctor` checks that `dined` answers, that memory is not short and that the disk is not low (below 10% free, at most 20 GB asked for), naming the biggest folders when it is; it exits 1 when something needs you. `dined` also tells the owner (the bell, and email or push where set) once when the disk turns low, and `dine ls` says so under its table. More checks:

- Linux: `systemctl --user status dined` and `journalctl --user -u dined -f`: is `dined` running, and what does it say. Mac: `~/Library/Logs/dine/dined.log`.
- `dine ls`: does the CLI reach `dined`.
- `dine machine check`: what this machine has and lacks as the control plane or a worker, with the command that fixes each item.
- `dine relay check` (on a relay host): what a self-hosted relay is missing.

## Uninstall

> [!WARNING]
> **No uninstall command exists yet.** These steps remove what the installer and `dined` create, including every credential, sandbox disk and setting on the machine. If this machine is the fleet's control plane and you want to keep its credentials, back up `~/.config/dine/db.key` and `~/.local/share/dine` first ([self-hosting.md](self-hosting.md#backups)).

1. If the machine is part of a fleet, remove it from another machine: `dine fleet` lists machine ids, `dine revoke <id>` removes it for good.
2. Delete its sandboxes: `dine ls`, then `dine rm <workspace>` for each.
3. Stop and remove the services:

   ```sh
   for u in dined.service dined.socket dined-lan.socket dine-relay.service dine-connect-callback.service; do systemctl --user disable --now "$u"; done
   rm -f ~/.config/systemd/user/dined.service ~/.config/systemd/user/dined.socket ~/.config/systemd/user/dined-lan.socket
   rm -f ~/.config/systemd/user/dine-relay.service ~/.config/systemd/user/dine-connect-callback.service
   rm -rf ~/.config/systemd/user/dined.service.d
   rm -rf "$XDG_RUNTIME_DIR/dine" "$XDG_RUNTIME_DIR/systemd/user.control/dined.service.d"
   systemctl --user daemon-reload
   ```

   The relay units exist only if you ran `dine relay enable`, and `dined.service.d` holds the control plane's and the relay's drop-ins (the ones under `$XDG_RUNTIME_DIR` are dined's socket and the memory settings it gave its unit while running); an error for a unit that does not exist is harmless. On a Mac, stop and remove the launchd agent and its log instead (a sandbox not deleted in step 2 keeps running after this):

   ```sh
   launchctl bootout gui/$(id -u)/io.github.aktech.dine.dined
   rm -f ~/Library/LaunchAgents/io.github.aktech.dine.dined.plist
   rm -rf ~/Library/Logs/dine
   ```

4. Remove the programs, and microsandbox or gVisor if nothing else uses them:

   ```sh
   rm -rf ~/.local/bin/dine ~/.local/lib/dine-*
   rm -rf ~/.local/bin/msb ~/.local/lib/microsandbox-*
   rm -rf ~/.local/bin/runsc ~/.local/lib/gvisor-*
   ```

5. Remove the data: `rm -rf ~/.local/share/dine ~/.local/share/dine-gvisor ~/.config/dine`. microsandbox keeps its VMs and images in `~/.microsandbox` (or `$MSB_HOME`); remove it too if nothing else uses microsandbox. The Mac app, if you installed it: delete `dine` from Applications, its settings and its sign-in key:

   ```sh
   rm -rf /Applications/dine.app ~/Library/Application\ Support/dine-desktop
   security delete-generic-password -s io.github.aktech.dine -a device-key
   ```
6. On Linux, optionally turn lingering off again: `loginctl disable-linger $USER`.
7. On a gVisor machine, as root, remove dinery's host network rules (dinery does not remove them itself), then set `net.ipv4.ip_forward` back to 0 if nothing else needs forwarding:

   ```sh
   iptables -D FORWARD -j DINE-GVISOR
   iptables -F DINE-GVISOR
   iptables -X DINE-GVISOR
   iptables -D INPUT -i dgv+ -j DROP
   iptables -t nat -D POSTROUTING -s 198.18.0.0/16 ! -o dgv+ -j MASQUERADE
   ```

   With the network audit turned on (`DINE_NET_AUDIT=1`), `dined` also added redirect rules for the `dgv+` links; `iptables -t nat -S` lists them.

## Troubleshooting

| Symptom | What to do |
| --- | --- |
| `/dev/kvm is not usable by <you>` | Add yourself to the `kvm` group (`sudo usermod -aG kvm $USER`) and log in again, then rerun the installer. |
| `you can use /dev/kvm, but your systemd user manager ... cannot` | Your user's systemd, which runs dined, still has your groups from before you joined `kvm`. Reboot (or log out of every session), then run the installer again. |
| `this machine has no KVM ... run the installer as root` | This machine runs gVisor sandboxes, which need root. Rerun the installer as root, or use a machine with KVM (nested virtualisation on, for a VM). |
| `curl: (22) ... 404` | No release is published yet: [install from a checkout](#install-from-a-checkout). |
| `dined did not start` | Linux: `journalctl --user -u dined -n 100` shows why. Mac: `~/Library/Logs/dine/dined.log`. |
| `Note: could not enable lingering` | `dined` stops when you log out. Run `sudo loginctl enable-linger $USER` once. |
| `dine: command not found` | Add `~/.local/bin` to your `PATH`. |
| `<file> does not match its pinned checksum` | The download was corrupted or changed. Try again; if it persists, report it ([SECURITY.md](../SECURITY.md)). |
| The phone or browser cannot reach the machine | Check the machine reaches the relay: `journalctl --user -u dined` for relay errors. With a self-hosted relay, `dine relay check` on its host. |
| An agent's sandbox will not start | `dine ls` shows its state and failure note; `journalctl --user -u dined` has the detail. On a gVisor machine, a sandbox with credentials granted is refused by design. |
