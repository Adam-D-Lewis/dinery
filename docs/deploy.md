# Deploying dine

Every push to `main` that passes CI is built once, signed, and published as the `edge` release on GitHub. Each fleet machine checks for it on its own, verifies the signature, installs it, restarts its dined, and puts the previous build back if the new dined does not come up. Only one machine of the fleet updates at a time. No laptop and no ssh access from CI are involved.

## What happens

1. **CI** (`.github/workflows/ci.yml`): `build` makes the wasm client, the web bundle, `dine` and `dine-guest`. Once `rust` and `web` pass (or were skipped because the change did not touch them), `publish` runs `scripts/publish-edge.sh`. It uploads:
   - `dine-<commit>-x86_64-linux.tar.gz` (dine and dine-guest),
   - `dine-web-<commit>.tar.gz` (the web app's files),
   - `dine-update.json`, uploaded last: a manifest naming the build (channel, commit, serial, version) and the SHA-256 and size of both tarballs, with an ECDSA P-256 signature over the manifest's exact bytes (`scripts/release-manifest.sh`).

   The serial is `main`'s commit count, so it only grows. A tag `v*` (`release.yml`) signs the same way for the `stable` channel, which is the newest non-prerelease release. The newest three edge builds' files are kept.
2. **Each machine's dined** (`crates/dine/src/update`, `daemon/update.rs`) checks every interval (2 min by default) when self-update is on:
   - It reads `dine-update.json` from the channel's release through the GitHub API and verifies it against the public keys built into the binary (`crates/dine/release-key.pem`), plus any in `~/.config/dine/update-keys.pem` (beside the database key, never in the data directory) on that machine. A build signed by no trusted key, with a serial not above the running one, or for another channel, is not installed. An old signed build can never replace a newer one.
   - It skips a build that failed its health check on any machine of the fleet.
   - It waits while another machine holds a live update claim, and for 2 minutes after another machine finished updating (see below).
   - It installs at most one build per gap (`min_gap_secs`, 2 min by default, an hour at most), counted from its own last update, kept or put back, so a burst of pushes restarts dined once. A build that is ready also waits while anyone typed into an attached terminal in the last 60 s (keystrokes only, not resizes), but at most `max_wait_secs` (2 min by default, an hour at most) from when it was first ready (`crates/dine/src/update/pace.rs`). The next check comes when the hold ends. `dine update --now` skips both.
   - It downloads the tarball, checks its size and SHA-256 against the signed manifest, and unpacks it to `~/.local/lib/dine-<commit>/`.
   - It claims the update, tells every reachable machine at once, and goes ahead only if no earlier claim turned up.
   - It starts `dine update-apply` in a transient systemd unit of its own (`dine-update-<commit>`), from the current build, which is known to work.
3. **`dine update-apply`** first notes every sandbox and agent (the [deploy gate](#the-deploy-gate)), then moves `~/.local/bin/dine` to the new build in one rename, runs `systemctl --user restart dined.service`, and runs the health check: within 60 s the dined on the socket must answer from the new build's binary, still answer 5 s later, and show every sandbox and agent as the gate noted them. And the app must come back: when the old dined had app WebSockets open through the sign-in proxy (LAN-open), browsers reconnect through the real proxy by themselves, and the new dined must take at least one within 90 s; refusing them (say, with a 403 the proxy cannot answer) fails it at once. With no app open there is nothing to check, and the journal says so by not mentioning it. Last, the new dined must make a sandbox: it creates one that clones a public repository (`gate::SMOKE_REPO`, so DNS and HTTPS from inside a new sandbox work), waits until it runs (at most 4 minutes), and removes it; a build that cannot fails the check and is put back. A machine whose admission has no room for one skips it and says so. `DINE_DEPLOY_SMOKE=0` turns it off. If it fails, the link goes back to the previous build and dined restarts on it, and the dined that then runs tells the owner (below). If it cannot note the sandboxes and agents first, it installs nothing and the build is not marked bad. The result goes into the machine's update history, and a failed commit is marked bad for the whole fleet. The newest three build directories are kept, always including the running one and the one before it. Its log is the unit's journal: `journalctl --user -u dine-update-<commit> -f`.

`dine app` serves the web app from inside its own binary, so it picks up updates too: once an update is installed and kept, a running `dine app` replaces itself with the new binary (within 30 s) on the same port.

### Open tabs follow the deploy

Every file `index.html` loads (the app's script and stylesheet, the theme script, and through them the fonts and the wasm client) has its content's hash in its name, under `assets/`. Those files are cached for good; everything else, `index.html` above all, is fetched again on every load (`cache-control: no-cache`). A reload therefore always gets the build being served.

On every connect and reconnect, dined's first event names its build: commit, serial, version, and the web bundle its binary carries (the hashes in its `index.html`, `crates/dine/src/web_bundle.rs`). When that is not the bundle running in a tab, the tab reads its own page again, and once its origin serves another bundle it shows a small "New version of dine" notice with Reload and a close button. The tab never reloads on its own: it reconnects to the restarted dined and keeps the open agent, its terminal, drafts and scroll. The new build loads when Reload is clicked, or on the next move to another screen in the app (as a full load of that screen) unless a form there has unsaved edits. The one exception is a dined on a higher API level than the page (`dine_proto::API_LEVEL`, raised only when an older page can no longer work with it; the page's own is `web/src/api-level.json`): the page then says so and reloads 10 seconds later. While the origin still serves the running bundle (a separately hosted app pulls on a timer), it looks again every 30 s for 10 minutes. Tabs opened before this existed reload once by hand.

### The deploy gate

A deploy or restart of dined must never disturb a running agent. Every deploy checks that it did not, and puts the previous build back when it did:

1. Before the restart, `dine deploy-check save FILE` asks the running dined for every sandbox and agent (`dine ls` as data): each sandbox's state, and each agent's status, program pid, stopped, note and stalled. It waits, up to 45 s, until each running agent's pid is known (the watchdog reports it within one pass, 15 s, after dined starts), and attaches to each running agent's terminal end to end, through dined and a new connection to its session in the sandbox as the app and `dine attach` do, to see that the session sends back its screen within 5 s. It attaches as a viewer that asks for the screen, so it types nothing and resizes nothing.
2. After the restart and the health check, `dine deploy-check compare FILE` takes the same snapshot from the new dined, waiting for its pids the same way, and exits non-zero with one line per difference.

What counts as a difference:

- a sandbox or an agent that is gone;
- a sandbox in another state (one that was creating or restarting and now runs is not a difference);
- of an agent whose program ran (in a running sandbox, not exited, not stopped):
  - another pid, or no pid reported where there was one (an agent dined already could not see before the restart, shown "unknown, checking", has no pid to compare);
  - shown exited;
  - a note it did not have (such as "it kept crashing");
  - shown stalled;
  - a terminal that attached before and does not now.

A status moving between starting, working, idle and needs input is not a difference: that is the program's own doing (it finished or began a turn), not the restart's. Agents that were exited or stopped before are only checked for being there. An agent whose program ends on its own during the few seconds of the deploy counts as disturbed and puts the build back; the next build tries again.

Where it runs:

- **Self-update**: `dine update-apply` runs both steps itself. A difference fails the health check, so the previous build is put back, the commit is marked bad for the fleet (no other machine installs it, see below), and the differences are the update's detail in `dine update --status`.
- **`scripts/deploy-receive.sh`** (ssh deploy): with dined running, it runs `dine deploy-check save` with the build it received before moving the link, and `compare` after dined comes up. A difference puts the previous release back and fails the deploy with the list. When it cannot note the sandboxes first, it installs nothing.
- **Any other deploy** (a playbook, by hand): run `dine deploy-check save /tmp/gate.json` before restarting dined and `dine deploy-check compare /tmp/gate.json` after; on a non-zero exit, put the previous build back.

**The alert.** After an update failed, for the gate or any other reason, the dined that runs (the previous build, put back) sends the owner one message: "<machine> could not update to <build>", with the reason and every difference. It is a message, so it goes to email, push and the bell unless the owner turned messages off. It is sent once per failed update (dined keeps the time of the last one it told in `update-alerted` next to the update history).

### New dine-guest reaches running sandboxes

dine-guest (each agent's terminal session server, health checks, `dine` inside the sandbox) is copied into a sandbox when it boots. A dined that starts with another build of dine-guest also copies it into every running sandbox (`daemon/rollout.rs`):

1. It waits 3 minutes after starting (`DINE_GUEST_ROLLOUT_MS`), so the deploy gate above compares every sandbox as the restart left it, then looks every 30 s.
2. `dine-guest health` says which build is installed in the sandbox (the SHA-256 of the binary; an older dine-guest does not say, which counts as old). A sandbox on another build gets the new one, written next to the old and renamed over it, so a program the old one runs never sees a half-written file.

From then on `dine` and the health checks in the sandbox, and every session started there, run the new build. A session that runs keeps the build it started with: no agent's program is ended or started again for a new dine-guest, so a fix in the session server reaches an agent when its program next starts (it is started again, or its sandbox next boots). Before, each idle agent's program was ended and started again on the new build three minutes after every upgrade, so every upgrade launched a new program for every agent. Its log: `journalctl --user -u dined | grep 'new dine-guest'`.

### One machine at a time

Machines tell each other about their updates along with the fleet log sync: each sends its own record (the build it runs, a claim while it updates, its last update, and the commits that failed on it) and the newest records it has heard from the others. A claim lasts 15 minutes, so a machine that dies mid-update holds nobody back for longer. Two machines that claim in the same instant both see both claims after the immediate sync, and only the earlier one (then the lower machine id) goes ahead. Machines that cannot reach each other at that moment cannot coordinate, and may update at the same time.

Each machine also paces itself: at most one build per gap, and not while someone is typing, for up to the longest wait (see step 2 above). `dine update --status` says which it waits for and for how long.

A build that breaks on the first machine, or disturbs its agents, is put back there and marked bad, so no other machine installs it: each machine skips a commit any machine's record marks bad. The next build on `main` supersedes it.

### Restarts keep sandboxes and agents running

Every update restarts dined; nothing about it needs to wait for sandboxes or agents:

- On SIGTERM dined refuses new sandboxes, starts and agents ("dined is restarting; try again in a few seconds"), lets each step in progress finish (a clone, a boot) for up to 60 s, saves it, and exits. `systemctl restart` returns after that.
- Every creation step is saved when done. The next dined finishes a creation where it stopped: a VM that never finished its first boot (and so may lack its secrets) is made again from the base, unfinished clones are cloned again, and an agent that never launched launches with its prompt. A project folder that is missing or empty is cloned again before any agent starts.
- Each sandbox runs in a systemd scope of its own under `dine-sandboxes.slice` (`systemd-run --scope`, with a memory limit from its size), never in `dined.service`, so a stop, crash or OOM kill of the unit never touches it, and a restarted dined adopts VMs an older dined left in its unit. If `systemd-run` cannot make a scope, dined logs an error and the unit must have `KillMode=process`. See [sandbox-units.md](notes/sandbox-units.md).
- A worker keeps the fleet's list of people in memory only, so after a restart it takes back no credential as "another person's" until the control plane's list has reached it. Before, it judged with an empty list: a sandbox a device or the orchestrator started, holding the fleet owner's own credential, lost it and was rebuilt at every update and every rollback, its agents coming back logged out (`crates/dine/tests/update_restart.rs`).
- An agent whose VM went down anyway (a crash, a host reboot) is resumed when its VM boots; one that was mid-turn is shown cut short once its session waits for input, for its owner to ask it to continue; dine types nothing into it.

### Restarts keep terminals attached

dined's listening sockets belong to systemd (socket activation): `dined.socket` holds the Unix socket of the CLI and the app (`%t/dine/dined.sock`), and with `--lan-open`, `dined-lan.socket` holds the WebSocket port 7435. Both stay open while dined restarts, so a request or attach made in between waits in the socket's queue and is answered by the next dined instead of being refused. Terminal sessions run in `dine-guest` inside the sandbox, so the app re-attaches as soon as its stream ends and repaints from the session's scrollback, losing no output (`crates/dine/tests/handoff.rs`). The web app retries a dropped terminal at once, then backs off from 250 ms to 10 s, and shows no Reconnecting banner or dot unless the drop lasts over 3 s (`web/src/link-state.ts`). An agent whose program ended is not reconnected: it shows "Agent exited (code N)" with its last output, and Restart agent and Open shell (`web/src/terminal.tsx`). dined started by hand, or by a unit without the sockets, binds them itself as before.

The unit `install.sh` writes has `KillMode=process`, `TimeoutStopSec=90` and `OOMPolicy=continue`. A unit managed elsewhere (a playbook) should match: the two socket units and `Sockets=dined.socket dined-lan.socket` (with `Requires=` and `After=` on them) in `dined.service`, as `install.sh` writes them, a `TimeoutStopSec` above 60 s, and `KillMode=process` as a second guard for VMs started by an older dined, which are still in the unit's cgroup until they next boot.
What a deploy must never do is in [sandbox-units.md](notes/sandbox-units.md#what-a-deploy-must-never-do).

A new build's sandbox base image, when its recipe changed, is built in the background as soon as the new dined starts on a machine that has sandboxes (a sandbox started meanwhile waits for it); elsewhere the first sandbox builds it. `dine setup` builds it by hand.

## `dine update`

| Command | What it does |
| --- | --- |
| `dine update` or `dine update --status` | What the machine runs, the last check and what it found, what it is waiting for, its update history, and the other machines. |
| `dine update --now` | Checks now and, if a newer build is available and no other machine is updating, starts installing it, even when paused. |
| `dine update --pause` / `--resume` | Keeps checking but installs nothing, or starts installing again. |
| `dine update --enable` / `--disable` | Turns self-update on or off. Off by default. From another computer only `dine update --enable --on <machine>` (a device may turn updates on and resume them, never off or paused); everything else only at the machine. |
| `dine update --channel edge\|stable` | Every passing commit on `main`, or tagged releases only. Switching from edge to stable installs nothing until a stable build is newer than the running one. |
| `dine update --every 2m` | How often to check (default 2 min, at least once a minute). |
| `dine update --gap 2m` | The least time between two updates of this machine (default 2 min, 1 min to 1 h). |
| `dine update --max-wait 2m` | The longest a ready build waits for terminal typing to pause (default 2 min, 1 min to 1 h). |
| `dine update --cred NAME` | The stored credential whose value is the GitHub token that reads the releases (`none` for a public repository). |
| `dine update --repo owner/name` | Where the releases are (default `aktech/dinery`). |

The settings are in `~/.local/share/dine/update.json`, the history in `update-state.json` next to it. Settings > Machines shows each machine's update line, with Check now, and Resume when the machine's updates are paused. Changing the settings, pausing and turning updates off are for the owner at the machine only: the settings name a credential and where it is sent, and a lost device must not be able to stop fixes from installing. A device may turn updates on, resume them and check now, which can only install signed builds; each such change is sent to the owner as a message.

## Turning it on for the existing fleet

Each machine must have dine where `install.sh` (or `scripts/deploy-receive.sh`) puts it: `~/.local/bin/dine` a link to `~/.local/lib/dine-<release>/dine`, and dined running as the systemd user unit `dined.service`. `dine update --status` says "Cannot update itself" when the layout is different.

1. **Once, the release signing key.** From a checkout of the repository, with `gh` signed in as a repository admin:

   ```sh
   scripts/release-key.sh
   ```

   It sets up the `release` environment ([The signing key](#the-signing-key)), makes a P-256 key pair, pipes the private key straight into that environment's `DINE_RELEASE_SIGNING_KEY` secret (never written to disk or printed), adds the public key to `crates/dine/release-key.pem`, commits and pushes. Until the key is there and nowhere else, every push's CI run fails at `release-guard`, saying why, and publishes nothing, so no machine updates (each one's `dine update --status` says its channel is behind when a machine of the fleet runs a later build). The push it makes is the first build that trusts the key, and CI publishes it as `edge`.
2. **Once, a read-only token** (while the repository is private): a fine-grained GitHub token for this repository only, with the "Contents: Read-only" permission (Settings, Developer settings, Fine-grained tokens).
3. **On each machine, one last time by the old path**, install that first build (the current playbook deploy, or `scripts/deploy.sh`), or give the machine the new public key the script printed (as in [Rotating the key](#rotating-the-key)) and run `dine update --now`. This step is needed only this once: the key that signed builds before was a repository secret, which cannot be read back to move into the environment, so the first key there is a new one that no build out yet trusts. Later rotations keep every machine on `edge` updating on their own (a machine on `stable` needs a release tagged after the new key's commit first). Then:

   ```sh
   dine cred add dine-releases --env DINE_RELEASES_TOKEN --host api.github.com   # paste the token
   dine update --enable --cred dine-releases
   dine update --now
   ```

   A credential with this variable is not given to sandboxes unless you grant it. `dine update --now` says "up to date" when the machine already runs the newest edge build.
4. Stop the per-push deploy (the watcher that runs the playbook on every push). With self-update each machine takes the newest build at most once per gap, so a burst of pushes restarts dined once, not once per push, one machine at a time.

### The signing key

Whoever can read `DINE_RELEASE_SIGNING_KEY` can install code on every machine with self-update on, so it is kept where only `main`'s own workflow code reaches it:

- It is a secret of the `release` GitHub environment, not of the repository. A repository secret is readable by a workflow on any branch, so before signing, the `release-guard` job of `ci.yml` and `release-sign.yml` checks that it cannot read the key and that the environment lets exactly one branch deploy, `main` (`scripts/release-guard.sh`). If either is not so, nothing is signed or published and the run fails, saying why: a run that stayed green while publishing nothing once left every machine on its last build for a day without anyone noticing. `scripts/ci/signing-jobs.py` (in CI's `scripts` job) fails if a workflow job reads the key outside that environment, without waiting for the guard, or in a workflow a tag starts.
- `edge`: CI's `publish` job signs each push to `main` that passed.
- A tag ruleset (`release tags`, made by `scripts/release-key.sh`): only admins create `v*` tags, and none is ever moved or deleted. `release-guard` refuses to sign without an active one, and `release-sign.yml` refuses a tag that ran `release.yml` at another commit before. `release.yml` restores no Actions cache of the toolchain or of compiled code: a cache is shared by every run of the same ref, so a tag first pushed on a side branch could leave one for the real run.
- `stable`: `release.yml` runs the tag's own code, so it never holds the key. When it has published the release it starts `release-sign.yml` on `main`, which signs only if the tag's commit is in `main`'s history (`scripts/release-ancestry.sh`) and the files are the ones that tag's passed `release.yml` run built. It makes `install.sh` and `SHA256SUMS` again from them (`scripts/release-sums.sh`), checks the release holds the same, and signs `SHA256SUMS` too (`SHA256SUMS.sig`), which the website requires before it serves `install.sh`. A tag pushed on a side branch gets no signature and no serial ahead of `main`, and the website's install command does not serve its installer.
- So anyone who can push to `main` can still ship a signed build. These settings are the owner's, in the repository's settings; dine's workflows do not change them:
  - **Branch protection or a ruleset on `main`** (pull requests with review, no force push), if pushes to `main` should need a second person.
  - **Required reviewers on the `release` environment**, if each signing should wait for a person's approval (every `edge` build would then wait too). `release-guard` mentions when there are none.
  - **Immutable releases**, so a published release's files cannot be replaced (the website checks `install.sh` against the signed `SHA256SUMS` either way).

### Rotating the key

Run `scripts/release-key.sh` again. A machine installs only a build signed by a key it already trusts, and `edge` holds only the newest build, so the order matters: the script first pushes the new public key (added to `release-key.pem`, the old one kept), waits until CI has published that build signed by the current key, asks you to confirm every machine runs it (`dine update --status` on the control plane lists each machine's build; a machine on `stable` gets it only from a release tagged after it), and only then stores the new key. It runs only on `main`, waits for a published build that contains the key's commit (not just a later serial), and stops if it cannot tell whether the environment holds a key already. Storing it first would sign the build that first trusts it with a key no machine trusts yet, and every machine would stay on its last build. Remove the old key from `release-key.pem` after every machine has updated. A machine can also trust a key before any build does: put the PEM in `~/.config/dine/update-keys.pem` (in the data directory, `~/.local/share/dine/update-keys.pem`, for builds before serial 368).

## A separately hosted web app

The web app embedded in `dine` updates with it. A web app served by nginx or any static host pulls the same signed builds with `scripts/web-pull.sh`:

1. Copy `scripts/web-pull.sh`, `scripts/deploy-receive.sh` and `crates/dine/release-key.pem` into one directory on the web host. Put the read-only token from step 2 above in a file only that account can read.
2. Run it every few minutes from a systemd timer or cron, as the account that can write the web root:

   ```sh
   DINE_DEPLOY_WEB=/srv/dine-web DINE_PULL_TOKEN_FILE=$HOME/.dine-releases-token /opt/dine-pull/web-pull.sh
   ```

Serve `/assets/` with `cache-control: public, max-age=31536000, immutable` and everything else with `cache-control: no-cache`, as `dine app` does, so open tabs can follow a deploy (above). For nginx, in the site's `location /assets/` and `location /` blocks respectively:

```nginx
add_header Cache-Control "public, max-age=31536000, immutable";
add_header Cache-Control "no-cache";
```

It installs nothing unless `dine-update.json` is signed by a key in `release-key.pem`, its serial is newer than the installed one (kept in `~/.dine-web-build`), and the web tarball matches the signed SHA-256. The app's files then replace the web root's; `config.json` stays. It needs `curl`, `jq`, `openssl`, `sha256sum` and `base64`. `DINE_PULL_CHANNEL=stable` follows tagged releases. A Docker Compose setup can run the same script in its own container on a schedule, with the web root as a shared volume.

## Pushing from CI instead (fallback)

`scripts/deploy.sh` still installs a build over ssh, with `scripts/deploy-receive.sh` as the deploy key's forced command on each host, and checks that each host then runs it. Each host runs the [deploy gate](#the-deploy-gate) around its restart. CI no longer runs it. A host whose connection goes dead is noticed by ssh's keepalives within a minute, and one that takes longer than `DEPLOY_HOST_TIMEOUT` seconds in all (default 240) is cut off; either fails the deploy naming the host instead of hanging. `scripts/deploy.test.sh` runs both against local directories, together with `release-manifest.sh` and `web-pull.sh`, in the `rust` CI job.

## Releasing a version

A tag `v<version>` runs `.github/workflows/release.yml`, which publishes the GitHub release `v<version>` with:

- `dine-<version>-x86_64-linux.tar.gz`: dine and the x86_64 guest, built on Ubuntu 24.04, so they need glibc 2.39 or newer.
- `dine-<version>-aarch64-macos.tar.gz`: dine for Apple-silicon Macs and the arm64 guest, built on a GitHub-hosted `macos-15` runner.
- `dine-<version>-arm64.dmg`: the Mac app ([desktop.md](desktop.md#mac)), ad hoc signed.
- `dine-web-<version>.tar.gz`, and the same files as the image `ghcr.io/aktech/dinery-web:<version>`.
- `install.sh`, with the SHA-256 of both dine tarballs written in: the one installer for Linux and Macs. Publishing the release runs `pages.yml`, which copies it to `https://dinery.aktech.app/install.sh` after checking it against `SHA256SUMS` (`scripts/site-installer.sh`), so the short install command installs this release on either.
- `SHA256SUMS`, listing every file above.
- A build provenance attestation for each file (only while the repository is public).
- `dine-update.json`, the signed manifest the `stable` channel installs, added a few minutes later by `release-sign.yml` from `main` when the signing key is set up ([The signing key](#the-signing-key)). It names the Linux tarball and the web tarball: self-update is Linux only, a Mac runs `install.sh` again. A tag whose commit is not on `main` fails the run.

The Linux desktop app (`.deb`, AppImage) is not in the release: `scripts/build-desktop.sh` builds it inside a microsandbox VM, which the release runners do not set up.

The release is created last, so a failed run publishes no release (the web image may already be pushed; a re-run overwrites its tag).

### Releasing 0.2.0

The version is already 0.2.0 in `Cargo.toml`, `desktop/Cargo.toml`, `desktop/tauri.conf.json` and the iPhone app; the workflow fails when `Cargo.toml` or `desktop/Cargo.toml` differs from the tag.

1. **Optional, once: the release signing key**, for `dine-update.json` (self-update's `stable` channel and `scripts/web-pull.sh`). Without it the release has no `dine-update.json` and `release-sign.yml` says why. It commits the public key, so do it before tagging:

   ```sh
   scripts/release-key.sh   # needs gh signed in as a repository admin; sets the release environment's DINE_RELEASE_SIGNING_KEY secret
   ```

2. **The changelog.** In `CHANGELOG.md`, rename `## [Unreleased]` to `## [0.2.0] - <the date you tag, YYYY-MM-DD>`, add an empty `## [Unreleased]` above it, and change the links at the bottom to:

   ```
   [Unreleased]: https://github.com/aktech/dinery/compare/v0.2.0...HEAD
   [0.2.0]: https://github.com/aktech/dinery/compare/v0.1.3...v0.2.0
   ```

   Commit and push to `main`.

3. **Tag and push** the commit the changelog is in:

   ```sh
   git pull origin main
   git tag -s v0.2.0 -m "dine 0.2.0"
   git push origin v0.2.0
   ```

4. **Watch the run:**

   ```sh
   gh run watch -R aktech/dinery "$(gh run list -R aktech/dinery --workflow release.yml -L 1 --json databaseId -q '.[0].databaseId')"
   ```

5. **Check what it published**, in an empty directory:

   ```sh
   gh release download v0.2.0 -R aktech/dinery
   sha256sum -c SHA256SUMS                                  # every file: OK
   grep -E '^(VERSION|DINE_SHA256|DINE_MACOS_SHA256)=' install.sh   # 0.2.0 and two checksums, neither empty
   gh attestation verify install.sh --repo aktech/dinery
   curl -fsSL https://dinery.aktech.app/install.sh | grep '^VERSION='   # VERSION=0.2.0, once the release's pages run has deployed
   ```

   Then update the note at the top of [install.md](install.md), which describes `main` only until this release exists.

If a job fails for a reason outside the code, re-run the failed jobs from the run's page. If the code must change, delete the tag (`git push origin :refs/tags/v0.2.0` and `git tag -d v0.2.0`), fix `main`, and tag again.

## CI

- A newer push to the same branch or pull request cancels the run it supersedes (`concurrency`), so a slow runner never builds up a queue; on `main` the newest commit is the one published.
- `changes` decides which suites a change needs, with a few API calls: a change under `web/` alone skips the Rust suite, a docs-only change skips both. Changes to `crates/dine-proto`, `crates/dine-web`, `Cargo.lock`, the toolchain or the workflows run both.
- Linux jobs run on GitHub's hosted `ubuntu-24.04` runner (ci's `arm-linux` on `ubuntu-24.04-arm`) and Mac jobs (`macos.yml`, `ios.yml`, `release.yml`, never `ci.yml`) on `macos-15`, in this repository and in a fork, so a fork's CI runs with nothing to set up. A fork publishes nothing until it runs `scripts/release-key.sh` for itself.
- The `LINUX_RUNNER` repository variable, when set, names the runner label the Linux jobs of `ci`, `chaos`, `pages` and `release` use instead (for example a larger GitHub-hosted runner). `e2e-fresh` and `quickstart` always use a fresh `ubuntu-24.04`. Do not point it at a self-hosted runner while the repository is public: pull requests from forks would run their code on it.
- Every job has a timeout. npm's download cache and the Cargo caches are kept between runs.

## The control plane

The fleet's state (credentials, connectors, profile, notification and mail settings, Pi's models, schedules, workflows) is kept on one machine, the control plane: the first machine unless another took it. Setting it up needs only dine:

```
dine machine set --control-plane              # on the machine that should hold it
dine machine set --control-plane --to NAME    # then on the current control plane
dine machine check                 # on any machine: what is there, what is missing
```

The first command makes the database key (`~/.config/dine/db.key`, 0600, outside the data directory), writes `~/.config/systemd/user/dined.service.d/control-plane.conf` with `LoadCredential=dine-db-key:<that file>`, reloads systemd and restarts dined in the new role. On the first machine of an existing fleet, dined makes the key file on its own at its first start after the update, and `dine machine set --control-plane` adds the drop-in. Back up the key file: without it the credentials cannot be read. A worker makes a key file of its own the first time it keeps a sealed copy of its sandboxes' credentials; losing it only means that, after a restart, it waits for the control plane as before. On its first start the control plane takes in every machine's old JSON state and has each delete it. [control-plane.md](control-plane.md) has the details and what happens when the control plane is down.

## Backing up and restoring a machine

Every private key a machine keeps in its data directory (`~/.local/share/dine`) is sealed under its database key (XChaCha20-Poly1305, bound to the file's path): its iroh identity (`identity`), the LAN gateway's key (`lan-gateway`), the placeholder key (`service-key`), the Chrome proxy's key (`chrome-proxy-key`), and the TLS keys under `service-tls/`, `guard-tls/` and `connect-callback/`. A file an older dine left in the clear is sealed in place once the new build has run 15 minutes (`DINE_SEAL_AFTER_MS`): an update that fails its health check within that time puts the previous build back, which reads only the clear files. Going back to a build from before sealing by hand after that leaves it unable to read its identity. The key itself is never in the data directory: systemd hands it over (`$CREDENTIALS_DIRECTORY/dine-db-key`), else it is `~/.config/dine/db.key` (0600), made at the first start.

So a copy of the data directory alone opens nothing and cannot connect as the machine: dined started on it refuses, naming the identity and the key.

- **Back up the key apart from the data.** Copy `~/.config/dine/db.key` (or the file systemd's `LoadCredential=` names) to somewhere a backup of the home directory does not reach, such as a password manager. A backup of the whole home directory that holds both is as good as the machine's keys.
- **Restore:** put the data directory back, put the key file back at the same path, start dined. It starts as the same machine, with the same identity, sandboxes and (on the control plane) credentials.
- **Lost key:** the machine cannot be itself again. On a worker, move `~/.local/share/dine/identity` aside, start dined (it makes a new identity) and add it to the fleet again with `dine join`; its old sandboxes' credentials come from the control plane again. On the control plane, the sealed credentials are lost with the key: add them again.
- **Keeping the key off the disk in the clear:** systemd can hand dined an encrypted credential instead (`LoadCredentialEncrypted=dine-db-key:<file made by systemd-creds encrypt>`, sealed with the host's key and its TPM2 where there is one); dined reads it the same way. This is not set up by dine and was not tried on the fleet's hosts; a user unit needs a systemd that supports encrypted credentials for user services.

## Settings of each machine

A build holds nothing about one deployment. The hosts a machine's sandboxes may reach on its own network, its memory ceiling and stall window are kept by that machine's dined and set at run time, with `dine machine set` on it or in the app under Settings > Machines; Pi's models are the fleet's, kept on the control plane. An update keeps them, and keeps the update settings. See [agents.md](agents.md#pi).

## Sandbox services across a restart

A deploy restarts dined; a sandbox's calls to its clusters, clouds and databases (ports 7480 to 7484) never fail because of it.

- The ports are held by a keeper in the sandbox (`dine-guest services keep`), started detached so it outlives dined. dined only attaches a pipe to it (`dine-guest services attach`). A connection made while no dined is attached is accepted and waits, up to 30 s, for the next one.
- On SIGTERM dined detaches first (new connections wait in the sandbox), answers each HTTP call still open with `Connection: close`, closes connections still idle after 3 s, and waits at most 10 s for the rest. A Postgres session or a long `kubectl` watch open at that moment is cut: its state lives in the dined that stops.
- A restarted worker attaches at once, before it has the credentials. It asks the control plane for them right away, then every 100 ms doubling to 2 s, and each sandbox's services and SSH relay take them as they come; calls made meanwhile wait.
- A call that still cannot be served after 30 s (the control plane is down) is answered in its own protocol with the reason and "try again in a moment": a Kubernetes `Status`, an AWS error, a JSON body for the GCP and Azure endpoints, a Postgres FATAL 57P03.
- No credential leaves dined: the keeper holds sockets and carries bytes, as the old relay did. Credentials are not handed from the old dined to the new one; the new one asks the control plane.
- A sandbox still running a dine-guest from before keepers keeps the old relay (and the gap on restart) until it next boots, when it gets the current dine-guest.
- SSH logins and `dine` in the sandbox still go through relays that end with dined: a login started during the restart gap fails, and one open at the restart is cut.

