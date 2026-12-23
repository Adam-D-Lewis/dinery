# Changelog

All notable changes to dine are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/). Every passing commit on `main` is also published as an `edge` build ([docs/deploy.md](docs/deploy.md)); this file lists tagged releases and what is on `main` since the last one.

## [Unreleased]

### Added

- **Each new agent reaches only its own repositories on GitHub.** An agent given the fleet's GitHub App connection gets a token limited to the repositories it starts on, enforced by GitHub. Give it read-only or chosen permissions, more repositories, or all of them with `dine new --github`, `--github-repo` and `--github-all-repos`, or under **GitHub access** in New agent; `dine connect github limit --access` limits a connection's permissions ([docs/connectors.md](docs/connectors.md#github)). Schedules (which take the same flags and have the same field) and `dine handoff` are limited the same; a run that starts without a credential now says so. **Changed:** all of these used to reach every repository the connection does. Update workers along with the control plane.
- `dine artifact publish report.pdf`: an agent hands over a PDF. Its page in the app says it is a PDF and offers **Download**; the PDF itself, which can carry scripts, is never shown inside the app.
- `dine machine set --setup-script FILE` adds your own tools to every new sandbox: dine runs the script as root in a copy of the base image, in a microVM with no credential or folder of yours, and new sandboxes start from the result once it builds ([docs/setup-script.md](docs/setup-script.md)). It builds again when the script changes or an update changes the base; when a build fails, its output is shown and new sandboxes keep the last image that worked. Only the owner at the machine sets it; bare sandboxes stay on the plain base; `none` removes it. microVM machines only.
- Profile > Devices shows when each device was last used, on which machine and how ("Last used 3 min ago on studio, through the relay"; the exact time on hover or a long press), "Never used" and "This device", most recently used first, with an icon for each kind (phone, browser, CLI, LAN gateway). Only owners see when devices were used. `dined` keeps it in memory and saves it once a minute, in a file of its own beside the control plane's database (`devices` in docs/api.md).
- Experimental, behind `DINE_GVISOR_CREDS=1`: gVisor sandboxes (Linux machines without KVM) can be granted header credentials (GitHub, the agents' keys, `dine cred add ... --host`). Each sandbox's only way out is microsandbox's own proxy, run by dine in a new program beside it, `dine-net`, so the sandbox holds only placeholders, as on a microVM.

### Fixed

- An agent's terminal in the app is as you left it when you come back to its browser tab: at the same line, with only what is new sent. Before, each return cleared it and sent the whole conversation again (up to 2 MiB), which ran past from its start. An agent that already runs gets this once its sandbox restarts, as after a pause.
- A terminal whose link was slower than the agent's output for a while stood still for good, though typing still reached the agent, until its tab was left and opened again. Now it catches up by itself.
- A link in a published HTML document whose address the sanitiser removes (`data:`, `javascript:`, a file beside the page) shows as plain text, and `dine artifact publish` lists each such address on stderr so the agent can fix it. Before, it kept the link's look, did nothing when clicked, and nothing said so.
- A document's images show one by one as they arrive, each in a placeholder until then. Before, over a slow connection (any connection through a relay) every image showed as broken until the last had arrived, and all stayed broken if one failed. Now one that fails is tried again, then says it did not load with a Retry, and the others show. **Download .html** waits for the images and keeps them all, or names the missing ones and saves nothing; before, it saved a file whose images were missing for good.
- The link `dine artifact publish` prints opens the document from another device. Before, it was always `http://127.0.0.1:7433/artifacts/<id>` unless `DINE_APP_URL` was set, and a click on it in the agent's terminal opened a preview of port 7433 in the sandbox, where nothing listens. Now it names the address `dine lan-app on` serves the app at when no `DINE_APP_URL` is set (the call approval link and email links too), and a click on a document's link in a terminal opens its page in the app, on whichever device shows it.
- `dine unmount` left the sandbox failed with its agent stopped ("restore requires destination bindings for: mount /mnt/share"). A snapshot of a sandbox's disk records each mounted folder and msb refused to boot it without them; dine now tells msb that a folder missing from the sandbox's settings was taken out on purpose. The sandbox restarts without the folder and its agents resume, also for the last folder, a read-only one, one removed mid-turn, and one removed while the sandbox was stopped.
- A machine that joins a fleet with `dine join` restarts as a worker at once. Before, a machine used on its own first kept serving its own credentials (`dine cred ls`, grants, new agents) until its next restart, and its old credentials never reached the control plane.

## [0.2.1] - 2026-12-16

### Added

- `dine update --enable --on <machine>` (and `--disable`) from any device of the fleet and the app. The credential, repository and API builds are read with stay settable only at the machine.
- `dine new --cred` and `dine cred grant` from the CLI or a device can give a sandbox the owner's own sign-ins (such as a Google connection made in the app) when exactly one person has the owner role.

### Security

- The key exchange is post-quantum (X25519MLKEM768 offered first) on dined's TLS and on the iroh link between devices and machines, in the browser too; the relay fails closed.
- Only the fleet's devices act for the owner person: schedules and agents started by agents run as the machine and no longer reach the owner's own credentials.

### Fixed

- `dine send --now` to a paused sandbox woke it and typed the message into the agent's program while it was still starting: the text could land in the input box without being submitted, yet the message showed as read. A message is now typed only once the agent waits for input or is mid-turn (never into a program still starting, after a pause, a restart or a move onto a new dine-guest), and counts as read only once a turn starts or ends after it was typed, not on any change of status.
- After dined restarted (an update, a crash), sandboxes whose VMs had gone down were refused for memory and left failed, although the machine had room: each counted every other down sandbox at its full size before any of them booted. A sandbox whose VM is down now holds no memory until admission takes its boot, and one that must come back but finds no room waits, shown restarting, and starts as soon as memory frees.
- A sandbox could show as failed while `dine logs` said it had not failed. Two ways of failing kept no failure log: a VM that went down too often in 30 minutes, and a sandbox the dined that came back after a restart or update could not start (such as no memory to back it). Both now keep the log with the reason, as every other failure does.
- A sandbox holding a GitHub credential failed to start again (after a pause, a restart or a grant) once something in it had run `gh auth setup-git`, with "Use a regexp, --add or --replace-all to change credential.https://github.com.helper". dine now replaces every helper for github.com with its own at each start, and git refusing to set it no longer fails the start.
- Self-update no longer put the previous build back after a restart because an agent dined could not see yet had "lost" its program.
- Without a GitHub token (60 calls an hour), one update check no longer held every later GitHub call for the hour.
- Checkpoints save work where git refuses unnamed bare repositories, and a sandbox file that is not a git bundle is rejected.
- Sandboxes get the git identity git itself uses.
- The Gmail connector says that `gmail.modify` can send email.

## [0.2.0] - 2026-12-11

### Getting ready to open source

- Docs a newcomer needs: an install guide ([docs/install.md](docs/install.md)), self-hosting a single machine or a fleet ([docs/self-hosting.md](docs/self-hosting.md)), the security model for operators ([docs/security.md](docs/security.md)), a contributing guide that works on a fresh machine, and this changelog.
- Security reports go through GitHub's private vulnerability reporting.

### Added since 0.1.3

- **Fleet control plane:** one machine holds the fleet's credentials, profile, schedules and workflows in a SQLite database with every secret sealed under a key kept outside the data directory; workers fetch only what their sandboxes are granted ([docs/control-plane.md](docs/control-plane.md)).
- **Self-update:** CI can sign every passing commit on `main` and publish it as `edge`, and machines verify the signature, install one machine at a time, check that no agent was disturbed, and roll back otherwise ([docs/deploy.md](docs/deploy.md)). It needs the project's release signing key, which has not been made yet.
- **Moving work with nothing installed:** Resume on my computer shows one line, `curl -fsSL https://<app>/handoff/<code> | sh`, that streams the pack over HTTPS; `curl -fsSL https://<app>/handoff | sh` sends a clone's work and conversation to a new sandbox after you approve its code in the app (OAuth 2.0 device grant). Packs leave out the history the other side has: 151 MB to under 1 KB for a large repository ([docs/work-handoff.md](docs/work-handoff.md)).
- **Fixed:** the pack the resume line runs failed on macOS with a syntax error near `;;`: macOS `sh` (bash 3.2) cannot parse a `case` pattern without its leading `(` inside `$(...)`. CI now parses every script a person's computer runs in bash 3.2.57 and dash.
- **Fixed:** the handoff line from a clone of a private repository with an SSH remote started a sandbox that could not fetch the history, and printed success anyway. The line now asks the remote over HTTPS, with no sign-in, which branches it shows anyone; the pack leaves out only those, and sends the whole history when it shows none. It prints the sandbox's steps until the agent runs, and exits non-zero with the reason when the sandbox fails.
- **Fixed:** an agent started from the handoff line with "default credentials" off had no model sign-in ("Not logged in"). It now always gets the sign-in `dine new` would give it, through the proxy; the switch, now worded as service credentials (GitHub, clouds and others), governs the rest.
- **Fixed:** an agent's terminal in the app could show a broken screen (a status line drawn over the input box, words split at the edges) while the agent's own screen was fine. Every viewer of an agent shares one terminal size: a phone opening the agent resized it, and the desktop kept drawing at its own width; a reattach replayed output written at old widths at the new one. The session now tells every viewer each size in line with its output and replays history at the sizes it was written at; the viewer that types, taps, focuses or attaches last sets the size, as in tmux.
- **Self-hosted relay** with `dine relay enable`, admitting only fleet members ([docs/relay.md](docs/relay.md)).
- **gVisor backend** for Linux machines without KVM.
- **Credentials without secrets in the sandbox** for more services: connectors for GitHub, Google and Cloudflare; AWS, Google Cloud and Azure; Kubernetes clusters; PostgreSQL databases; SSH keys; Chrome profiles signed in through a cookie proxy ([docs/connectors.md](docs/connectors.md), [docs/cloud.md](docs/cloud.md), [docs/kubernetes.md](docs/kubernetes.md), [docs/databases.md](docs/databases.md), [docs/ssh-keys.md](docs/ssh-keys.md), [docs/browser-profiles.md](docs/browser-profiles.md)).
- **Schedules, workflows and delegation:** agents on a cron, saved agents with locked settings, and agents that start agents ([docs/schedules.md](docs/schedules.md), [docs/workflows.md](docs/workflows.md), [docs/delegation.md](docs/delegation.md)).
- **More agents:** Pi, Gemini, OpenCode, Aider, Antigravity, Cursor, Amp, Copilot, Qwen and Kimi beside Claude Code and Codex, and bare agents with none of your profile ([docs/agents.md](docs/agents.md), [docs/bare.md](docs/bare.md)).
- **Notifications** by email, Web Push and the app's bell; **people and roles** behind a sign-in proxy ([docs/notifications.md](docs/notifications.md), [docs/users.md](docs/users.md)).
- **Linux desktop app** (Tauri) ([docs/desktop.md](docs/desktop.md)).
- **Releases for Apple-silicon Macs:** each release carries dine for `aarch64` macOS and the Mac app as a `.dmg`, and its one `install.sh` installs on Linux and on Macs ([docs/macos.md](docs/macos.md), [docs/deploy.md](docs/deploy.md#releasing-a-version)).
- **Artifacts**, **phone calls** an agent places after you approve them, **voice**, **pausing idle sandboxes**, file drop, live resize and host usage ([docs/artifacts.md](docs/artifacts.md), [docs/calls.md](docs/calls.md), [docs/voice.md](docs/voice.md), [docs/pause.md](docs/pause.md)).

### Changed since 0.1.3

- Devices sign in by being added at a machine (`dine device add`); pairing links and Google sign-in are gone.

### Security since 0.1.3

- Google Antigravity (`agy`) is Google's own build from Google's storage (1.5.21, checked against the SHA-512 Google's updater publishes), in the base image, instead of a GitHub release installed in each sandbox. `scripts/agy-pin.py` finds and checks the next build to pin ([docs/agents.md](docs/agents.md#google-antigravity)).
- Findings of the November 2026 review fixed, among them: a compromised worker can no longer read every credential of the fleet, a stolen data directory no longer opens any secret, credentials are swapped only into their named header, and credential-minting calls to AWS, Google Cloud, Azure, Cloudflare and Kubernetes are refused ([docs/notes/security-review-2026-11.md](docs/notes/security-review-2026-11.md)).

## [0.1.3] - 2026-11-21

### Changed

- Release builds attest their provenance only when the repository is public.

## [0.1.2] - 2026-11-21

### Changed

- The release workflow installs Docker and the GitHub CLI only when the runner lacks them.

## [0.1.1] - 2026-11-21

### Changed

- CI and releases run on self-hosted runners.

## [0.1.0] - 2026-11-21

First release.

### Added

- `dine new` runs an agent (Claude Code, Codex or any command) in a persistent terminal inside a microVM sandbox.
- The web app signs in once over iroh and shows every agent's terminal; previews open any sandbox port from the app or the desktop.
- Change a running sandbox's credentials, network, mounts and resources; add projects and agents to it.
- `dine invite` and `dine join` add machines to a fleet.
- Web Push when an agent needs input, finishes or exits.
- Watch and click the sandbox's Chrome from any screen.
- A one-command installer with pinned, checksummed downloads.

[Unreleased]: https://github.com/aktech/dinery/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/aktech/dinery/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/aktech/dinery/releases/tag/v0.2.0
[0.1.3]: https://github.com/aktech/dinery/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/aktech/dinery/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/aktech/dinery/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/aktech/dinery/releases/tag/v0.1.0
