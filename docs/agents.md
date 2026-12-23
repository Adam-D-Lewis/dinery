---
title: Agents
weight: 5
description: The coding agents dinery runs, and how each signs in, reports its status and resumes.
---

# Agents

`--agent` takes the id of an agent preset, or any other command line. Each preset says how the agent starts and resumes, where it is installed from, which vault credential it signs in with, how dinery learns its status, and which config files dinery writes for it. The table lives in `crates/dine/src/presets.rs`. `dine presets` lists every preset with its install method and whether it is ready, or the warning it carries.

| Agent | Id | Drives Chrome with | Status | Resumes | Credential | Install |
| --- | --- | --- | --- | --- | --- | --- |
| Claude Code | `claude` | `~/.claude.json` | hooks | yes | `claude` | baked |
| Codex | `codex` | `~/.codex/config.toml` | activity | yes | `openai` | baked |
| Pi | `pi` | `~/.pi/agent/mcp.json` | hooks | yes | `anthropic` | baked |
| Gemini CLI | `gemini` | `~/.gemini/settings.json` | hooks | yes | `gemini` | on demand |
| opencode | `opencode` | `~/.config/opencode/opencode.json` | activity | yes | `anthropic` | on demand |
| aider | `aider` | no MCP | activity | yes | `anthropic` | on demand, with a warning |
| Google Antigravity | `antigravity` | `~/.gemini/config/mcp_config.json` | hooks | yes | `gemini` | baked, with a warning |
| Cursor CLI | `cursor` | `~/.cursor/mcp.json` | hooks | yes | `cursor` | on demand, with a warning |
| Amp | `amp` | `~/.config/amp/settings.json` | activity | yes | `amp` | on demand, with a warning |
| GitHub Copilot CLI | `copilot` | `~/.copilot/mcp-config.json` | hooks | yes | `copilot` | on demand, with a warning |
| Qwen Code | `qwen` | `~/.qwen/settings.json` | hooks | yes | none | on demand, with a warning |
| Kimi Code | `kimi` | `~/.kimi-code/mcp.json` | hooks | yes | none | on demand, with a warning |

All twelve are ready. `~` is the agent's home in the sandbox, `/home/dine`.

## How it works for every agent

**The browser.** `dine browser WS` starts headless Chromium inside the sandbox, with DevTools on the guest's own `127.0.0.1:9222`. An agent drives it through Playwright MCP (`@playwright/mcp` 0.0.85, in the base image): its config runs `playwright-mcp --cdp-endpoint http://127.0.0.1:9222`. Each agent's own approvals and sandbox are turned off, because the microVM is the boundary. Given a [Chrome profile](browser-profiles.md), that Chrome starts signed in to your sites.

**Config files.** On every boot dinery writes the config of the baked agents and of the sandbox's own agents. A file in the agent's home is written only when it is missing, so the agent's own changes survive. A file under `/etc` is owned by root and rewritten every boot.

**No first-run screens.** No agent ever waits on its program's trust, onboarding, terms or update question: dinery answers each in the files it writes (below, per agent). Those files are written before every start, restart and resume of an agent, and once more into every running sandbox each time `dined` starts, so what a newer `dine` writes reaches sandboxes made before it without anyone doing anything (an agent already showing such a screen leaves it at its next start). The watchdog reads each agent's screen; one sitting on a known first-run screen (`dine::first_run`) is logged as an error, "dine bug: <agent> waits on its first-run ... screen", once per agent and screen.

**Status.** There are two methods:

- Hooks: the agent's own hooks run `dine-guest hook working`, `idle` or `needs_input`, which tells the agent's session over its own socket.
- Activity: terminal output in the last 3 seconds means working, a quiet terminal means idle. It never reports needs input, since a quiet terminal cannot tell waiting from done.

No status is read from what the agent's terminal shows. The Program Status Protocol (OSC 7501) puts a status in terminal output, where any text the agent prints or displays (a README, a web page, a log) could carry one, so `dine-guest` ignores it.

**Done or waiting.** An agent that ends its turn by asking you something in plain text ("Want me to open a PR?", "Holding for your notes on cut 3.") waits for you as much as one at a permission prompt, but its harness only says the turn ended. So when a turn ends, `dine-guest` reads the turn's last message and shows needs input, and notifies you, when its closing sentences ask you a question, ask for notes, approval or a decision, or say the agent is holding for you. An offer after finished work ("Done. Next I could add caching.") stays idle. The rules are fixed patterns in `crates/dine-guest/src/turn_end.rs`; no model is asked and nothing leaves the sandbox. The message comes from the agent's own turn-end signal: Claude Code's and Qwen Code's Stop hook (`last_assistant_message`, else the transcript at `transcript_path`), Gemini CLI's AfterAgent hook (`prompt_response`), Codex's `notify` program (`last-assistant-message`), and for Pi, whose turn-end hook says only that the turn ended, its session file (the newest in `~/.pi/agent/sessions/--<folder>--/`), read before the turn's end is shown, so Pi never shows idle on its way to needs input. Codex has no hook for working, so its output still says working and idle; a turn that ended waiting shows needs input until output comes more than 3 seconds after the turn ended (you typing, or a new turn).

