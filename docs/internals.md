---
title: Internals
weight: 5
description: "The design in detail, for contributors and the curious: protocols, the fleet log, previews, policy changes, credentials and the gVisor backend."
---

# Internals

How dinery is built and why, in detail. Start with the [overview](architecture.md) and the [security model](security-model.md); this page is for contributors and anyone who wants the mechanism. [The spec](notes/spec.md) has the goals.

## Facts measured before this design

Each choice below rests on a prototype run on a Linux x86_64 host with KVM and microsandbox 0.7.15 (Nov 2026).

| Question | Result |
| --- | --- |
| Can an iroh client run in a browser? | Yes. iroh 1.4.1 builds for `wasm32-unknown-unknown` (5.2 MB before compression). Chromium connected and echoed through a relay in 335 ms, WebKit in 442 ms. |
| Do iroh's default relay URLs work in Safari? | No. iroh writes them as fully qualified names with a trailing dot (`euc1-1.relay.n0.iroh.link.`). WebKit rejects the TLS certificate for that name. dinery always writes relay URLs without the trailing dot. |
| Does a browser client need a discovery service? | No. The app's `config.json` (from `dine web-config`) and the fleet list carry each machine's relay URL, so the client dials `EndpointAddr { id, relay_url }` directly. dinery never publishes to or queries the n0 DNS service. |
| Can a service worker serve a preview from an opaque origin (`Content-Security-Policy: sandbox`)? | No. In Chromium and WebKit the worker sees only the navigation. Images, scripts and `fetch` from the sandboxed page skip the worker and fail. Previews need their own real origin. |
| Can the host reach a port inside a sandbox? | Not by IP. The guest network is user-space and the guest address is not routable. `msb exec --stream <sandbox> -- <forwarder>` gives a byte pipe to any guest port in 61 ms, with no restart. |
| Can a sandbox reach the host? | No. Requests from the guest to the host LAN address, the gateway, the Docker bridge, the router and `169.254.169.254` all fail or get HTTP 403. The public internet works. |
| Which sandbox changes apply live? | `msb modify` changes CPU, memory, environment and labels live. Published ports and secrets need a restart. Network rules and volumes are set at create time. |
| Do terminals survive the client? | Yes. `msb exec -d -t` starts a runtime-owned job with a PTY that keeps running after the caller exits. |
| How sandboxes share memory | Each sandbox runs in its own systemd scope with a `MemoryMax` of its size plus 512 MiB; `dined` never starts one past what the host backs (memory or cgroup limit, less a reserve), and promises up to four times the CPUs. Overcommitting memory once let one VM's OOM take `dined`'s unit and every VM down. Admission counts each sandbox at its measured working set: on Linux its unit's cgroup, on macOS (no cgroups) what `msb metrics` says its VM holds of the host. [sandbox-units.md](notes/sandbox-units.md). |
| Memory on the dev host | The user's cgroup is capped at 3 GB. A sandbox above about 1.5 GB is killed by the OOM killer and shows `crashed`. |

## Components

