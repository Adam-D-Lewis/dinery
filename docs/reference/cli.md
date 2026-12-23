---
title: CLI
weight: 1
description: Every dine command and its flags, grouped by what you want to do.
---

# CLI

Every `dine` command, grouped by task. The definitions live in `crates/dine/src/main.rs` and the `cli_*.rs` files next to it; `dine <command> --help` prints the same text on your machine.

In the examples, `WS` is a workspace id and `AGENT` an agent id, both as `dine ls` shows them.

> [!NOTE]
> Inside a sandbox, `dine` is a smaller command for agents. See [Inside a sandbox](#inside-a-sandbox).

## Options for every command

| Option | What it does |
| --- | --- |
| `--json` | Print `dined`'s answer as JSON, the same JSON `dine api` prints. Works on `ls`, `vitals`, `fleet`, `presets`, `messages`, `screen`, `logs`, `audit`, `cred ls`, `github usage`, `schedule ls`, `workflows ls`, `workflows show`, `browser profile ls`, `connect client ls`, `mail show`, `profile show` and `machine show`. Any other command refuses it. |
| `--on MACHINE` | Run the command on another machine of the fleet (its name or id, from `dine fleet`), as this CLI's own device. Run `dine device key` once first. Commands that set up or check this computer refuse it. |
| `--help`, `--version` | Help for any command, and the version. |

```sh
dine --on box-2 ls
```

## Set up a machine

| Command | What it does |
| --- | --- |
| `dine setup` | Build the sandbox base image ahead of the first agent (about a minute, once). |
| `dine doctor` | Check this machine: whether `dined` answers, whether memory is short, whether disk is low. Exits 1 and names the problem when something needs you. |
| `dine daemon` | Run `dined`, the per-machine daemon. The installer starts it as a systemd user service, so you rarely run this by hand. |
| `dine app` | Serve the web app on this computer at `http://127.0.0.1:7433/`. |
| `dine lan-app [on\|off]` | Also serve the web app on this machine's private network address, for a phone on the same Wi-Fi. Plain HTTP: only on a network you trust. Without `on` or `off`, says whether it is on. |
| `dine update` | Self-update status and settings. See [below](#self-update). |
| `dine web-config` | Print the web app's `config.json`: the fleet's machines. |
| `dine web-export DIR` | Write the web app this `dine` serves into `DIR`, with `SHA256SUMS` of its files (what the iPhone app bundles). |

`dine daemon` flags:

| Flag | What it does |
| --- | --- |
| `--lan-open` | Also accept WebSockets on port 7435 with no device key (or set `DINE_LAN_OPEN=1`). Anyone who reaches the port with an allowed Origin controls the agents, so use it only behind an authenticating proxy ([users.md](../users.md)). |
| `--relay-access ADDR` | Also answer a self-hosted relay's access checks on this loopback address, such as `127.0.0.1:7436` (or set `DINE_RELAY_ACCESS`). |

`dine app` flags: `--port PORT` (default 7433), `--preview-origin URL` (where previews open; default this host on the next port).

`dine web-config` flag: `--websocket URL` makes the app talk to this machine over a WebSocket (LAN-open mode).

### Self-update

`dine update` with no flag shows what this machine runs, what is available and how the last updates went. Self-update is off by default.

| Flag | What it does |
| --- | --- |
| `--enable`, `--disable` | Turn self-update on or off. |
| `--now` | Check now, and install a newer build if this machine may (even when paused). |
| `--pause`, `--resume` | Keep checking but install nothing, until `--resume`. |
| `--channel edge\|stable` | `edge`: every commit on main that passed CI. `stable`: tagged releases. |
| `--every INTERVAL` | How often to check, like `10m`, `1h` or `600` (seconds). |
| `--gap INTERVAL` | Install at most one build per this long (at least `1m`). |
| `--max-wait INTERVAL` | The longest an update waits for terminal typing to pause (at least `1m`). |
| `--cred NAME` | The stored credential holding a GitHub token that can read the repository's releases; `none` for a public repository. |
| `--repo OWNER/NAME` | The GitHub repository whose releases hold the builds. |

> [!WARNING]
> The project has not made its release signing key yet, so self-update installs nothing until it does. See [security.md](../security.md#updates-and-signing).

## Start and drive agents

| Command | What it does |
| --- | --- |
| `dine new [REPO...] --agent A [PROMPT]` | Start an agent in a new sandbox, and open its terminal. |
| `dine agent WS --agent A [PROMPT]` | Start another agent in a running sandbox. |
| `dine ls` | List workspaces and their agents, with status. |
| `dine attach AGENT` | Open an agent's terminal. `Ctrl-]` detaches; the agent keeps running. |
| `dine screen AGENT` | What the agent's terminal shows now, as plain text, and why it is stalled when it is. Types nothing. |
| `dine interrupt AGENT` | Sends Esc to the agent's terminal, as you would press it: stops a hung tool. Types nothing else. |
| `dine rename AGENT "NAME"` | Give the agent a name of your own, listed in `dine ls`, the app, notifications and transcripts in place of its first message. `dine rename AGENT ""` clears it. `--group` names the group the sandbox's agents are listed under in the app instead. Starts nothing. |
| `dine send AGENT "text"` | Send the agent a message. It is typed in once the agent is ready (also across `dined` restarts), and the command prints when it is delivered and read. |
| `dine messages AGENT` | The agent's messages, and whether each was delivered and read. |
| `dine kill AGENT` | Stop one agent. Its sandbox and other agents keep running. |
| `dine presets` | List the agents `--agent` takes by id, and whether each is ready. [agents.md](../agents.md) |
| `dine api [JSON]` | Send one API request as JSON (or from stdin) and print the JSON answer. Anything the app does. [api.md](../api.md) |

```sh
dine new https://github.com/octocat/Hello-World --agent claude "explain this repo"
```

### `dine new`

`REPO` is an `https://` git URL; `URL#BRANCH` clones that branch. The last argument is the prompt when it is not a URL. With no repository, the sandbox has an empty project.

| Flag | What it does |
| --- | --- |
| `--agent A`, `-a A` | Required. A preset id (`claude`, `codex`, `pi`, see `dine presets`) or any command line. |
| `--no-attach` | Print the agent id and return instead of opening the terminal. |
| `--cred NAME` | Give the sandbox only this stored credential (a placeholder, never the value). Repeat for more. Without it, the credentials switched on with `dine cred default NAME on` are given. |
| `--no-creds` | Give the sandbox no credentials. |
| `--github ACCESS` | Give it GitHub through the fleet's GitHub App, in the repositories it starts on: `full`, `read`, or a list like `contents=write,issues=read`. Without it, a GitHub App connection it gets is limited to those repositories, with all the connection may do. [connectors.md](../connectors.md#github) |
| `--github-repo OWNER/NAME` | Another repository it may use as well. Repeat for more. |
| `--github-all-repos` | Every repository the connection reaches, not only its own. |
| `--net open\|dev\|only\|none` | Which hosts it can reach: the public internet, only common dev hosts (package registries, GitHub, model APIs), only the `--allow` hosts, or nothing. Default: your `dine net default`, else `open`. |
| `--allow HOST` | A host it may reach: a name, `*.suffix`, IP or CIDR (an address on your network, like `10.0.0.20`). Repeat for more. |
| `--deny HOST` | A host to block on the open internet. Repeat for more. |
| `--allow-delegate` | Let its agents start other agents, each in a new sandbox (off by default). [delegation.md](../delegation.md) |
| `--allow-grandchildren` | Also let those agents start their own (implies `--allow-delegate`). |
| `--browser-profile NAME` | Give it this Chrome profile of yours, signed in to its sites. Repeat for several. [browser-profiles.md](../browser-profiles.md) |
| `--bare` | A bare agent: none of your profile, no credentials or network unless chosen, no delegation, its output untrusted. [bare.md](../bare.md) |
| `--bare-notify` | Let a bare agent send you notifications. |
| `--model MODEL` | The model it starts on: `provider/model` for Pi, the model name for Claude Code or Codex. |
| `--instructions TEXT` | Added to its system prompt. |
| `--effort LEVEL` | How hard it thinks: `low`, `medium`, `high`, `xhigh` or `max` (Claude Code, Codex without `max`, Pi). Default: the agent's own; `high` for Claude Code. |
| `--cpus N` | CPUs for the sandbox. |
| `--memory SIZE` | Memory, like `2G` or `512M`. |
| `--file PATH` | Send this file with it: it lands in `/workspace/.dine/uploads` before the agent starts, and the prompt names it. Repeat for more. |

### Other flags

- `dine agent`: `--agent A` (required), `--no-attach`, and `--bare` (refuse unless the sandbox is bare).
- `dine ls`: `--ids` prints only workspace ids; `--range 1h|24h|7d|30d|all` adds each sandbox's peak memory and average CPU over that range.
- `dine screen`: `--lines N`, how many lines from the end.
- `dine send`: `--now` types it in at once, even while the agent works; `--no-wait` returns once it is queued; `--timeout SECS` (default 120) is how long to follow it.
- `dine api`: `'{"op":"watch"}'` prints one JSON line per event until you stop it.

## Manage sandboxes

| Command | What it does |
| --- | --- |
| `dine stop WS` | Stop a sandbox. Its agents resume on `dine start`. |
| `dine start WS` | Start a stopped sandbox and resume its agents; on a running sandbox, start its stopped agents again (`dine kill` stops one). |
| `dine pause AGENT` | Pause a sandbox to give its memory back, keeping its disk. Takes the sandbox or any agent in it. Refused while an agent works, waits for input or has a terminal attached. It starts again by itself when anything needs it. [pause.md](../pause.md) |
| `dine rm WS` | Delete a workspace and its sandbox, after storing its transcript a last time. Refused when that fails; `--force` deletes it anyway. [transcripts.md](../transcripts.md) |
| `dine transcript ls [TEXT]` | Agents' conversations, also of deleted sandboxes, newest first; with TEXT, those holding each of its words. |
| `dine transcript show WS` | A transcript as Markdown. `--agent N` for one agent. |
| `dine transcript export WS` | Write it to `-o FILE` (or standard output): Markdown, or `--raw` for the harness's own log. |
| `dine transcript rm WS` | Delete a transcript for good. |
| `dine set WS` | Resize: `--cpus N`, `--memory SIZE` (steps of 128M), `--disk SIZE` (only grows), `--dry-run`. Says first whether it applies live or restarts the sandbox. [resize.md](../resize.md) |
| `dine vitals WS` | CPU and memory over time, with starts, stops, resizes and out-of-memory kills. `--range 1h|24h|7d|30d|all`. |
| `dine logs WS` | The full log of the sandbox's last failure: the error, the command dinery ran, how it ended, what it printed and the end of the sandbox's own logs. |
| `dine open WS [PORT]` | Open a port served in the sandbox in this computer's browser. Defaults to the only listening port. `--no-browser` prints the URL instead: a one-time link, which leaves a cookie in the browser that opens it; nothing else gets in. [previews.md](../previews.md) |
| `dine project add WS SOURCE` | Clone a repository (`https://...`) into a running sandbox, or make an empty project named `SOURCE`. |
| `dine project rm WS NAME` | Delete a project's directory from a running sandbox. |
| `dine mount WS HOST_DIR GUEST_PATH` | Mount a host directory into the sandbox. `--ro` makes it read-only. A writable mount is refused unless `dined` runs with `DINE_WRITABLE_MOUNTS=1`: an agent that writes to a folder of yours can leave files your own tools run. Restarts the sandbox. |
| `dine unmount WS GUEST_PATH` | Remove a mount. Restarts the sandbox. |
| `dine delegate WS off\|children\|grandchildren` | Allow or forbid the sandbox's agents to start other agents. Takes effect at once. |
| `dine browser WS` | Start the sandbox's Chrome; watch and click it from the app. `--off` stops it. |

## Move work between a sandbox and your computer

| Command | What it does |
| --- | --- |
| `dine pull WS [PROJECT]` | Bring a sandbox's work into your clone: its branches, uncommitted and untracked files, and its Claude Code conversation, so `claude --resume` goes on with it. Stops, changing nothing, when the clone has uncommitted changes. |
| `dine handoff [PROMPT]` | The other way: this clone's branches, uncommitted and untracked files and newest Claude Code conversation go into a new sandbox, whose Claude Code resumes it. The prompt is sent once it has. |

`dine pull` flags: `--into DIR` (a clone of the project, or a new folder), `--stash` (set uncommitted changes aside first), `--no-session` (the code only), `--trust-config` (also take files that run commands by themselves: any file or folder whose name starts with `.`, and `CLAUDE.md`, `AGENTS.md`, `opencode.json` and the other names [work-handoff.md](../work-handoff.md) lists), `--save FILE` (save the pack instead of running it; `sh FILE` runs it).

`dine handoff` flags: `--dir DIR` (the clone; default the one you are in), `--session ID`, `--no-session`, `--no-attach`, `--cred NAME`, `--no-creds`, `--github ACCESS`, `--github-repo OWNER/NAME` and `--github-all-repos` (as in [`dine new`](#dine-new); its own repository is the one `origin` names), `--yes` / `-y` (send without asking).

[work-handoff.md](../work-handoff.md) explains what a pack holds and what to check before you resume.

## Network

`dine new`, `dine schedule add` and `dine workflows set` take `--net`, `--allow` and `--deny` ([above](#dine-new)). For a sandbox that already runs:

| Command | What it does |
| --- | --- |
| `dine net show WS` | Show the sandbox's network rules. |
| `dine net allow WS HOST` | Let the sandbox reach a host (a name, `*.suffix`, IP or CIDR). |
| `dine net deny WS HOST` | Block a host. |
| `dine net only WS HOST...` | Block everything except these hosts. |
| `dine net reset WS` | Back to the default: the public internet, no private networks. |
| `dine net default` | Show the network new agents get when none is chosen. With `--net`, `--allow`, `--deny` it sets it; `--reset` goes back to the public internet. |

Changing a running sandbox's network restarts it; its agents resume.

## Credentials and accounts

Every credential is stored once on the fleet's control plane. A sandbox gets only a placeholder ([security model](../security-model.md#where-secrets-live)).

| Command | What it does |
| --- | --- |
| `dine cred add NAME` | Store a token, read from stdin. |
| `dine cred update NAME` | Replace a token's value, read from stdin (when it expires or is rotated). Everything else stays, and sandboxes holding it send the new value from their next connection on, with no restart. |
| `dine cred ls` | List stored credentials: names, variables and hosts, never values. |
| `dine cred rm NAME` | Delete a stored credential. |
| `dine cred default NAME on\|off` | Whether new agents get it when none are chosen (`dine new` without `--cred`, schedules, agents started from inside a sandbox). |
| `dine cred grant WS NAME` | Give a running sandbox a placeholder for it. Restarts the sandbox. `--ask` grants it with approval instead: the sandbox gets nothing of it, its agents ask you before each use (`dine mail send`), and nothing restarts. [approvals.md](../approvals.md) |
| `dine connect slack`, `dine connect twilio` | Connect Slack (a bot or user token) or Twilio (`ACCOUNT_SID:AUTH_TOKEN` or `ACCOUNT_SID:API_KEY_SID:API_KEY_SECRET`) from stdin, for `dine slack post` and `dine sms` with approval. [approvals.md](../approvals.md) |
| `dine approvals` | What agents asked to do with a credential granted with approval. `show ID` shows one in full; `approve ID` does it, as shown; `decline ID`. |
| `dine cred revoke WS NAME` | Take it away from a sandbox. Restarts the sandbox. |
| `dine cred tag NAME [TAG...]` | Replace its tags (lowercase words of letters, digits, `-` and `_`). No tags clears them. |
| `dine cred rename NAME NEW` | A name of your own, shown instead of its id. `""` clears it. |
| `dine cred import-gws DIR` | Store the gws CLI's Google sign-in as an OAuth credential that `dined` refreshes itself. `DIR` is gws's config directory, like `~/.config/gws`. |
| `dine state retag [--yes]` | On the control plane: list the stored rows (credentials, documents, Chrome profiles) that no longer open because an older dine rewrote them; with `--yes`, make them open as they now are. Names only, never values. Use it only when an older build ran on this machine's data; otherwise the database was changed outside dine, so restore a backup instead. |

```sh
dine cred add github < token.txt
```

`dine cred add` flags: `--preset P` (`github`, `anthropic`, `claude` for a `claude setup-token` token, `openai`, and one per agent preset that signs in with a key; a name like `github-work` uses the `github` preset), `--env VAR` (the variable the sandbox sees), `--host HOST` (where the real value may be sent; repeat), `--header NAME` (the request header it may go in; repeat; without one, the preset's headers, else `Authorization`, never any header), `--keep-value` (change only where it goes).

`dine cred import-gws` flags: `--name NAME` (default `google`), `--host HOST` (default `gmail.googleapis.com` and `www.googleapis.com`), `--env VAR` (default `GOOGLE_WORKSPACE_CLI_TOKEN`).

### Connected services

| Command | What it does |
| --- | --- |
| `dine connect PROVIDER` | Connect an API token service (`cloudflare`, or one you added) with a token read from stdin. Flags: `--label NAME`, `--tag TAG` (repeat), `--scope S` (for a service whose tokens come in several kinds). |
| `dine connect github limit CRED` | Set what a GitHub App connection reaches: `--repo OWNER/NAME` (repeat; none: every repository), `--access full\|read\|contents=write,...`, `--workflows` (it may change workflow files). `--as NAME` makes a second connection with these limits instead. `dine new` makes the one an agent needs by itself. |
| `dine connect client add PROVIDER --client-id ID --redirect-uri URL` | Add an OAuth client (such as `google`) accounts connect through. The secret is read from stdin. `--label NAME` names it. |
| `dine connect client ls [PROVIDER]` | List OAuth clients and the accounts connected through each. |
| `dine connect client rm PROVIDER CLIENT` | Remove an OAuth client no connection uses. |
| `dine connect provider add ID --host HOST` | Add an API token service of your own. Other flags: `--from FILE` (a whole definition), `--header` (default `Authorization`), `--format` (default `Bearer {token}`), `--name`, `--env`, `--base-url`, `--lan`, `--docs`, `--api-description`, `--replace`, `--force`. |
| `dine connect provider ls`, `dine connect provider rm ID` | List or remove your own services. |
| `dine connect gcp --project ID` | Connect a Google Cloud project with no key, through workload identity federation. `--preset read-only|cloud-run|storage`, `--role ROLE` (repeat), `--client ID`, `--tag TAG`. |
| `dine connect azure` | Connect an Azure account in one Microsoft sign-in, with no client secret. `--tenant`, `--app`, `--subscription`, `--resource-group`, `--role`, `--resource` (repeat), `--label`, `--tag`, `--yes`, `--remove NAME`. |
| `dine connect azure-app add CLIENT_ID --redirect-uri URL` | Set the fleet's Entra app that Connect Azure goes through. `--label`, `--cert-out FILE` (default `dine-azure.pem`). Also `azure-app ls` and `azure-app rm ID`. |
| `dine connect aws-template URL` | Where dinery's CloudFormation template for Connect AWS is hosted in S3. |
| `dine connect github limit NAME` | Set what a GitHub App connection's tokens reach: `--repo OWNER/NAME` (repeat; none: every repository the app is installed on), `--workflows` (may change workflow files), `--as NAME` (a second connection with these limits instead). [connectors.md](../connectors.md#github) |

[connectors.md](../connectors.md) explains each.

### Clouds, clusters, databases, plug-ins and SSH

| Command | What it does |
| --- | --- |
| `dine cloud add aws --access-key-id ID` | Store an IAM access key; the secret is read from stdin. `--role-arn`, `--external-id`, `--session-policy FILE`, and limits: `--service`, `--region`, `--action` (each repeatable), `--name`. |
| `dine cloud add gcp --key-file FILE` | Store a service account's JSON key. `--scope` (repeat; default `cloud-platform`), `--name`. |
| `dine cloud add azure --tenant-id T --client-id C` | Store a service principal; the secret is read from stdin. `--subscription-id`, `--resource` (repeat), `--name`. |
| `dine cloud ls`, `dine cloud rm NAME` | List cloud accounts, or delete one. [cloud.md](../cloud.md) |
| `dine kube add` | Store one kubeconfig context. `--kubeconfig FILE`, `--context`, `--name`, `--namespace` (repeat), `--read-only`, `--cloud NAME` (for EKS, GKE or AKS). |
| `dine kube ls`, `dine kube limits NAME`, `dine kube rm NAME` | List clusters, replace a cluster's limits (`--namespace`, `--read-only`), or delete one. [kubernetes.md](../kubernetes.md) |
| `dine db add NAME --host H --database D --user U --network N` | Store a Postgres database; the password is read from stdin. `--engine postgres`, `--port` (default 5432), `--sslmode verify-full|require|disable`, `--tls-name`, `--ca FILE|rds`, `--read-write`, `--statement-timeout SECONDS`, `--tag`. |
| `dine db ls`, `dine db guard NAME`, `dine db test NAME`, `dine db rm NAME` | List databases, replace a guard (`--read-write`, `--statement-timeout`), log in from this machine to check what its role may do, or delete one. [databases.md](../databases.md) |
| `dine cred-plugin install DIR` | Install a credential plug-in from its folder (the owner at the machine only). `--exec FILE`, `--upstream HOST:PORT` (repeat), `--name`, `--port`. |
| `dine cred-plugin add NAME --plugin P` | Store a credential a plug-in serves: `--field name=value` (repeat), secret fields on stdin, `--tag`. |
| `dine cred-plugin ls`, `dine cred-plugin rm NAME` | List installed plug-ins, or remove one (its processes and sessions end). [credential-plugins.md](../credential-plugins.md) |
| `dine ssh-key gen NAME --host HOST` | Make an Ed25519 key and print its public key. `--label`. |
| `dine ssh-key add NAME --host HOST` | Store an existing OpenSSH Ed25519 key. `--file FILE` (else stdin), `--label`. |
| `dine ssh-key ls`, `dine ssh-key rm NAME` | List keys, or delete one. |
| `dine ssh-key hosts NAME [HOSTS...]` | Print a key's hosts, or replace them. |
| `dine ssh-key pin NAME HOST`, `dine ssh-key unpin NAME HOST` | Pin a host's key (`--key "type base64"`, else what the host answers), or forget it. |
| `dine ssh-key log [NAME]` | The latest signatures dinery made or refused. [ssh-keys.md](../ssh-keys.md) |
| `dine github usage` | GitHub calls in the last hour and each GitHub token's limits now. |

Grant any of these to a sandbox with `dine new --cred NAME` or `dine cred grant WS NAME`.

## Profile, workflows and schedules

| Command | What it does |
| --- | --- |
| `dine profile` / `dine profile show` | Show the git identity, whose instructions sandboxes get, the plugins, how much learned memory travels with them, and the files every agent gets. |
| `dine profile import` | Copy skills, agents, commands, prompts and your git identity from your home directory. Your own `~/.claude/CLAUDE.md`, `AGENTS.md` and memory are not copied. `--claude-md PATH` and `--agents-md PATH` give sandboxes instructions of yours, read after dinery's own. `--dry-run` lists what would be imported. |
| `dine profile plugins ls\|add NAME\|remove NAME` | The Claude Code plugins sandboxes get: none until you add one installed on this machine. |
| `dine profile git NAME EMAIL` | Set the git name and email agents commit with. |
| `dine profile put PATH [FILE]` | Add or replace a file, like `.claude/CLAUDE.md`, from `FILE` or stdin. |
| `dine profile cat PATH`, `dine profile rm PATH` | Print or remove a file. |
| `dine profile learn on\|off` | Let the project memory agents write flow back into the profile and so to your later agents (never instruction files such as `~/.claude/CLAUDE.md`, never from untrusted sandboxes or the orchestrator, never into the orchestrator). Off by default. |
| `dine workflows ls` | List workflows (saved agents with locked settings). `dine agents` is the same command. |
| `dine workflows show ID` | Everything about one, and its recent starts. |
| `dine workflows set ID` | Create one, or change it. Flags left out keep what it has. |
| `dine workflows start ID [PROMPT]` | Start one with exactly its settings. `--no-attach`. |
| `dine workflows rm ID` | Delete one. |
| `dine schedule add [PROMPT]` | Start agents on their own, once (`--at "2026-11-24 09:00"`) or on a cron (`--cron "0 9 * * 1-5"`). |
| `dine schedule ls` | The fleet's schedules, with next time and last result. |
| `dine schedule pause ID`, `resume ID`, `run-now ID`, `rm ID` | Stop one firing, let it fire again, run it once now, or delete it. |

`dine workflows set` flags: `--name`, `--icon` (a Lucide icon name), `--description`, `--agent`, `--model` (`default` clears it), `--instructions`, `--prompt`, `--repo` (repeat), `--cred` (repeat) or `--no-creds`, `--machine NAME|any`, `--cpus`, `--memory`, `--browser-profile` (repeat; `none`), the network flags, and these `on|off` switches: `--delegate`, `--untrusted`, `--bare`, `--bare-notify`, `--notify`; plus `--done-title TEXT`. [workflows.md](../workflows.md)

`dine schedule add` flags: `--custom ID` (start a workflow with its settings), `--at` or `--cron`, `--tz ZONE`, `--agent`, `--name`, `--machine NAME|any`, `--repo` (repeat), `--keep N|all` (finished runs whose sandboxes are kept; default 0), `--cred` or `--no-creds`, `--allow-delegate`, `--allow-grandchildren`, `--bare`, `--bare-notify`, `--browser-profile`, `--cpus`, `--memory`, `--overlap` (start even while the last run goes), and the network flags. [schedules.md](../schedules.md)

### Chrome profiles

| Command | What it does |
| --- | --- |
| `dine browser profile ls` | Your Chrome profiles, the sites each is signed in to, and when an agent last used it. |
| `dine browser profile new NAME` | Make one: sign in to sites from the app, then press Enter here. `--from DIR` takes a Chrome profile folder instead. |
| `dine browser profile update NAME` | Sign in to more sites, then press Enter. |
| `dine browser profile set NAME` | `--rename NEW`, `--read-only on|off`. |
| `dine browser profile rm NAME` | Delete one. |

## Fleet, devices and relays

| Command | What it does |
| --- | --- |
| `dine invite` | Let another machine join this fleet: prints a `dine join` command. |
| `dine join TOKEN` | Join another machine's fleet, with the token from its `dine invite`. |
| `dine fleet` | List the fleet's machines and devices. |
| `dine revoke ID` | Remove a device or machine from the fleet for good. |
| `dine device add KEY` | Admit a device by the key its sign-in screen shows. `--name NAME` (default `device`). |
| `dine device approve CODE` | Let in the device whose sign-in screen shows `CODE` (like `BCDF-GHJK`). |
| `dine device key` | Sign this machine's CLI in as a device of the fleet, so `--on`, and `dine new --cred` and `dine handoff --cred` on a worker, work. On a worker the CLI then gives what a device may: the fleet's credentials and, when the fleet has one owner, that person's own. Prints the key. |
| `dine machine show` | This machine's settings for new sandboxes. |
| `dine machine set` | Change them: `--pi-models FILE` (`-` for stdin, `none`), `--pi-default-model PROVIDER/MODEL`, `--lan-hosts HOSTS`, `--network NAME:wireguard:RANGES` (repeat; `none`), `--sandbox-cpus N` and `--sandbox-memory SIZE` (the size of a new sandbox when `dine new` names none; `none`: half the machine's CPUs, 4 to 16, and a quarter of its memory, 4 to 16 GB), `--control-plane`. [resize.md](../resize.md) |
| `dine machine rename MACHINE NAME` | Rename a machine everywhere (1 to 32 letters, digits, spaces, dots, dashes and underscores). |
| `dine machine check` | What this machine needs as the control plane or a worker, with the command that fixes each. |
| `dine machine grants` | On the control plane: which sandbox holds which credentials and why, and the log of every grant, refusal and handout. |
| `dine relay` | Show the relay the fleet uses. |
| `dine relay set URL`, `dine relay reset` | Move the whole fleet onto this relay, or back onto n0's public relays. |
| `dine relay enable --host NAME --contact EMAIL` | Run the fleet's own relay on this host. `--access-port PORT`. [relay.md](../relay.md) |
| `dine relay check`, `dine relay disable` | What the relay here needs, or stop running it. |
| `dine relay allow-ports [BINARY]` | As root, once: let the relay binary bind ports 80 and 443. |
| `dine lan-proxy` | Pin the LAN-open sign-in proxy's address and print the proxy config. `--address IP` (repeat), `--host NAME`. [users.md](../users.md) |

## Notifications and voice

| Command | What it does |
| --- | --- |
| `dine mail set HOST --from ADDRESS` | Send the fleet's email through this server. `--port` (default 587), `--tls`, `--user`, `--password-stdin`. The password stays on this machine. |
| `dine mail show`, `dine mail test`, `dine mail off` | Show the server, send a test email, or turn email off and forget the password. [notifications.md](../notifications.md) |
| `dine voice show` | The speech servers voice uses. |
| `dine voice speak --url URL` | Speak through this text-to-speech server. `--api pocket-tts|speech|piper`, `--voice`, `--model`. |
| `dine voice off` | Turn voice off for the fleet. [speech-services.md](../speech-services.md) |

## Audit

| Command | What it does |
| --- | --- |
| `dine audit [WS]` | Every request dinery made for the sandbox with a credential it never holds (a cluster), and every one it refused. |
| `dine audit net` | Every outbound call of this machine's sandboxes: where, how much, with which credential. Filters: `--sandbox`, `--user`, `--host`, `--cred`, `--since`, `--until`, `--blocked`, `--kind`, `--limit`, `--summary`, `--fleet`. Off unless `DINE_NET_AUDIT=1`. |
| `dine audit verify` | Check the network log's hash chains on this machine. |

## Restart checks

`dine deploy-check save FILE` records every sandbox and agent before a `dined` restart; `dine deploy-check compare FILE` afterwards fails, listing each one the restart disturbed.

## Inside a sandbox

In a sandbox, `dine` is a link to `dine-guest` and takes a different, small set of commands (`crates/dine-guest/src/cli.rs`):

| Command | What it does |
| --- | --- |
| `dine new [REPO...] [--agent A] [--machine NAME] "prompt"` | Start an agent in a new sandbox; prints its id. |
| `dine ls` | This sandbox and the sandboxes it started. |
| `dine show AGENT [--lines N]` | An agent's status and the end of its terminal. |
| `dine wait AGENT [--timeout SECS]` | Wait until the agent stops working. |
| `dine send AGENT "text"` | A follow-up prompt, typed in once it is ready. |
| `dine agent SANDBOX [--agent A] "prompt"` | Another agent in this sandbox or one it started. |
| `dine notify [--title T] [--email] [--push] "message"` | Tell the owner something. |
| `dine artifact publish FILE [--title T]`, `dine artifact list` | Keep a Markdown or HTML page for the owner to open in the app. [artifacts.md](../artifacts.md) |
| `dine call --to NUMBER --business NAME --for NAME "goal"` | Ask the owner to approve a phone call. `dine call show ID`, `dine call list`. [calls.md](../calls.md) |

`new`, `ls`, `show`, `wait`, `send` and `agent` work only where the owner turned on "Allow agents to start other agents". `notify`, `artifact` and `call` work everywhere.
