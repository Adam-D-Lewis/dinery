# dine

Spin up any coding agent in a sandbox in seconds, on any machine, and control it from any screen.

## Goals

1. **One step to a running agent.** `dine new <github url | empty> --agent <claude | codex | any command> "prompt"` (or one tap in the app) gives a sandbox with the agent working in seconds.
2. **Runs anywhere.** A small server (`dined`) on every machine: a laptop, a Linux server or VM, any cloud VM, macOS. One machine is enough. Agents keep running when every client is off. The user picks where a new agent runs from the app.
3. **Controlled from anywhere.** One app on iPhone, macOS, Linux and the browser shows every agent on every machine in one list. Link the app once; new machines and agents appear without linking again.
4. **Any harness.** The agent is a command in a persistent terminal. Claude Code and Codex are presets, anything else is a command line.
5. **Live sandbox changes.** Add or remove repos, files, packages, credentials and ports in a running sandbox without restarting it or the agent. Drag files in and out from any screen.
6. **See what runs inside.** Every port a sandbox serves shows up as a URL the user opens from any screen, secured by the same pairing (never public, never unauthenticated). Each sandbox can run a real Chrome that the agent drives and the user watches and clicks from the app.
7. **Everything inside the sandbox.** The agent, its tools, dev servers, browsers and builds all run inside the sandbox. Nothing the agent runs touches the host.
8. **Changed from outside.** An orchestrator outside the sandbox (the app, the CLI, or another agent through the API) can change a running sandbox: grant or revoke permissions and credentials, allowed network destinations, mounts, packages, ports, resources. The agent inside cannot change its own permissions.
9. **Many projects in one sandbox.** A sandbox holds a workspace of several directories and repos worked on together; add or remove them while it runs.

## Requirements

- Dead simple is the top requirement: every flow (install, add a machine, start an agent, open a URL, change a permission) is one command or one tap.
- One sandbox per workspace; a workspace may opt out and run directly on the host as an unprivileged user.
- Real credentials never enter the sandbox. Git hosting works through placeholder injection. An account (e.g. work or personal) is chosen per agent.
- Every agent gets the user's git name and email, and the same agent instruction files, skills and memory on every machine.
- A project may combine several repos.
- Live status per agent: working, idle, needs input. Notifications when an agent needs input or finishes.
- Terminals survive client disconnects. Agents resume their last session after a machine reboot.
- Diffs and commits viewable per agent.
- Starting, changing or adding agents never stops running ones.
- Open source, permissive license. No telemetry, no accounts, no third-party services; all data stays on the user's machines.
- All traffic between machines and clients is end to end encrypted; relays see only ciphertext. No open ports needed.
- Installed and updated by one declarative command per machine. No manual steps.

## First version

- `dined` on two Linux hosts, using microsandbox VMs.
- App on iPhone (home-screen web app) and in the desktop browser.
- Claude Code and Codex from a GitHub URL or an empty repo.
- Web app preview and terminal, status, notifications.

## Later

- Native desktop clients, in-sandbox Chrome streaming, live file drag and drop, AWS credentials, resource limits, multiple users.

## Decisions from research (Nov 2026)

- **Build from scratch.** Paseo (Apache-2.0) is the closest tool: daemon per machine, many agents, native apps, pair once by QR. It lacks sandboxes, phone browser, phone preview, multi-repo, non-Expo push; every client gets full shell rights, no password by default, pairing cannot be revoked, direct links are unencrypted; one maintainer, PRs closed by default. Copy its ideas, not its code.
- **Sandbox:** microsandbox (libkrun) on Linux with KVM, macOS Apple Silicon, Windows (preview). Linux without KVM (most cloud VMs): gVisor. Else run as an unprivileged user. CPU and RAM change live; new ports, secrets and volumes need a fast restart that resumes the agent session. One workspace dir per project holds repos.
- **Credentials:** placeholder in the sandbox, host swaps the real value only for allowed hosts. gVisor fallback needs dined's own HTTPS proxy doing the same. Use long-lived tokens (`claude setup-token`, API keys, PATs) so OAuth refresh never lands a real token in the guest.
- **Connectivity:** iroh. Identity is a keypair, no accounts, end to end encrypted, direct about 90% of the time, otherwise relay. dine runs default relays, `--relay` to self-host. Pair once: a signed fleet list of machine and client keys; `dine invite` adds a machine, clients learn it on next connect. Browsers can only use the relay path (no UDP).
- **Clients:** one TypeScript web app, installable on iOS (home screen), Android and desktop browsers; Tauri 2 desktop later. xterm.js terminal. dined sends Web Push itself (iOS 16.4+ home-screen apps), no Apple account, no third-party push. Reconnect on foreground (iOS WebSocket resume bug).
- **Agent status:** per-agent hooks first; plain terminal activity for anything else. Never a status sequence in terminal output (OSC 7501): any text the agent shows could carry one. Store each agent's session id and resume after reboot (`claude --resume`, `codex resume`).
- **Browser:** headful Chromium in the sandbox, agent drives it via Playwright MCP `--cdp-endpoint`; user watches via CDP `Page.startScreencast` relayed by dined, input sent back over CDP. Full-desktop mode later via neko.
- **Previews:** dined forwards sandbox ports through the encrypted link; clients open them as tappable links, behind the same pairing.
- **Install:** `curl | sh` (PowerShell on Windows) with pinned versions, checksums and signatures; installs a systemd/launchd service; prints QR, deep link and text code. Homebrew, apt, winget, Nix later.
- **Cloud machines:** bring your own machine in v1; `dine machine create <provider>` later.
- **License:** Apache-2.0.
- **First run target:** install, scan QR, paste URL, pick agent, tap Start, live boot checklist, terminal, under 60 seconds (base image fetched during install).
