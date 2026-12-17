# Sprites: sandboxes on Fly.io

Status: design, partly built (see [Slices](#slices)). Nothing here is on unless the control plane holds a `fly` credential and `DINE_SPRITES=1` is set for its `dined`.

## Goal

`dine new ... --on fly` starts an agent in a [Fly.io Sprite](https://docs.fly.io/sprites) when the fleet's own machines are full. Everything else (`screen`, `send`, `attach`, `stop`, `start`, `rm`, the app) works on it as on any sandbox.

## Facts this rests on

Checked against the Sprites docs and the OpenAPI descriptions on 2026-12-17. Not yet checked against the live API (see [Live test](#live-test)).

| Fact | Source |
| --- | --- |
| Two API versions. Sprites 1 is `2026-01-09`; Sprites 2 is `2026-12-01`, sent as the `Sprites-Api-Version` header. Organizations new to Sprites start on Sprites 2. | `docs.fly.io/sprites/sprites-2/overview.md`, both `openapi.json` |
| Create is `POST /v1/sprites` with `{"name", "config": {...}}`. `PUT /v1/sprites/{name}` only updates labels and URL settings. | OpenAPI `2026-12-01` |
| `config` sets `max_cpus` (1 to 16), `max_ram_gb` (up to 32), `max_disk_gb`, `image_url` (an OCI image with a tag or digest), `auto_idle` (`suspend` by default) and `idle_timeout_ms` (10 s to 24 h, 30 s by default). | `SpriteConfig` |
| Idle means no exec, shell, connection or keep-awake lease for `idle_timeout_ms`. A Sprites 2 suspend keeps memory and processes; Sprites 1 sleep keeps only files and services. | `SpriteConfig.auto_idle`, `POST /suspend` |
| `POST /v1/sprites/{name}/keep-awake` with `duration_ms` (at most one hour) holds it awake; `DELETE` releases it. Needs a full-access token. | `keep-awake` |
| `POST /exec` runs a command to completion (NDJSON events, killed after 30 s unless `timeout_ms`, at most 10 min). | `ExecRequest` |
| WebSocket `wss://api.sprites.dev/v1/sprites/{name}/exec?cmd=...` gives a live stream. Without a TTY, each binary message starts with a stream byte: 0 stdin and 4 end of stdin from the client, 1 stdout, 2 stderr, 3 then the exit status from the server. A command keeps running 30 s after its last socket closes, then it is ended. | `websockets/open-an-exec-session.md` |
| Services (`PUT /services/{name}`) are processes the Sprite itself keeps running. | `ServiceDefinition` |
| `POST /checkpoint`, `POST /checkpoints/{id}/restore`, and `POST /fork` copy the disk only. | Checkpoint endpoints |
| `POST /policy/network` sets egress rules: domain rules (with methods and paths), address rules, presets. With rules, only what they allow resolves and connects. Adding the first rules cold-restarts the Sprite. | `NetworkPolicy` |
| `PUT /fs/write?path=...&mode=...` writes a file from the body. | `fs/write` |
| A token may carry `name_prefix` and `max_sprites`. `max_sprites` counts every create the token ever made, failed and deleted ones included. | `CreateTokenRequest` |
| Price: $0.0385 per CPU-hour, $0.021875 per GB-hour of memory, nothing for compute while asleep. The owner's plan allows 3 Sprites. | Pricing page, the owner |

## Where a Sprite fits: a sandbox backend, not a machine

A fleet machine is a `dined` with its own key, its own state and its own sandboxes. A Sprite cannot be one: it has no KVM to run microsandbox, and a `dined` inside it would hold the fleet's secrets on hardware the owner does not control.

So a Sprite is a **sandbox backend**, next to msb and gVisor: `Backend::Sprite` in `sandbox.rs`. The **control plane's `dined` runs it**, because the control plane holds the `fly` credential. Every Sprite sandbox is a workspace of the control plane, with a `backend: sprite` mark in its record, and `dined` picks the backend per workspace instead of once per machine. Terminals, tunnels, the profile, port lists and the app all go through the same `Backend` methods, so they work unchanged.

**The `fly` target.** `--on fly` (and the machine picker in the app) names the control plane with "place it on a Sprite". The CLI's `remote::aim` resolves the reserved name `fly` to the control plane when no machine is called `fly`; `new` then carries `place: sprite`. Every other command needs no mark: the control plane knows which of its workspaces are Sprites. `dine ls` shows them with the place `fly`.

## Lifecycle

Each Sprite is named `dine-<workspace id>`. Nothing outside that prefix is ever touched.

| dine | Sprites API | Notes |
| --- | --- | --- |
| `new` | `POST /v1/sprites` with `name`, `config` (`max_cpus`, `max_ram_gb` from the policy, `image_url` the same pinned `node:22-bookworm@sha256:...` msb uses, `auto_idle: suspend`, `idle_timeout_ms: 300000`), then `POST /policy/network`, then the base recipe (`base.rs`) through exec, then dine-guest through `fs/write` | The recipe runs in each new Sprite instead of being restored from a base snapshot, because a base Sprite would use one of the 3 allowed and the token's `max_sprites` counts every create. |
| `start` | `POST /start` | Exec also wakes a Sprite, so `start` is mostly a no-op. |
| `stop` | `POST /stop` (warm) | Processes end, as when an msb VM stops. |
| pause | `POST /suspend` | Memory and processes are kept; the agent carries on at the next start. Belongs to the pause work (`docs/pause.md`); this backend only answers "suspend". |
| `rm` | `DELETE /v1/sprites/{name}` | |
| snapshot / restore | `POST /checkpoint`, `POST /checkpoints/{id}/restore` | Used where msb uses snapshots for rebuilds. A new sandbox from a snapshot (clone) would be `POST /fork`, which counts as a create. |
| state | `GET /v1/sprites/{name}` | `running` is running; `warm`, `suspended` and `cold` are asleep, shown as running to the owner (they wake on use); `error` is crashed; 404 is gone. A GET does not wake it. |

## Terminals: screen, send, attach

dine-guest already keeps each agent's terminal inside the sandbox and serves it on `/run/dine/<id>.sock`; `dined` only needs a byte pipe to `dine-guest session attach <id>`.

- **`exec_stream`** opens the WebSocket exec without a TTY and maps stdin to stream byte 0, closes with 4, and reads 1 (stdout), 2 (stderr) and 3 (exit). The rest of `dined` takes a `tokio::process::Child`, so `exec_stream` runs `dine sprite-pipe <name> -- <argv>` (the same binary) as that child: its stdin and stdout are the pipe, and the token reaches it on its stdin first, never in its arguments. msb's `exec --stream` is a child process too, so nothing above changes.
- **`exec` and `exec_limited`** use `POST /exec` with `timeout_ms`.
- **`exec_detached`** (the agent's terminal, `dine-guest session run`) cannot be an exec session: Sprites ends one 30 s after its last socket closes. It becomes a **Sprites service** named after the session, which the Sprite keeps running across sockets and suspends with the rest of its memory.
- **`copy_in`** uses `fs/write` (to a new file, then a rename by exec, as for gVisor).

`screen` and `send` are requests to `dined`, which uses the pipe above; they need nothing of their own.

## Awake mid-turn, asleep when idle

A Sprite costs nothing for compute while asleep, so it must sleep whenever no one needs it, and must not sleep under an agent in the middle of a turn.

- **While a turn runs**, `dined` holds a keep-awake lease of 10 minutes and renews it every 3 minutes. It knows a turn runs from the session status dine-guest already reports (working, waiting, idle), read through the same attach pipe. If `dined` dies, the lease runs out within 10 minutes and the Sprite then idles as usual: a crash cannot keep it awake for more than 10 minutes plus `idle_timeout_ms`.
- **When the turn ends** (status waiting or idle), `dined` releases the lease and closes the status pipe. With no socket and no lease, the Sprite suspends after `idle_timeout_ms` (5 minutes). Suspend keeps the agent's process, so the next `send` or `attach` finds it where it was.
- **An attached viewer** keeps it awake through its open exec socket, as it should.
- **`dined`'s background polling must not wake it.** Port lists, vitals, profile learning and the watchdog exec into sandboxes. For a Sprite they first read its state with a GET (which does not wake it) and skip it unless it is `running`. A poller that wakes a sleeping Sprite every few seconds would keep it awake for good and bill it around the clock.

## Projects

- **Git repositories** are cloned inside the Sprite, as in every sandbox. Until Sprites can be granted credentials, only public repositories clone.
- **Work packs and handoffs** are copied in with `fs/write`.
- **Host folder mounts** are refused: the Sprite is on another computer.

## Network

dine's default rule for a sandbox is "the public internet, never the host or private networks". A Sprite is on Fly's network, so the owner's own networks are out of reach by construction. The Sprite's network policy is left with no rules for now (adding rules later cold-restarts it, which is fine before the agent starts).

Per-host rules (`dine net allow|deny|only`) map onto Sprites domain rules, but are refused in the first slices, as on gVisor, until that mapping has its own tests.

dine's network audit (`netlog`) does not see a Sprite's traffic. Sprites 2 has an egress audit (`GET /policy/network/audit`); reading it into the audit log is later work, and the app says "not audited" for these sandboxes until then.

## Credentials

**Decision: a Sprite gets no credentials.** `dined` refuses to create, start or change a Sprite sandbox with any credential granted, the same way it refuses on gVisor (`policy::sprite_check`), with the error "Sprites run on Fly.io, where dine cannot keep credentials out of the sandbox yet; start the agent with no credentials (`--no-creds`)". A new Sprite gets no credentials by default.

Why, option by option:

1. **Route the Sprite's egress through dine's own proxy.** This is the only option that keeps dine's rule ("nothing credential-like is ever inside a sandbox") with nothing new trusted. It needs two things dine does not have yet. First, a proxy run by dine that swaps placeholders: today the swap is done by microsandbox's TLS proxy on the host, which a VM on Fly's hardware cannot reach. Second, a path from the Sprite to it: `dined` has no open inbound port, so the path would be a tunnel `dined` opens itself (a dine-guest forwarder inside the Sprite listening as `HTTPS_PROXY`, each connection carried back over a WebSocket exec stream), and the Sprite's network policy would have to deny every other destination so the placeholder cannot leave another way. The dine-run swapping proxy is the same piece gVisor waits for ([internals](../internals.md#what-the-gvisor-backend-refuses-for-now)); when it exists, Sprites can use it through the tunnel. Until both exist and are tested end to end, credentials stay refused.
2. **Fly Connectors.** They keep the value out of the Sprite, but only by handing the real value to Fly, which stores it and adds it at its gateway. That moves every credential the owner grants to a third party's store, and agents would have to call the gateway's URLs instead of `api.github.com`, so `gh`, `git` and the agents' own clients would not work as they are. Rejected.
3. **Refuse until option 1 exists.** Chosen. Agents on Sprites can still work on public code and log in to services the owner signs in to inside the session by hand; that is the owner's explicit choice, outside dine's grant model.

**The Fly token itself.** It is the vault credential `fly`, on the control plane. Only `dined` uses it, for its own API calls; no sandbox is ever granted it, on any backend: `dined` refuses a grant of the reserved name `fly`, because a sandbox holding it (even as a placeholder swapped for `api.sprites.dev`) could create, read and delete Sprites. It never goes into a Sprite, an argument, a log line or a file: it reaches the `sprite-pipe` child on its stdin, and HTTP errors are logged without request headers.

**What is trusted.** Fly runs the hardware and can read everything inside a Sprite: the code, the agent's work, its terminal. With no credentials inside, Fly holds no secret of the owner's. The owner chooses this per agent with `--on fly`; nothing goes to a Sprite on its own.

**Open risks to check in the live test.**

- **Connectors visible from inside.** A Sprites 2 Sprite can list and call the organization's connectors at `http://sprite.internal/v1/gateway`, if a connector's access policy matches the Sprite's name or labels. An organization with connectors matching `dine-` would give dine's agents credentials outside dine's control. The live test lists connectors from inside a `dine-` Sprite and must find none usable; `dine machine check` warns when the organization has any connector whose policy reaches `dine-` names.
- **The Sprite's own API.** The live test checks that nothing inside the Sprite (`sprite-env`, `sprite.internal`) can act on other Sprites or mint tokens.

## Cost limits

- **At most 3 Sprites.** Before each create, `dined` lists `prefix=dine-` and refuses when 3 exist, whatever their state; `rm` frees one. The cap is a constant, `SPRITES_MAX = 3`; a machine setting may lower it, never raise it.
- **The token's own limits** are the second fence: `fly tokens create sprites --name-prefix dine- --max-sprites N`. `max_sprites` counts every create the token ever made, so the owner sizes N for the expected number of agents over the token's life, not for how many run at once.
- **Size.** `max_ram_gb` comes from the agent's memory (default 4 GB on a Sprite) and `max_cpus` is 4, so an hour awake costs at most about 4 × $0.0385 + 4 × $0.021875 = $0.24.
- **Sleep.** `auto_idle: suspend` and a 5 minute `idle_timeout_ms`, and the rules in [Awake mid-turn](#awake-mid-turn-asleep-when-idle).
- **Leftovers.** A `dine-` Sprite with no workspace (left by a crash between create and record) is listed by `dine machine check` with the command to remove it; `dined` never deletes a Sprite it did not record.

## Slices

Each slice is safe to deploy alone.

1. This design.
2. `sprites.rs`: a client for the Sprites 2 API (create, get, list, delete, start, stop, suspend, exec, keep-awake, services, network policy, fs/write, checkpoint) that refuses any name without `dine-` and any create past 3, tested against a fake API server.
3. The exec WebSocket client and `dine sprite-pipe`, tested against the fake server.
4. `policy::sprite_check` and the reserved `fly` credential name.
5. `Backend::Sprite` and the per-workspace backend, behind `DINE_SPRITES=1`.
6. The `fly` target in `remote::aim`, `new`'s `place`, and the app's machine picker.
7. Keep-awake and the sleep-aware pollers.

## Live test

Needs the `fly` credential on the control plane (a token scoped to `dine-` names, at most 3 Sprites). With it:

1. `dine new --on fly --no-creds -p "print uname"` creates `dine-<id>`, builds it, and starts the agent.
2. `dine screen`, `dine send` and `dine attach` work on it.
3. With no viewer and the turn over, the Sprite shows `suspended` within `idle_timeout_ms`; `dine send` wakes it and the agent answers.
4. Inside it: `curl http://sprite.internal/v1/gateway/list` shows no usable connector, and nothing can act on another Sprite.
5. A fourth `dine new --on fly` is refused with three present.
6. `dine rm` deletes it; `GET /v1/sprites?prefix=dine-` no longer lists it.