**Resume.** When a sandbox restarts or the machine reboots, dinery starts each agent with its resume command line, so it continues its last session.

**Credentials.** The sandbox sees a placeholder in the credential's variable. msb names a placeholder after its secret (`$MSB_<secret>`) and swaps placeholders in one after another as plain text, so a placeholder inside another (`$MSB_GH_TOKEN` in `$MSB_GH_TOKEN_X`) was partly rewritten by the other secret. dinery therefore gives each secret its own name of one fixed length, `DINE_SECRET_<16 hex of sha256(variable)>`, and sets the variable to that secret's placeholder (`msb modify --env`); two names of the same length never contain each other. dined also gives every program it runs in the sandbox each of those variables itself (`msb exec -e`), so an agent launched later (started again, added) has them as the first one did. The real value is sent only to the credential's hosts (and, where listed, only in those headers). `dine cred add NAME` uses the preset of that name: the agents' own sign-ins, `github`, and `grafana` (Grafana Cloud), `huggingface`, `fireworks` and `openrouter`. Any other API key takes `--env VAR --host HOST [--header NAME]` (repeat `--host` and `--header` for more; `*.example.com` covers every host under it). `--keep-value` changes the variable, hosts or headers of a stored credential without pasting the value again. The program in the sandbox writes the header itself (`Authorization: Bearer $VAR`); only the placeholder in it is replaced. Settings > Credentials does the same: its Kind list has these presets, prefilled and editable, and Custom API key; Change on a custom credential edits its variable, hosts and headers, and keeps the value unless a new one is pasted. Both send `dined` the same request (`web/src/cred-add-cases.json` holds the cases both are tested against). msb keeps the secret rules a sandbox was made with, so when dinery changes the rules it generates (hosts, headers, passthrough, names), `dined` brings existing sandboxes up to date: it compares a fingerprint of the rules `msb inspect` reports with what it would generate now, applies the difference with `msb modify` before every start of a stopped sandbox. A running sandbox is never stopped or restarted for its rules, so no agent in it is disturbed: it keeps the rules it booted with until it next starts (its owner stops and starts it, or it is started again for any other reason), and Sandbox settings says that new rules wait for that start. Before, `dined` restarted such a sandbox at the first moment no agent was in a turn, so every upgrade that changed the rules it generates, and the rollback after it, rebooted every idle sandbox and launched its agents again. A credential reaches an agent started without a chosen list (`dine new` without `--cred`, a schedule's new sandbox, an agent started from inside a sandbox) only when it is switched on for new agents: `dine cred default NAME on`, or the switch beside it in Settings. A new credential is off. Credentials stored before this setting existed kept an agent's own sign-in (`claude`, `openai`, `gemini` and the like) and `github` on and turned the rest off. New agent > Access shows a switch per kind, set from these defaults; the chosen agent's own sign-in is on and marked Required. `dine new` without `--cred` says when the agent's own sign-in is off.

**Install.** Baked agents are in the base image: npm packages installed with `npm install -g`, and release archives installed by the same steps as an on-demand archive below, run when the base is built, so their marker is in the base and a new sandbox downloads nothing. A sandbox made from an older base, which lacks that marker, installs the same pinned archive the first time an agent of it starts. An on-demand agent is installed inside the sandbox, as root there and never on the host, the first time an agent of it starts. A marker `/opt/dine-presets/<id>-<version>.installed` keeps it from being installed twice. Tools of your own go in through a [setup script](setup-script.md). The command is one of:

- npm: `npm install -g --no-audit --no-fund --before=TIME NAME@VERSION`, plus `--ignore-scripts` when the package does not need its install scripts and `--omit=optional` when it must go without optional packages. `TIME` (the preset's `deps_before`) is when the pin was reviewed, after the version and its platform packages were published: npm resolves every dependency range as the registry stood then, so a dependency release published later (a compromised patch release, say) is never installed. The base installs each npm package on its own, with its own time. Bumping a pin sets it again.
- A release archive: downloaded, checked against the SHA-256 or SHA-512 its publisher gives, unpacked under `/opt/dine-presets`, and linked into `/usr/local/bin`.
- uv: uv 0.13.8 (a release archive, checked the same way) installs the tool with its own Python, with `--exclude-newer TIME` as npm's `--before`.

An agent's warning, baked or on demand, is listed by `dine presets` and in the preset info the API returns. An agent is baked when it is wanted in most sandboxes and its install is pinned and checked; the warning says which checks could not be made, wherever it is installed. The app's New agent form shows a warning only for an on-demand agent, the one installed at first start from a source whose checks failed. A baked agent passed its checks when the base was built, so the form shows none; if a sandbox from an older base installs it and the digest check fails, the install fails and the agent does not start.

**Tools.** Every sandbox has git, node, npm, python3, make and curl from the image, pip (`python3-pip` from Debian; Debian refuses installs into the system Python, so use a venv or uv), plus these from each project's own release, checked against their SHA-256 when the base is built:

| Tool | Version |
|---|---|
| gh (GitHub CLI) | 2.104.0 |
| rg (ripgrep) | 15.2.0 |
| jq | 1.8.2 |
| mise | 2026.11.8 |
| kubectl | 1.37.2 |
| helm | 4.3.2 |
| uv and uvx | 0.13.9 |
| gws (Google Workspace CLI) | 0.22.5 |

**Rust and Go.** The base also has:

| Toolchain | Version | Where |
|---|---|---|
| Rust (rustup 1.29.3, minimal profile plus rustfmt and clippy) | 1.100.0 | `RUSTUP_HOME=/opt/rust/rustup`, `CARGO_HOME=/opt/rust/cargo`, owned by the agent user |
| Go (the go.dev release) | 1.27.4 | `/usr/local/go`; `GOPATH` and `GOCACHE` are Go's defaults, `~/go` and `~/.cache/go-build` |

rustup-init and the Go archive are checked against their SHA-256 when the base is built; rustup checks every component it installs against the release manifest. `/etc/profile.d/dine-tools.sh` puts `/opt/rust/cargo/bin`, `/usr/local/go/bin` and `~/go/bin` on the agent's PATH, after mise's shims. Every agent, preset or command line, starts from a login shell (`sh -lc`), so it and the shells it runs get this PATH. A repository's `rust-toolchain.toml` installs and selects its toolchain the first time cargo or rustc runs there. A `go.mod` that needs a newer Go than 1.27.4 makes Go fetch that toolchain (GOTOOLCHAIN=auto, checked against the Go checksum database); a Go that mise installed for the project wins over both. rustup does not update itself.

**Cloud CLIs.** The base also has:

| CLI | Version | Checked against |
|---|---|---|
| AWS CLI v2 (`aws`), in `/usr/local/aws-cli` | 2.40.4 | AWS's PGP signature (key FB5D B77F D5C1 18B8 0511 ADA8 A631 0ACC 4672 475C) and the zip's SHA-256 |
| Google Cloud CLI (`gcloud`, `gsutil` 5.38, `bq` 2.1.42), in `/opt/google-cloud-sdk` | 594.0.0 | the SHA-256 in Google's signed apt index (key 35BA A0B3 3E9E B396 F59C A838 C0BA 5CE6 DC63 15A3) |
| Azure CLI (`az`), in `/opt/az` | 2.93.0 | the SHA-256 in Microsoft's signed apt index (key BC52 8686 B50D 79E3 39D3 721C EB3E 94AD BE12 29CF) |

They hold no credential. A sandbox granted a cloud account gets only placeholders that work through `dined` ([cloud.md](cloud.md)). `AWS_PAGER` is empty, as the base has no `less`. gcloud runs on the image's python3 (`CLOUDSDK_PYTHON`), reads the system CA bundle (`CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE`) and does not update itself. az reads the system CA bundle (`REQUESTS_CA_BUNDLE`) and sends no telemetry (`AZURE_CORE_COLLECT_TELEMETRY=no`); `az --version` and `az version` still look online for a newer release, which no setting turns off.

A sandbox made before a base change keeps its old tools; new sandboxes get the new base (`dine-base:v7` added the AWS CLI, `v8` kubectl, helm, uv and pip, `v9` the Google Cloud CLI, `v10` the Azure CLI). A machine that has sandboxes builds it in the background as soon as its `dined` restarts on the update (minutes; `dined`'s log shows it); `dine setup` builds it by hand.

gh signs in with the `github` credential: it reads the placeholder in `GH_TOKEN`, and the real token reaches only github.com and api.github.com. `dine cred add github` stores it.

**Project toolchains.** Run `mise install` in the project. mise installs the exact versions the repository pins in `mise.toml`, `.tool-versions`, `go.mod` (its `go` or `toolchain` line), `.nvmrc`/`.node-version` or `.python-version`, checks each download (Go against go.dev's SHA-256), and the agent's shell finds them through mise's shims. Its settings are in `/etc/mise/config.toml`: configs under `/workspace` are trusted, `mise use` writes exact versions, and unregistered community plugins are refused. A loose pin such as `go = "1.24"` resolves to the newest matching release; pin a full version, or commit the `mise.lock` that `mise lock` writes, to get the same build every time.

## Claude Code

- Browser: `~/.claude.json` holds the `playwright` MCP server (and skips onboarding).
- Model: `claude-opus-5-5`, set as `model` in `/etc/claude-code/managed-settings.json`.
- Effort: `high`, set as `effortLevel` in the same file (Claude Code accepts `low`, `medium`, `high` or `xhigh` there). `dine new --effort LEVEL` sets one agent's effort (`low`, `medium`, `high`, `xhigh` or `max`): Claude Code gets it as `CLAUDE_CODE_EFFORT_LEVEL`, which outranks its settings and holds when the agent is resumed, Codex as `-c model_reasoning_effort="LEVEL"` (no `max`), Pi as `--thinking LEVEL`. Other agents refuse it.
- Instructions: dinery's sandbox instructions, about 1 KB, in `/etc/claude-code/CLAUDE.md`, which Claude Code reads before `~/.claude/CLAUDE.md`. They say the sandbox is disposable, that push policy comes from the task prompt, to open no issues, pull requests or comments unless asked, to commit placeholder data only, to add no Claude attribution, to report a blocker with `dine notify` and carry on, and to check the result once against the task's own criteria before finishing. The file is root's, so the agent cannot remove it, and is rewritten on every boot, so a change reaches existing sandboxes when they next start. A [bare](bare.md) sandbox does not get it. Your own `~/.claude/CLAUDE.md` in the sandbox comes from the agent profile only when you gave one (`dine profile import --claude-md PATH`).
- Telemetry and error reports: off, with `DISABLE_TELEMETRY=1` and `DISABLE_ERROR_REPORTING=1` in the same file's `env`. Onboarding is marked done in `~/.claude.json` and every project folder is trusted, so it opens straight into its prompt.
- Files anywhere: in `/etc/claude-code/managed-settings.json`, `permissions.additionalDirectories` is `["/"]` and `permissions.allow` is `["Read(//**)", "Edit(//**)"]`, so Claude Code reads and edits files in the home folder, `/tmp`, `/etc`, `/usr`, `/proc` or another project without asking, including through a symlink (an allow rule needs both the link and its target to match, and `//**` matches every path). Edit rules also cover Write and NotebookEdit, Read rules Grep and Glob, and both cover shell redirects. Auto mode's classifier still reviews shell commands and writes to protected paths such as `.git` and `.claude`. Paths the agent user cannot write (root-owned ones such as `/` itself) still fail with the system's own error.
- Status: hooks in `/etc/claude-code/managed-settings.json`, which the agent user cannot change. `UserPromptSubmit` and `PreToolUse` report working, `Notification` needs input, `Stop` idle, or needs input when the turn's last message waits for you (Done or waiting, above), or working while background work it started is still running.
- Resume: if the session was ever saved (`~/.claude/projects/*/<session>.jsonl` exists), `claude --permission-mode auto --resume <session>`. Otherwise it starts again with the same session id and its first prompt.
- Credential: `claude`, a `claude setup-token` token in `CLAUDE_CODE_OAUTH_TOKEN`, for `api.anthropic.com`.
- Install: baked, `@anthropic-ai/claude-code` 2.1.324.
- Plugins: from the agent profile (a [bare](bare.md) sandbox gets none). Sandboxes get no plugins until you add one: `dine profile plugins add NAME` (or `NAME@MARKETPLACE`) on the machine it is installed on, `dine profile plugins remove NAME` to take it away, `dine profile plugins ls` to list them; Settings > Agent profile in the app shows them. Plugins enabled on your machine are not copied on their own, because some are made for sessions with a person at the keyboard (one that must ask questions before any work, say) and stall an agent that runs alone. `add` takes the plugin as installed, with the version and commit `~/.claude/plugins/installed_plugins.json` records, its marketplace's source from `known_marketplaces.json`, its entry in that marketplace's manifest, and the files of the installed copy (without `.git` and `.in_use`). In the sandbox each plugin's files sit in `~/.claude/plugins/marketplaces/<marketplace>/<plugin>/`, and dine-guest writes:
  - `~/.claude/plugins/marketplaces/<marketplace>/.claude-plugin/marketplace.json`, listing the profile's plugins of that marketplace with source `./<plugin>`, so Claude Code reads the profile's copy and fetches nothing.
  - `known_marketplaces.json`, with each marketplace's own source and `autoUpdate: false`. A marketplace that was a folder on your machine becomes a folder marketplace at its copy. `claude-plugins-official` keeps its GitHub source, because Claude Code reserves that name for it.
  - `installed_plugins.json`, with paths under `/home/dine`, and `enabledPlugins` in `~/.claude/settings.json`.

  Each of these files is merged: plugins, marketplaces and settings the agent added itself stay, and only what the last profile wrote is taken out. A `settings.json` that is not a JSON object is left alone. Executable files stay executable, since hooks run some scripts directly. `claude plugin list` in the sandbox shows them enabled with no errors.

## Codex

- Browser: `~/.codex/config.toml` holds `[mcp_servers.playwright]`.
- Status: activity, plus needs input when a turn ends waiting for you: its `notify` program, `dine-guest hook codex-notify`, reads the turn's last message.
- Resume: `codex resume --last --dangerously-bypass-approvals-and-sandbox`.
- Credential: `openai`, `OPENAI_API_KEY`, for `api.openai.com`. On boot dinery signs the CLI in with the placeholder (`codex login --with-api-key`). Or a ChatGPT connection, `CODEX_CHATGPT_OAUTH_TOKEN`, for `api.openai.com`: your own ChatGPT plan through OpenAI's Sign in with ChatGPT token sharing ([connectors.md](connectors.md#chatgpt-codex)). A new Codex gets a connection when one is stored, else the OpenAI key. With a connection, Codex starts on OpenAI's ChatGPT-plan model provider (the Responses API at `https://api.openai.com/v1`, the placeholder as its key, `-c` flags on its command line), so a sandbox follows the grant both ways.
- Install: baked, `@openai/codex` 0.169.0.

## Pi

- Browser: `~/.pi/agent/mcp.json`. `~/.pi/agent/settings.json` trusts project files and turns off install telemetry.
- Status: hooks, from an extension dinery writes on every boot (`~/.pi/agent/extensions/dine-status.ts`): working when a run starts, needs input while a dialog waits, and at the end of a run `dine-guest hook pi-idle`, which reads the turn's last message from Pi's session file and shows needs input when it waits for you. dinery starts Pi with `PI_PROGRAM_STATUS=0`, so Pi writes no status sequence, plus `PI_SKIP_VERSION_CHECK=1` and `PI_TELEMETRY=0`.
- Resume: `pi --continue`.
- Install: in the base (`dine-base:v6`), with `--ignore-scripts`, so a sandbox that may reach only a few hosts (a [workflow](workflows.md)'s) runs it without reaching npm.
- Model and instructions: a workflow starts Pi with `--model provider/model` and `--append-system-prompt` (both in `pi --help` for 1.5.2), and resumes it with them.
- Any model: `dine models` lists the fleet's catalogue (docs/design/models.md): each provider, its models, the agents that run them, and the credential each needs. `dine new --model provider/model "prompt"` without `--agent` starts the agent that runs it (Pi for Fireworks, OpenRouter, Gemini, Hugging Face and the providers in the fleet's Pi models.json; Claude Code for Anthropic; Codex for OpenAI), gives the sandbox the provider's credential (one chosen with `--cred`, or the only one you hold, named before it starts) and refuses, before anything is made, a model whose credential you do not have or an agent that cannot run it. Pi's own Fireworks provider sends the key as `x-api-key`, which a credential swapped into `Authorization` does not fill, so for Fireworks and OpenRouter dinery adds their models to the sandbox's `models.json` as OpenAI-compatible entries (`api.fireworks.ai/inference/v1`, `openrouter.ai/api/v1`); entries of the fleet's own file win.
- Credential: `anthropic`, `ANTHROPIC_API_KEY`, for `api.anthropic.com`. A sandbox that holds only the `claude` credential works too. Pi talks to Anthropic as Claude Code does (Claude Code's user agent, identity line, tool names and OAuth betas), which a subscription token needs, only when its key contains `sk-ant-oat`, and the `CLAUDE_CODE_OAUTH_TOKEN` placeholder does not. Handed that placeholder as a plain bearer token, Pi got `429 rate_limit_error` on every request. So dinery also puts the token's rest after its public `sk-ant-oat01-` prefix into the sandbox as a second secret, `REST_OF_CLAUDE_CODE_OAUTH_TOKEN` (`presets::SPLIT_SECRETS`), and starts Pi through a short `sh -c` that, when no Anthropic API key is set, exports `ANTHROPIC_OAUTH_TOKEN=sk-ant-oat01-$REST_OF_CLAUDE_CODE_OAUTH_TOKEN`. On the way to api.anthropic.com msb swaps the placeholder for the rest, so the full real token arrives; the sandbox only ever holds placeholders. A first name for it, `CLAUDE_CODE_OAUTH_TOKEN_REST`, was corrupted by the placeholder collision described under Credentials above (`401 OAuth access token is invalid`). Pi then lists the Anthropic models. A sandbox made before this gets the second secret as described under Credentials (new rules reach existing sandboxes).
- Install: on demand, npm `@earendil-works/pi-coding-agent 1.5.2, without install scripts. No warning.
- Anthropic betas: Pi picks them itself; `models.json` sets no `anthropic-beta` header, since a configured one replaces every beta Pi would add. With only the OAuth beta configured, claude-opus-5-5 failed with `400 messages.1.output_config: Extra inputs are not permitted`: Pi sends its effort on a message, which needs `mid-conversation-output-config-2026-07-01`. Sandboxes made before this keep their old `models.json`: delete `~/.pi/agent/models.json` in the sandbox and restart it to get the new one.
- Machine settings: Pi's models and default model are the fleet's, kept on the control plane and the same on every machine; the LAN hosts are each machine's own, in `dined`'s `machine.json`. Both are set at run time with `dine machine show`, `dine machine set` (only the options given change; on any machine, Pi's go to the control plane), or Settings > Machines in the app (Pi's under the control plane's row). People with the owner role and devices may change them; members and viewers may not, since every sandbox on the machine gets them. They apply to sandboxes made after the change. A sandbox keeps the Pi files it got at its first boot (delete them in the sandbox and restart it for new ones), and gets new LAN hosts when `dined` next rebuilds it, which any policy change (say `dine net allow`) does.
  - `--pi-models FILE`: a whole Pi `models.json` (say, a provider for an OpenAI-compatible server on the machine's network), written into each new Pi sandbox. Unset, dinery writes none and Pi has only its own providers.
  - `--pi-default-model PROVIDER/MODEL`: the model Pi starts on in a new sandbox, from that file or Pi's own providers. Unset, `anthropic/claude-opus-5-5`, which the `claude` subscription or an Anthropic API key reaches from any machine. Claude stays in Pi's list (`/model`) either way.
  - `--lan-hosts HOSTS`: host names or addresses on the machine's network every new sandbox may reach on TCP 443 (commas or spaces).
  - `--network NAME:wireguard:RANGES`: a private network this machine is on, for credentials that live in it (a database behind WireGuard, see [databases.md](databases.md)). Repeat for several; `--network none` clears them. dinery does not set the network up.
  - For example, on a machine next to a llama.cpp server: `dine machine set --pi-models models.json --pi-default-model lab/gpu --lan-hosts llm.lan.example.com`. A fleet with nothing set offers no extra models and starts Pi on Claude. A model server reachable from one machine's network only also needs that machine's `--lan-hosts`.
- Network: a model server on a private address is unreachable from a sandbox by default. With its host in the machine's LAN hosts, `dined` resolves it when it creates or rebuilds a sandbox and allows its private addresses on TCP 443 only, unless the sandbox has an allowlist (`dine net only`). msb drops a DNS answer with a private address unless a rule without ports allows that address, so the rule allows the address and denies its other TCP ports first. Anything served on 443 at that address is reachable. Older sandboxes get the rule when `dined` next rebuilds them, which any policy change (say `dine net allow`) does.

## Gemini CLI

- Browser: `~/.gemini/settings.json`, with the server marked trusted. The same file turns off auto-update and usage statistics.
- Status: hooks in that file. `BeforeAgent` reports working, `AfterAgent` idle, or needs input when its response waits for you, `Notification` needs input.
- Resume: `gemini --approval-mode=yolo --skip-trust --resume latest`.
- Files outside the project: its file tools refuse them ("Path not in workspace") even in yolo mode; its shell can still reach them. `context.includeDirectories` would widen this, but dinery does not set it yet: it is untested here, and Gemini CLI also searches and lists those directories when no path is given.
- Credential: `gemini`, `GEMINI_API_KEY`, for `generativelanguage.googleapis.com`, only in the `x-goog-api-key` header.
- Install: on demand, npm `@google/gemini-cli` 0.68.0, without install scripts. No warning.

## opencode

- Browser: `~/.config/opencode/opencode.json`, which also turns off auto-update and allows every permission.
- Status: activity.
- Resume: `opencode --auto --continue`.
- Credential: `anthropic`, `ANTHROPIC_API_KEY`, for `api.anthropic.com`.
- Install: on demand, the `opencode-linux-x64.tar.gz` release archive of v1.19.5 from GitHub, checked against its SHA-256. No warning.

## aider

- Browser: none. aider has no MCP support, so dinery writes no config for it.
- Status: activity.
- Resume: `aider --yes-always --no-check-update --analytics-disable --no-show-release-notes --restore-chat-history`.
- Prompt: it cannot start with a prompt. Start it without one and type the prompt into its terminal.
- Credential: `anthropic`, `ANTHROPIC_API_KEY`, for `api.anthropic.com`.
- Install: on demand, `aider-chat` 0.86.2 with uv and Python 3.12.
- Warning: "aider-chat 0.86.2 has two advisories with no fix, 17 of the dependency versions it pins have advisories, it has a single owner and no release in 9 months."

## Google Antigravity

- Browser: `~/.gemini/config/mcp_config.json`. `~/.gemini/antigravity-cli/settings.json`, rewritten at each start, allows `mcp(playwright/*)` and sets `"modelProvider":"gemini"` only when the sandbox holds a Gemini key: with it set and no key agy refuses to start, and without it agy signs in with a Google Antigravity connection. Settings changed inside the sandbox are reset at the next start.
- Status: hooks in `~/.gemini/config/hooks.json`. It has no prompt-submit hook, so `PreInvocation` (a model call) reports working and `Stop` idle. It never reports needs input.
- Resume: `agy --dangerously-skip-permissions --continue`, with `AGY_CLI_DISABLE_AUTO_UPDATE=true`. Every login shell in the sandbox sets it too (`/etc/profile.d/dine-tools.sh`), so the pinned build is the one that runs, and the binary is root's, so the agent cannot replace it.
- Credential: `gemini`, `GEMINI_API_KEY`, for `generativelanguage.googleapis.com`, only in the `x-goog-api-key` header. Or a Google Antigravity connection: your own Google account, with only a placeholder in the sandbox ([connectors.md](connectors.md#google-antigravity)). A new agy gets a connection when one is stored, else the Gemini key, and never another agent's sign-in such as Claude's.
- Install: baked, Google's own build of 1.5.21 (uploaded 2026-12-01), `cli_linux_x64.tar.gz` from `storage.googleapis.com/antigravity-public/antigravity-cli/`, checked against the SHA-512 in that build's `manifest.json`. It is what Google's install script (`antigravity.google/cli/install.sh`) fetches, without running the script: the script asks Google's updater (`antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/linux_amd64.json`) for a manifest naming the newest build and its SHA-512, and each build has the same manifest beside it on storage. The updater's `/releases` lists every build. To bump, run `scripts/agy-pin.py`: it takes the newest build uploaded at least 7 days ago, downloads it, checks its SHA-512 and prints the lines for `presets.rs`; it changes no file. Bumping it changes the base, so bump `base::BASE` too.
- Warning: "Google publishes no source, build provenance or advisory data to check it against, and a new build comes out almost every day."
- How agy signs in with a Google account (found on 1.5.9; 1.5.21 holds the same client and secret) (found by reading the release binary's strings and running it with no network against a stand-in Google that answered with made-up tokens; nothing here used a real account):
  - OAuth 2.0 authorization code flow with PKCE (S256), `access_type=offline` and `prompt=consent`, as Google's own installed-app client `1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com`, whose client secret is in the binary. The binary holds two other Google clients (`1098991175725-...`, `884354919052-...`) that this flow does not use.
  - Scopes: `openid`, `userinfo.email`, `userinfo.profile`, `cloud-platform`, `cclog`, `experimentsandconfigs`, `aicode`.
  - Redirect: `https://antigravity.google/oauth-callback`, a Google page that shows the code. agy prints the sign-in address, opens it with `xdg-open` when it can, and asks for the code to be pasted. It needs a terminal: `agy -p` with no terminal and no token fails with "authentication required".
  - The code goes to `POST https://oauth2.googleapis.com/token` (form body: client id, client secret, code, verifier, redirect). The same address refreshes.
  - The token file: without a D-Bus session bus (a sandbox has none) agy keeps the token in `~/.gemini/antigravity-cli/antigravity-oauth-token`, mode 0600, JSON: `{"token":{"access_token","token_type","refresh_token","expiry","expires_in"},"auth_method":"consumer","id_token_email"}`. With a D-Bus session it uses the system keyring instead.
  - Calls with the token, all as `Authorization: Bearer <access token>`: `GET https://www.googleapis.com/oauth2/v2/userinfo`, then `POST https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist`, `:onboardUser`, `:fetchUserInfo`, `:fetchAvailableModels`, `:retrieveUserQuotaSummary`, `:listExperiments` and the model calls under `/v1internal`. `CLOUD_CODE_URL` overrides that server. `cloudcode-pa.googleapis.com` (without `daily-`) is in the binary too. Telemetry goes to `https://play.googleapis.com/log`, with the token in agy 1.5.21 (a 401 there changes nothing).
  - Refresh (1.5.21): only after Google answers 401 on a Cloud Code call (the token file's expiry is otherwise trusted). Go's oauth2 posts `grant_type=refresh_token` with the file's refresh token to `https://oauth2.googleapis.com/token`; if that fails, every later call fails with `oauth2: "invalid_grant"` until agy restarts, and the token file is left as it is. A 401 from userinfo alone does not trigger it.
  - First run (found the same way, answering each screen): a colour scheme, then "Terms of Service & Data Use" with a box "Yes, I agree to help improve Antigravity CLI by allowing Google to collect and use my Interactions data", ticked by default, then "Do you trust the contents of this project?". Finishing onboarding writes `~/.gemini/antigravity-cli/cache/onboarding.json` (`consumerOnboardingComplete`, `onboardingComplete`); trusting writes the folder's exact path to `trustedWorkspaces` in `settings.json` (a parent folder does not cover its subfolders; `/workspace/` and globs do not either). With both written beforehand agy opens straight into its prompt. dinery writes them: onboarding done, `/workspace` and each project folder trusted. The colour scheme stays agy's default (terminal).
  - The data-use choice is not kept on the machine: agy sends it to Google, `POST https://daily-cloudcode-pa.googleapis.com/v1internal:setUserSettings` with `{"userSettings":{"telemetryEnabled":true}}` when the box is ticked and `{"userSettings":{}}` when it is not. agy has no local setting or variable for it. Since a sandbox never shows the question, dinery answers no for the account: the control plane sends `{"userSettings":{}}` with the connection's token right after connecting and again at every start of a sandbox holding the connection (`dine::antigravity::refuse_data_use`).
  - Separately, agy posts usage logs to `https://play.googleapis.com/log` without any token, whatever the choice above, and works when it cannot. A new agy sandbox on the open internet denies `play.googleapis.com` (listed in its network, where it can be removed); with only listed hosts it is not reachable anyway. An agy added later to a sandbox that has no such rule can still reach it.
  - A token file written beforehand with an expiry far ahead is used as it is: agy calls no token endpoint and does not rewrite the file. So a sandbox can hold a file whose tokens are placeholders.

## Cursor CLI

- Browser: `~/.cursor/mcp.json`. It starts with `--approve-mcps`.
- Status: hooks in `~/.cursor/hooks.json`. `beforeSubmitPrompt` reports working, `stop` idle. It never reports needs input.
- Resume: `cursor-agent --force --sandbox disabled --approve-mcps --continue`.
- Credential: `cursor`, `CURSOR_API_KEY`, for `api2.cursor.sh`, only in the `Authorization` header. That host returns a session token, which the CLI then keeps inside the sandbox.
- Install: on demand, the Cursor release archive of 2026.11.22-e9042b2 from `downloads.cursor.com`, checked against its SHA-256.
- Warning: "No build at least 7 days old could be found, so this pins one published on 2026-11-22; it has no advisory, maintainer, publish history or source to check, its bundled dependencies are not audited, and its session token lives inside the sandbox."

## Amp

- Browser: `amp.mcpServers` in `~/.config/amp/settings.json`, which also turns off updates.
- Status: activity.
- Resume: `amp threads continue --last`.
- Prompt: a first prompt only goes in through a pipe, which would take its terminal away, so it starts without one. Type the prompt into its terminal.
- Credential: `amp`, `AMP_API_KEY` (an ampcode.com access token), for `ampcode.com`.
- Install: on demand, npm `@ampcode/cli` 0.0.1794772833-g217332, with its install script.
- Warning: "Its source is not public, so the package cannot be checked against it; its install script links the prebuilt binary."

## GitHub Copilot CLI

- Browser: `~/.copilot/mcp-config.json`.
- Status: hooks in `~/.copilot/hooks/dine.json`. `userPromptSubmitted` reports working, `agentStop` idle. Its `notification` hook fires both on completion and on permission prompts, so dinery does not use it and never reports needs input.
- Resume: `copilot --yolo --no-auto-update --disable-client-telemetry --continue`.
- Credential: `copilot`, `COPILOT_GITHUB_TOKEN` (a fine-grained token with Copilot Requests), for `api.github.com` and `api.individual`, `api.business` and `api.enterprise.githubcopilot.com`.
- Install: on demand, npm `@github/copilot` 1.0.112, without install scripts.
- Warning: "Its npm maintainer list changed in the last 90 days, and its dependency detect-libc is a version range, so that part is not pinned."

## Qwen Code

- Browser: `~/.qwen/settings.json`, with the server marked trusted. The same file turns off auto-update, usage statistics and telemetry.
- Status: hooks in that file. `UserPromptSubmit` reports working, `Stop` idle, and `Notification` for permission and idle prompts needs input.
- Resume: `qwen --yolo --continue`.
- Credential: none.
- Install: on demand, npm `@qwen-code/qwen-code` 0.27.4, without install scripts or optional packages.
- Warning: "Its optional dependency sharp 0.35.4 has a high-severity advisory (GHSA-wq5f-xc86-pv6w), so it is installed without optional packages, and two npm maintainers were added in the last 90 days."

## Kimi Code

- Browser: `~/.kimi-code/mcp.json`.
- Status: hooks in `~/.kimi-code/config.toml`. `UserPromptSubmit` reports working, `Stop` idle, `PermissionRequest` needs input.
- Resume: `kimi --continue --auto`, with `KIMI_CODE_NO_AUTO_UPDATE=1`, `KIMI_DISABLE_TELEMETRY=1` and `KIMI_CODE_TRUST_WORKSPACE=1`.
- Prompt: it takes no first prompt in its terminal. Type the prompt into its terminal.
- Credential: none. Its API key needs a model name next to it, which no credential preset can carry.
- Install: on demand, npm `@moonshot-ai/kimi-code` 2.6.2, without install scripts.
- Warning: "Its install script writes outside its package (it is skipped), two npm maintainers were removed in the last 90 days, and its dependencies are version ranges, so they are not pinned."