The [overview](architecture.md#the-pieces) has the diagram.

### `dine` (one binary)

The `dine` binary holds both the CLI and the daemon. `dine daemon` runs `dined`. One binary means one download, one checksum and one version to keep in step.

- **`dined`** runs as the user, not root, as a systemd user service (a launchd agent on a Mac; as root on Linux machines without KVM, see [below](#linux-without-kvm-the-gvisor-backend)). It owns all state for its machine. Agents keep running when every client is gone because the sandbox and its PTY jobs belong to the microsandbox runtime, not to a client connection. They keep running when `dined` is gone too: each sandbox's VM runs in a systemd scope of its own under `dine-sandboxes.slice`, never in `dined.service`, and a restarted `dined` adopts running sandboxes without resuming them ([sandbox-units.md](notes/sandbox-units.md)).
- **`dine` CLI** talks to the local `dined` over a Unix socket. It can also talk to a remote `dined` over iroh with its own device key.

### dine-guest

A static musl binary that `dined` copies into each sandbox at `/.dine/bin/dine-guest`. It runs only inside the guest and only when `dined` calls it through `msb exec`. Subcommands:

- `session run <id> -- <cmd>`: start a command in a PTY, keep a 2 MiB scrollback ring (a late viewer first gets the terminal modes, such as the alternate screen and mouse reporting, that output cut from its front had set), serve attach requests on `/run/dine/<id>.sock`.
- `session attach <id>`: bridge stdin and stdout to that socket with dinery's terminal framing (data, resize, status, exit).
- `connect <port>`: bridge stdin and stdout to `127.0.0.1:<port>`.
- `ports`: print listening TCP ports from `/proc/net/tcp` and `/proc/net/tcp6`.
- `profile apply`: write the agent profile (JSON on stdin) into the agent's home, and remember what memory it wrote. It also makes the profile's Claude Code plugins installed and enabled ([agents.md](agents.md#claude-code)).
- `profile collect`: print, as JSON capped at about 1 MB, the project memory files (`~/.claude/projects/<key>/memory/*.md`; never `~/.claude/CLAUDE.md` or another instruction file) that differ from what `profile apply` last wrote, with both versions. Skips symlinks and oversized files. `dined` uses it only when the owner turned learning on, never for a bare sandbox, one that reads untrusted input or the orchestrator, and checks every entry like a profile change (`profile::learnable_path`). The orchestrator is written no project memory.
- `hook <event>`: called by agent hooks (Claude Code `Notification`, `Stop`, Codex `notify`) to report status to the session.
- `uplink`: `dined` holds it open in each running sandbox whose owner allowed its agents to start agents (off by default). It serves `/run/dine/dined.sock`, where `dine` in the sandbox (a link to dine-guest) sends the few requests a sandbox may make to start and talk to child agents ([delegation.md](delegation.md)).
- `guide`: writes the delegation guide into the agent's home as a skill.

The agent runs as the unprivileged `dine` user, but code in the guest may still gain root and replace or kill dine-guest. That is acceptable. dine-guest has no secrets and no authority, and `dined` treats every byte it returns as untrusted input.

### Web app

One TypeScript app with no framework beyond Preact, built with esbuild. It runs in desktop browsers and installs to the iPhone home screen. The iroh client is a Rust crate (`dine-web`) compiled to wasm.

Browsers cannot send UDP, so the browser always uses the relay path. The relay forwards QUIC packets it cannot decrypt.

The app is static files. It can be served from several places, all equal:

1. `dine app` serves it from inside the binary on `http://127.0.0.1:7433`. A loopback origin is a secure context, so service workers and the iroh client work.
2. `dine lan-app on` also serves it on the machine's private address, over plain HTTP, for a phone on the same Wi-Fi.
3. Any static HTTPS host you run, for phones away from home ([ios.md](ios.md)). `dine web-export DIR` writes the files.
4. The desktop and iPhone apps bundle the same files.

The project's GitHub Pages site shows the app only in demo mode, with no machine behind it.

### Desktop app

`desktop/` wraps the same web app in a Tauri 2 window, on Linux (WebKitGTK 4.1, described here) and on Apple-silicon Macs ([desktop.md](desktop.md#mac)). The built `web/dist` is compiled into the binary and served from `tauri://localhost`, so the app starts with no server. The wasm iroh client runs in WebKitGTK unchanged and reaches the relays over `wss:`. The native side is small: it keeps the window on the bundled app and hands every web page and preview to the system browser, allows the notification permission only, keeps one running instance (a second launch brings it to the front), and remembers the window size. It signs in like every device, by being added on the machine (`dine device add`). WebKitGTK has no Web Push, so the app raises desktop notifications from its own live connection while it runs. [desktop.md](desktop.md) has the details. It is its own Cargo workspace, so nothing else needs WebKitGTK.

### Relays

By default dinery uses the n0 public relays through dotless URLs (`DINE_RELAY=<url>` points one `dined` elsewhere). `dine relay enable` runs the fleet's own iroh-relay on a host, admitting only current fleet members through an access check `dined` answers on loopback, and `dine relay set <url>` moves every machine and app onto it with no n0 relay left as a fallback: [relay.md](relay.md). Relays see only ciphertext and endpoint ids.

## Data model

Each machine's state lives under `$XDG_DATA_HOME/dine` (default `~/.local/share/dine`), mode `0700`, with `dined` as the only writer. The fleet's own state (credentials, profile, schedules, ...) lives on one machine only, the control plane, in a SQLite database ([below](#control-plane-and-workers)).

```
identity                iroh secret key, sealed, 0600
fleet.json              signed fleet log
workspaces/<id>.json    workspace spec, policy and agents (JSON, atomic rename)
machine.json            this machine's settings: LAN hosts, memory ceiling, stall window, networks
push.sealed             VAPID key pair and push subscriptions, sealed
state.db                the control plane only: the fleet's state, secrets sealed
```

[Configuration files](reference/config.md) lists the rest. The types are in `crates/dine-proto/src/lib.rs` (`WorkspaceInfo`, `AgentInfo`, `PolicyChange`) and `crates/dine/src/model.rs`.

A sandbox's policy (network rules, granted credentials, mounts, ports, CPUs and memory) is the one place every outside change lands. Applying a change is a pure function, `policy::apply(old, change)`, that validates it and returns the new policy; [below](#changing-a-sandbox-from-outside) is how a running sandbox takes it. Resizing decides separately whether a size change applies live (`resize.rs`).

### Fleet

A fleet is the set of machines and clients that trust each other. It is an append-only log of signed operations:

```rust
struct FleetOp { kind: OpKind, subject: EndpointId, name: String, signer: EndpointId, at: u64, sig: Signature }
enum OpKind { Genesis, AddMachine { relay: RelayUrl }, AddClient, Revoke }
```

Rules:

- The first machine writes `Genesis` for itself.
- An op is valid when its signature verifies over the canonical encoding of every other field and its signer is a machine of the fleet. Devices never sign fleet ops.
- Authority is the control plane's. `AddClient` and `Revoke`, the fleet relay setting and the marks that make a device a sign-in gateway (beside the ops, like the relay) count only when the current control plane signed them, or when the handover that made it control plane sealed them. Any machine may sign `AddMachine` (an invite) and its own self-add (a rename or a relay move). So a worker can neither let a key in nor revoke one, whatever log it syncs.
- The control plane moves by numbered handovers, beside the ops: handover *n* + 1 counts when the control plane of handover *n* (the genesis machine for the first) signed it; of several, the highest subject key and signature win, so every machine picks the same. Each machine also keeps the handover it accepted for each number (`fleet-pins.json`, never synced), so one signed later for a number already taken, by a former control plane whose key was stolen, never counts there; `dined` logs such a second signature as an error. Each handover seals the id (SHA-256 of the signature) of every authority entry that counted, and excludes what its subject signed before while it was not the control plane, so a former control plane, now a worker, signs nothing that counts. A worker's own claim, however late it is dated, counts for nothing; the control plane itself cannot be revoked until it hands its role on.
- A log from before handovers is read by the old rules (any machine's adds and revokes, the latest claim) until its genesis machine, at its next start, writes the first handover: to itself when it holds the control plane's database, else to the control plane the old rules name. It seals every revoke those rules counted, and only the devices and relay settings it or that control plane signed: a device another machine let in under the old rules must be let in again, and no device becomes a sign-in gateway by its name (the control plane marks its own gateway at start; another machine's needs `dine device add KEY --gateway` there).
- Membership is every subject with a valid add, minus every revoked subject. Revocation is permanent. A revoked device that comes back must sign in again with a new key.
- Revoking a key also drops every member whose only valid add was signed by that key. The CLI and the app show that list before the revoke.
- Logs merge by union. Ops are ordered by `(at, hash)`. Concurrent ops commute because the rules above depend only on the set.

Clients do not need to sync the log. They read the member list from any machine they reach and connect to every machine on it.

A new machine joins with `dine invite` on a member machine and `dine join <token>` on the new one. The token carries the inviting machine's id, relay URL and a one-time code (128 random bits, single use, 10 minute expiry; a wrong code spoils no other). The new machine dials ALPN `dine/join/1`, the inviting machine appends `AddMachine` for it, and the new machine adopts that log. Machines push their log to every other machine over `dine/fleet/1` whenever it changes and every 30 seconds, and merge what comes back. After every merge, a machine closes connections and drops preview grants of keys that are no longer members, so a revoke on one machine reaches the others within seconds. Clients see a new machine on their next connect and never sign in again. A machine whose relay moved announces it with a newer `AddMachine` that it signs itself; only such self-signed announcements can change a machine's relay, so no other member can pin it somewhere wrong.

Renaming a machine (`dine machine rename <id|name> <new name>`, or from the app) is the same self-signed `AddMachine` with the new name and the current relay, so no new op exists and every `dined`, old or new, reads the new name from the log it already syncs. The machine dates it after its own last op, so the latest rename wins even within a second. Names are 1 to 32 letters, digits, spaces, dots, dashes and underscores, and unique in the fleet ignoring case. Only the machine being renamed can sign its name: a rename asked of another machine is passed on to it over `dine/fleet/1`, and that machine passes nothing on again. A machine running a `dine` from before renames closes the stream on the request it cannot read, so the rename fails with an error and that machine keeps its name until it is updated; it still learns every other machine's new name through sync. A machine keeps its fleet name across restarts; changing its hostname no longer renames it.

### Control plane and workers

One machine of the fleet is the control plane: the first machine, or the subject of the latest handover (`dine machine set --control-plane --to MACHINE` on the control plane; see Fleet above). Handovers sit in the fleet log beside the ops, like the fleet relay setting, and merge by union, so every member computes the same answer; a `dine` from before them reads the log and ignores them.

The control plane owns one SQLite database (rusqlite with bundled SQLite; WAL mode, `synchronous=FULL`, foreign keys on, `secure_delete` on, every write in a transaction, the schema migrated in place by `PRAGMA user_version`). It holds credentials and connectors (the Google OAuth client included), the agent profile (git identity, instructions, skills, memory, people and roles, notification and mail settings, default networks, Pi's models and default model), default credential grants, workflows, schedules and their run history. Every secret value in it is sealed on its own with XChaCha20-Poly1305 under a key kept outside the data directory (systemd's `LoadCredential=`, else a 0600 key file), bound to its row.

Workers hold none of it on disk:

- A request for the fleet's state that reaches a worker (from the CLI, a device or the LAN proxy) is passed to the control plane as `ToControlPlane`, with who asked and, when it changes anything, their signature (`dine_proto::control::SIGNED_OPS`: a device's, the CLI's device key's, or the worker's sign-in gateway's for a person). The control plane takes nothing unsigned but a person's sign-in picture and learned memory; anything else, reads included, only with a signature made for that worker, within 10 minutes, once, by a device of the fleet (a person only through a gateway), asking for exactly that, and checks it with the signer's rights. The worker passing it on is the connection's key, never one it names.
- A worker starting a sandbox asks for the credentials that sandbox is granted, and only those (`CpCredentials`), and keeps them in memory for every msb call on it. OAuth refresh tokens and client secrets never leave the control plane: it refreshes access tokens itself and tells workers (`CredsChanged`), which hand the new token to running sandboxes live.
- The agent profile reaches workers through the fleet sync, into memory, from the control plane only. A change a worker makes itself (a sign-in picture, learned memory) is passed to the control plane.
- Schedules fire on the control plane. It picks the machine (the most free memory, from the room each machine reports in the fleet sync) and has that worker boot the run (`RunStart`), asks it how the run goes and gets the result back (`RunCheck`), and has it remove the run's sandbox when the run is no longer kept (`RunCleanup`). A workflow started "here" on a worker is a run the worker boots and the control plane watches.

What stays on each machine, and why, is listed in [control-plane.md](control-plane.md#what-lives-where): its sandboxes with their repositories and checkpoints, and its hardware facts.

**When the control plane is down**, agents keep running on every machine. Starting an agent or a run, and reading or changing fleet settings, fails with an error that names the control plane; schedules wait. Nothing falls back to an older copy. The app shows the fleet settings as waiting for it by name. A worker restarted meanwhile cannot load its sandboxes' credentials until the control plane answers, so its running agents cannot be attached to or changed until then.

**Migration.** On its first start the control plane imports the JSON state every machine kept before (its own, then each worker's over the fleet connection), keeps both versions of a real conflict and lists it in the app, then has each machine delete its old copy, secrets included ([control-plane.md](control-plane.md#importing-the-old-state)).

## Protocols

### Transport and authentication

Every connection is QUIC through iroh. iroh authenticates both ends by key during the TLS handshake, so the remote `EndpointId` of a connection is verified. `dined` maps that id to a principal before it reads one byte of application data:

| ALPN | Who | Principal |
| --- | --- | --- |
| `dine/client/1` | fleet client (app, remote CLI) | `Client(id)` if a current member, else the connection closes |
| `dine/join/1` | a machine with an invite code | `Joining`: may send one `JoinFleet` request |
| `dine/pair/1` | a device not in the fleet yet | `Pairing(id)`: may ask to join and bring a one-time code ([pairing.md](pairing.md)) |
| `dine/fleet/1` | another machine | `Machine(id)` if a current member: `SyncFleet`, and `RenameMachine` for its own name |
| `dine/preview/1` | a preview origin key | `Preview(grants)`: may open a `Tunnel` to the granted ports, until each grant expires |

The local Unix socket at `$XDG_RUNTIME_DIR/dine/dined.sock` is mode `0600`. `dined` checks the peer uid with `SO_PEERCRED` and maps it to `Owner`.

### Requests

Each request opens a new bidirectional QUIC stream (or a new Unix socket connection). The first frame is a request, the next frame is the response. Frames are a 4-byte big-endian length followed by JSON, at most 1 MiB. Some requests then switch the stream to a raw mode:

- `Attach { agent }` switches to terminal frames: `[type u8][len u32][payload]` with types `data`, `resize`, `status` and `exit`. A client that attaches again says how much of the output it has, and gets `at` and only what came after that; when the session no longer has all of that, `at` names where the scrollback it gets starts, and the client clears its screen.
- `Tunnel { workspace, port }` switches to raw bytes to and from that port in the sandbox.
- `Watch` switches to a stream of event frames (agent status, ports, workspace state).

Requests are a tagged enum (`crates/dine-proto`), so a new request is a compile error in every handler that does not cover it. `authorize(principal, request)` is a pure function with a test per row. Anything not listed is denied. Devices control agents, but actions that give lasting access to the machine are for the local owner only: adding a device by its key, creating invites, joining a fleet, mounting host folders, and setting the control plane, the relay and self-update. A signed-in device may let a new device in by the code it shows ([pairing.md](pairing.md)); the devices it let in leave the fleet with it. A device may remove other devices, but only the owner may remove a machine. Renaming a machine grants nothing and can be undone, so it is a device's right (LAN-open included), like removing a device. A lost phone can therefore not widen its own reach.

### LAN-open mode (temporary, off by default)

`dine daemon --lan-open` (or `DINE_LAN_OPEN=1`, which the installer keeps on upgrade) also listens for WebSockets on `0.0.0.0:7435`, any path. Each WebSocket is one request stream: the client's binary messages are the bytes it would write to an iroh stream, `dined`'s bytes come back as binary messages, and either side closes the WebSocket when the stream ends. A text message ends the stream. There is no sign-in and no key: the principal is `LanOpen`, with exactly a device's rights: no `Join`, `AddClient`, `CreateInvite`, `Mount`, and no removing a machine, on this machine or any other it forwards to.

- **Origin.** A browser lets any website open a WebSocket to a LAN address, so the handshake is refused with 403 unless its single `Origin` header is the origin of `DINE_APP_URL` or one listed in `DINE_LAN_ORIGINS` (comma separated, for tests and local use; `*` means nothing). A missing Origin is refused.
- **Limits.** At most 64 connections sending their handshake head at once, 8 from one address, each within 5 seconds; at most 64 WebSockets at once, a slot taken only once the proxy's secret checked (more get 503); a connection not from a pinned proxy address is closed before a byte is read; an 8 KiB handshake head, messages up to one frame (1 MiB plus its length), and a WebSocket with no message either way for 5 minutes is closed, as tunnels are. Request bodies are never logged.
- **No issuer.** Preview grants, LAN preview links and push subscriptions made in this mode on this machine record no device, like the owner's: revoking a device does not remove them, and they last until they expire or are removed. On other machines they record the gateway key (below), so revoking the gateway removes them.
- **Other machines.** `/ws?machine=<id>` reaches another machine of the fleet; no `machine`, an empty one or this machine's id is this machine. Anything else (a bad id, a device key, a key outside the fleet) is answered with an error frame, and nothing is ever forwarded to a key that is not a machine in this machine's fleet log. Forwarding works with machines running an older `dined`, which accept fleet devices on the client ALPN only:
  - *The gateway key.* With `--lan-open`, `dined` makes a second secret key once (`lan-gateway` in its data directory, mode 0600) and admits it as a client named "<machine name> LAN gateway" through the normal fleet log, so fleet sync carries it to every machine (about 0.2 s after a join in `scripts/e2e-lan-open.sh`; sync pushes on every change and every 30 s). Joining another fleet admits it there too. It shows in `dine fleet`.
  - *Forwarding.* `dined` reads the stream's first request itself and refuses it with the same `not allowed` unless LanOpen may send it; it also refuses removing any machine of the fleet, whatever the other machine allows a device. An allowed request is sent byte for byte on a new stream of one iroh connection per machine, dialed on the client ALPN with the gateway key, and from then on bytes are copied both ways without being parsed (terminal frames, tunnel bytes, Watch events). The other machine checks its own fleet log as for any device. A machine that does not know the gateway yet closes the connection before reading the request; `dined` then pushes its fleet log to it and sends the request once more. Pings and the 5 minute idle limit are those of the WebSocket, as for this machine.
  - *Revoking.* `dine revoke <gateway id>` (on any machine, or from the app) closes the gateway's connections and every forward then fails with "this machine's LAN gateway was removed from the fleet; restart `dined` with --lan-open to add a new one". `dined` does not add it back while it runs. A revoked key can never rejoin the fleet, so the next start with `--lan-open` makes a new key and admits that.

The risk: anyone who reaches port 7435 with an allowed Origin controls the agents of every machine in the fleet, and Origin is only a browser's promise, not authentication. `dined` logs a warning at startup. Run it only behind an authenticating proxy (for example oauth2-proxy in front of both the app and `/ws`), on a network you trust. That is how the hosted web app is meant to be used: the proxy decides who gets in, and the app never signs in to `dined`. `dined` also checks that the proxy sends its shared secret (`X-Dine-Proxy-Secret`, see [users.md](users.md)): a connection without it is refused, and so is one from an address on the internet; `dine lan-proxy --address` pins the proxy's address too.

### Signing in

This is for a device that reaches the machine over the relay (iroh). A web app reached over LAN-open mode, behind an authenticating proxy, does not sign in.

The app makes its own key pair on first start. It keeps the secret key in the Keychain in the iPhone app and the desktop app, and in the browser's local storage in a browser; the machine list is in local storage. It learns which machine to sign in to from `config.json`, the output of `dine web-config`: the fleet's machines (id, name, relay URL).

Two ways admit the key, and both end with the control plane appending `AddClient` for it to the fleet log, signed by the control plane:

- **A code.** The sign-in screen shows a short code. Someone approves it on a device already signed in (Add a device), or at the machine with `dine device approve CODE`. The new device talks to the machine on `dine/pair/1` meanwhile, as in the OAuth device grant (RFC 8628). [pairing.md](pairing.md) has the details.
- **The key.** Under "Use a terminal instead", the screen shows `dine device add <key> --name <name>` for the owner to run at the control plane.

The app asks the machine every 3 seconds and moves on by itself once admitted.

Google sign-in on a `dine/login/1` channel came first and is gone. `dined` no longer offers that channel, and ignores a `signin.json` an older version left in its data directory.

## Agents and terminals

`dine new <repo> --agent claude "prompt"`:

1. Creates the workspace record and the sandbox (`msb create`), with the policy's network rules and secrets, from a base image that already holds git, Node, Claude Code and Codex.
2. Copies `dine-guest` in, and writes the agent profile (git name and email, `CLAUDE.md`, `AGENTS.md`, skills, plugins) from the control plane into the agent's home (`dine-guest profile apply`).
3. Clones the repo inside the guest into `/workspace/<name>`, so `git` with the user's placeholder token runs in the sandbox, never on the host.
4. Starts `dine-guest session run <agent> -- claude "prompt"` as a detached msb job.

The terminal lives in dine-guest, inside the guest, so it survives client disconnects and `dined` restarts. Each client attach runs `msb exec --stream ... dine-guest session attach`, which replays the scrollback and then streams live output. The web app attaches again each time its tab comes back to view, because a phone drops a page's sockets without telling it, and gets only what it does not have. A client more than 4 MiB behind gets no more output until it has taken what it was sent, then what it missed, or the scrollback again (after an `at`) when that no longer holds all of it. Its connection stays open, so what is typed always gets through. Starting another agent is another detached job in the same sandbox and never touches running ones.

**Status** comes from three sources, best first: agent hooks (`dine-guest hook`), terminal state sequences the agent prints, and output activity (output in the last 3 s means `Working`).

**Resume** after a reboot (only when the VM is not running; a `dined` restart never resumes a running sandbox): `dined` starts each workspace's sandbox and restarts each agent with its resume command: `claude --resume <session_id>` (or `--continue` with no id yet) and `codex resume --last`.

## Previews

`dined` polls `dine-guest ports` every 2 s and lists each sandbox's listening TCP ports in the workspace info. A client opens a port with `Tunnel { workspace, port }`, which turns the stream into raw bytes to and from `127.0.0.1:<port>` inside the guest (through `msb exec --stream ... dine-guest connect <port>`). `dined` never parses what the guest sends back on a tunnel: HTTP from the guest is parsed in the user's browser, the preview service worker, or (previews at their own HTTPS address, home network previews and `dine open`) by dined's HTTP/1 proxy, which reads each browser request to check its cookie and passes the sandbox's answer on with only dine's own cookies and hop-by-hop headers taken off.

- **CLI and desktop**: `dine open <workspace> [port]` listens on a fresh loopback port behind the home network previews' gate (`lan::LanGate`: a one-time link becomes a cookie, checked on every request) and passes each request through a `Tunnel`. The browser tab gets its own origin, `http://127.0.0.1:<n>`, so cookies, WebSockets and dev-server reloads work, and the page cannot read the app's storage.
- **Phone and browser-only**: tapping a port in the app makes a fresh key in the page, asks `dined` for `GrantPreview { workspace, port, key }`, and opens `<preview-origin>/__dine/open.html#<grant>`. The grant (the fresh secret key, the machine, the workspace and the port) travels in the URL fragment, which never reaches a server. The opener page hands it to the preview origin's service worker, removes it from the address bar, and loads `/`. From then on the worker sends every request on that origin through a `Tunnel` on ALPN `dine/preview/1` and parses the response with strict limits (64 KiB head, no header injection, chunked and length-delimited bodies).
- A preview key may open only the port it was granted, and only until the grant expires (12 hours by default). It cannot list agents, attach, or send any other request.

Limits of the preview origin: WebSockets do not pass through a service worker, so live reload does not work there. The browser does not expose cookies to the worker, so pages that need cookies do not work there. One preview origin serves one preview at a time per browser. Code served by one preview can see that preview's grant, which reaches only its own port.

## Network at creation

`Request::New` (and a schedule's `Target`) carries an optional `network`; without one `dined` uses the starter's default (`Profile::network_for`: their own entry in the profile's `networks`, else the `owner` entry, else the public internet). `dined` applies it with `PolicyChange::NetSet` before the first boot, so `policy::restore_args` gives msb the rules at creation and nothing restarts. With an allowlist, the hosts of the sandbox's granted credentials are allowed too (`policy::credential_hosts`), so a granted credential always works. The "dev" host list is `web/src/net-presets.json`, read by both the CLI and the app; `web/src/net-cases.json` holds the flags-to-request, host-validity and default-resolution cases both sides test against.

## Changing a sandbox from outside

Every change goes through `UpdatePolicy { workspace, change }`. The change is one of: allow, deny or allowlist hosts; set or reset the whole network; grant or revoke a credential; add or remove a mount; set CPUs and memory. `dined` validates it (`policy::apply`), saves the new policy, and rebuilds the sandbox:

1. Stop the VM and take a disk snapshot. The snapshot name is saved in the workspace record first, so a crash at any later step resumes from it.
2. Remove the VM and restore the snapshot under the same name with the new flags (`policy::restore_args`: network rules, mounts, resources).
3. Set the secrets (`msb modify --secret ... --restart`), copy dine-guest in, and configure git and Codex for the granted credentials.
4. Resume every agent with its resume command, then delete the snapshot.

This takes about 3 seconds. The disk, the repositories and the agent's session files survive. Running processes, such as a dev server, do not: the agent restarts them. A stopped sandbox saves the change and applies it on its next start. Projects are the exception: adding one is a `git clone` inside the running guest and needs no restart (slice 5).

microsandbox fixes network rules, mounts and secrets when a VM boots, which is why one rebuild path covers every change instead of a table of live and restart cases. Host names, IP ranges and paths are validated before they reach msb, because its rule grammar separates rules with commas and its volume grammar separates fields with colons. Mounting `/`, a system path in the guest or on the host, or any directory that is, holds or sits inside dinery's own state, the database key's folder, a sandbox store or a credential folder of the owner's (`policy::Protected`) is refused. A mounted folder belongs to the agent's user inside the sandbox, so the agent can read every file in it that you can, and change them unless it was mounted with `--ro`; files it makes there belong to you on the host. A writable mount is refused unless `dined` runs with `DINE_WRITABLE_MOUNTS=1` (an agent could plant a `.git` whose config runs on the host the next time someone uses git anywhere under it), and even then adding one of a folder that already holds a git repository is refused. Mounts are checked again before every boot, but a writable mount an agent has since turned into a git repository is made read-only in its saved settings before the next boot, whichever way the sandbox boots (and the owner told), rather than failing it; it stays read-only until the owner mounts it again without `--ro`, so `git init` in a mount cannot leave the sandbox unable to boot, revoke a credential or stop. A writable mount may not overlap another mount (the same folder, or one inside the other): the read-only one would be writable through it, and the agent could delete the inner folder so that no boot could mount it. A credential's variable must look like a credential (ending in `_TOKEN`, `_KEY`, `_SECRET`, `_PASSWORD` or `_PAT`, and not starting with `LD_`, `SSL_` or similar), because its real value is set in the environment of `msb` on the host.

## Credentials

Real values live only on the fleet's control plane, sealed in its database, and in the memory of the machine running a sandbox they are granted to.
**The rule: nothing credential-like is ever inside a sandbox VM, not even a short-lived token.** Real and short-lived values (an OAuth access token, a refresh token, a client secret, a database password) exist only in `dined` and in the proxies on the host that swap or re-sign them. The sandbox holds placeholders and nothing else. dinery has no fallback that hands a sandbox a short-lived credential (no metadata or identity endpoint serving real tokens, no `AWS_CONTAINER_CREDENTIALS_FULL_URI` with real keys); a service that cannot work through a host-side proxy is not supported, and the app says so. `crates/dine/tests/no_secrets_inside.rs` checks it for every kind of credential: each test grants one kind, with values made fresh for it, and searches everything the sandbox was given (variables, files, command lines) for the real values; a new kind without a case fails the test. `e2e_no_secrets.rs` does the same in a real microVM, streaming every process's environment and memory and every file out of the VM and searching them on the host.

A sandbox gets placeholders:

1. `dine cred add github --account work` reads the token from stdin; any machine passes it to the control plane, which stores it.
2. A grant maps that credential to hosts, for example `api.github.com` and `github.com`.
3. `dined` passes the value to `msb` in its process environment only, never in its arguments, with `--secret NAME@host,...`. msb needs the value whenever it may boot the sandbox, so `dined` sets it on every msb call for that sandbox. The guest sees `NAME=$MSB_NAME`, a placeholder. microsandbox's TLS proxy on the host swaps in the real value only in requests to the allowed hosts, including inside HTTP Basic auth, and answers 403 if the placeholder goes anywhere else.
4. Inside the guest, git's credential helper for `github.com` answers with the placeholder, and Codex is logged in with it. Claude Code reads `ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN` directly. Both CLIs were checked against the real APIs with a fake key: the APIs rejected the fake real value, which shows the swap happened.

Agents use long-lived tokens (`claude setup-token`, API keys, fine-grained PATs) so that an OAuth refresh never returns a real token into the guest.

**OAuth refresh credentials** (Google's, imported from the gws CLI with `dine cred import-gws`) are refreshed by `dined` on the host: the refresh token and client secret stay in the vault, and `dined` POSTs them to the token endpoint itself (`oauth::refresh`, RFC 6749 section 6) before the access token expires. The credential's value is the current access token, bound to the `Authorization` header of its hosts. A sandbox holds only its placeholder; each new access token reaches running sandboxes with `msb modify <sandbox> --secret <name>@<hosts>` (the secret's name and hosts only, so msb keeps its placeholder and header rule and rotates the value live, without a restart), once after each boot and after each refresh. [workflows.md](workflows.md#google-credentials-gws) has the details.

**Credential plug-ins** (`cred_plugin.rs`, [credential-plugins.md](credential-plugins.md)) carry the database proxy's design to protocols dinery does not speak: the owner installs a program, `dined` runs one copy per sandbox and credential, confined with Landlock and seccomp (`confine.rs`), hands it the secret on a private socket and each sandbox connection as a socket of its own, and connects it only to its manifest's upstreams.

SSH keys are brokered: the private key never enters the sandbox. The sandbox's `ssh` is dine-guest, which sends only its arguments and input up a pipe `dined` holds open. `dined` picks the granted key whose hosts allow the login, runs OpenSSH's `ssh` on the host with strict checking against host keys pinned on the control plane, and gives it an agent socket made for that one login, which signs only a login bound to a pinned host's session. Only the command's output and exit code go back. [ssh-keys.md](ssh-keys.md) has the details.

## The sandbox's browser

Each sandbox can run Chromium (`dine browser <ws>` or one tap in the app). It runs headless, as the agent user, with the DevTools protocol on the guest's loopback port 9222 and its own profile. Both agents are configured with Playwright MCP pointed at it (`--cdp-endpoint http://127.0.0.1:9222`), so the agent drives the same browser you see.

To watch and click it, the app opens a `Tunnel` to port 9222 and speaks the DevTools protocol itself: HTTP for `/json/list`, then a WebSocket (implemented in TypeScript over the tunnel). It starts `Page.startScreencast`, draws the JPEG frames, and turns taps, scrolls and typing into `Input.dispatchMouseEvent`, `Input.insertText` and key events, scaled by the frame's viewport size. `dined` pipes the bytes and parses none of them. Chrome's sandbox is off (`--no-sandbox`) because the agent user cannot create its namespaces; the microVM is the boundary. A preview key cannot reach port 9222 unless it was granted that port.

## Notifications

Agents, sandboxes, schedules and machine watches produce notices; each is routed by its people's settings to email, the app's bell and Web Push, saved in an outbox, and delivered from there. [notifications.md](notifications.md) covers events, email and the outbox. The rest of this section is Web Push.

`dined` sends Web Push itself. There is no push SDK and no account with a push provider.

- The fleet shares one VAPID key pair (RFC 8292). The first machine makes it; a joining machine receives it in the encrypted join reply. One browser subscription therefore works with every machine.
- The app subscribes once (`PushSubscribe` to each machine it reaches). On iPhone this needs the app on the Home Screen (iOS 16.4 or later).
- Each notice a person's settings send to push goes to the subscriptions that person made. The payload (title, one line, machine id and the app path to open) is encrypted to the browser with RFC 8291 (aes128gcm); the push service sees only ciphertext.
- `dined` posts only to known push services (FCM, Mozilla, Apple, Windows), over HTTPS with the Mozilla root store and no redirects, so a device cannot use it to reach other hosts. A 404 or 410 answer deletes the subscription. Revoking a device deletes its subscriptions.
- Tapping a notification opens the app on what it is about: the agent, schedule or machine.

## Linux without KVM: the gVisor backend

Most cloud VMs have no `/dev/kvm`, so microsandbox cannot run there. `dined` then runs sandboxes with gVisor (`runsc`, release-20261102.0, pinned by SHA-512 in the installer). It picks the backend at startup: msb when `/dev/kvm` opens for reading and writing, gVisor otherwise, and `DINE_BACKEND=msb|gvisor` overrides it. `Backend` in `sandbox.rs` is an enum of the two; everything above it (lifecycle, terminals, tunnels, port polling, the profile, changes) is the same code for both.

gVisor runs every guest system call in its own user-space kernel, so the agent never talks to the host kernel directly. It is a weaker boundary than a microVM (one shared host kernel under the gVisor kernel instead of a hypervisor) and a strong one compared to a plain container.

**`dined` runs as root on these machines.** Rootless runsc needs unprivileged user namespaces, which Ubuntu blocks by default with AppArmor, and the disk and network setup below need root anyway. The installer refuses to install the gVisor backend unless it runs as root.

What gVisor needs from dinery, because microsandbox gave it:

| Need | How the gVisor backend does it (`gvisor.rs`) |
| --- | --- |
| Base image | `oci.rs` fetches the same pinned `node:22-bookworm` image from Docker Hub. The index, the manifest and every layer are checked against the digest that names them. Each layer is unpacked into its own empty directory, so no layer can write through a symlink an earlier layer made; whiteouts become overlayfs whiteouts. The same build script as msb's then runs as root in a gVisor sandbox on top, and its writes become the top layer. Built once by `dine setup` or the first `dine new`, under `~/.local/share/dine-gvisor/base/`. |
| A disk that survives stop, start and rebuilds | Each sandbox is an overlayfs of the base layers plus its own writable layer, which lives in an ext4 image of the sandbox's disk size (`disk.img`, sparse, 20 GiB by default or `DINE_GVISOR_DISK_MIB`), loop-mounted while it runs: a sandbox that writes past it gets "no space left", and the host loses at most the image's size. A sandbox made before images has its folder copied into one at its next start. `runsc` runs with `--overlay2=none`, so writes go to that layer instead of a scratch layer gVisor would throw away. Rebuilding with a new policy is a stop and a boot of the same disk, so gVisor needs no snapshots. |
| exec, terminals, tunnels, port polling | `runsc exec`, whose stdin and stdout are plain pipes. A 1 MB random file piped through `cat` in the guest came back byte for byte. Detached jobs use `runsc exec --detach`; the agent's terminal still lives in dine-guest. |
| Copying dine-guest in | Streamed through `runsc exec` into a new file that is then renamed over the old one, so a running copy is never overwritten. |
| CPU and memory | cgroup limits in the container spec, from the policy. A change reboots the same disk. |
| Network | See below. |
| Credentials | Refused (`policy::gvisor_check`), unless `DINE_GVISOR_CREDS=1`: then dine-net, below. |
| Mounts, per-host rules | Refused (`policy::gvisor_check`), with an error that says why. See below. |

### Network

Each sandbox gets a network namespace with one veth link to the host, a /30 out of `198.18.0.0/16` (reserved for network tests, so not on home or cloud networks). The host forwards and masquerades the sandbox's IPv4 traffic, and one iptables chain (`DINE-GVISOR`, first in `FORWARD`) decides what passes:

- Replies to connections the guest opened come back. Nothing else comes in.
- Traffic to `0/8`, `10/8`, `100.64/10`, `127/8`, `169.254/16` (cloud metadata), `172.16/12`, `192.0.0/24`, the documentation ranges, `192.168/16`, `198.18/15` (other sandboxes), multicast and `240/4` is dropped.
- Everything else, the public internet, passes.
- `INPUT` drops every packet from a sandbox link, so no address of the host itself is reachable, public or private. The link has no IPv6, so the host is not reachable over link-local IPv6 either.

The rules live on the host, outside the gVisor kernel, so root inside the sandbox cannot change them. The guest's `/etc/resolv.conf` is a read-only bind of the host's public upstream name servers (systemd-resolved's real ones), or `1.1.1.1` and `8.8.8.8` when the host only has local or private ones, which the guest cannot reach.

How this differs from msb's default policy: the rules are fixed IP ranges, not msb's host-name rules, so `dine net` cannot change them; DNS goes straight to public resolvers; the guest has IPv4 only.

### What the gVisor backend refuses, for now

- **Credentials**, unless `DINE_GVISOR_CREDS=1`. msb swaps a placeholder for the real value in its TLS-intercepting proxy, so the real value never enters the guest, and dinery will not put a real credential in a sandbox. Without the flag a gVisor sandbox cannot be created, started or changed with a credential granted: `dine new` and the app get "this machine runs sandboxes with gVisor (it has no KVM), which cannot keep credentials out of the sandbox yet", and a new sandbox gets no credentials by default.

  With the flag (experimental), the guest's network namespace holds only `eth0`, paired with `dnet` in the sandbox's usual namespace (the one with the link to the host, behind the firewall below). There `dine-net`, a program shipped beside `dine`, runs microsandbox's own network engine (`microsandbox-network`, the code that swaps placeholders for msb's VMs) on `dnet`'s frames, as `nobody`. dined opens the `AF_PACKET` socket and hands it over with the sandbox's secret rules and a per-machine CA on stdin; the guest trusts the CA's certificate. The engine is the guest's only way out, with msb's own rules (the value only in the credential's header on its hosts, private and metadata addresses refused), and its own connections still pass the host's firewall. Credentials used through dined's own proxies (SSH keys, clusters, databases, plug-ins, cloud accounts, the API guard's hosts) and OAuth sign-ins are still refused. [design/credential-proxy.md](design/credential-proxy.md) has the design, the measurements and the review; `scripts/e2e-dine-net.sh` and `scripts/e2e-gvisor-net.sh` test it against a real runsc.
- **Host folder mounts** and **per-host network rules** (`dine net allow|deny|only`): refused with the same kind of error. The default network policy above always applies.

### Tested how

`scripts/e2e-gvisor.sh` boots a microsandbox VM (root inside, no `/dev/kvm`: a Linux machine without KVM), installs the pinned gVisor release there, builds the base through a real `dined`, and runs the shared e2e tests (`e2e_terminal`, `e2e_previews`, `e2e_projects`) and `tests/gvisor_e2e.rs` against that `dined` with `DINE_BACKEND=gvisor`.

