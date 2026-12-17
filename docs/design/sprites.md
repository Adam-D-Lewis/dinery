# Sprites: sandboxes on Fly.io

Status: built and tested against a fake Sprites API; not yet run against the live API (see [Live test](#live-test)). Nothing here is on unless the control plane holds a `fly` credential and `DINE_SPRITES=1` is set for its `dined`.

## Goal

`dine new ... --on fly` starts an agent in a [Fly.io Sprite](https://docs.fly.io/sprites), for when the fleet's own machines are full. Only the owner's explicit choice puts an agent there: nothing overflows to Fly on its own, and an agent cannot start one (see [Who may create a Sprite](#who-may-create-a-sprite)). Everything else (`screen`, `send`, `attach`, `stop`, `start`, `rm`, the app) works on it as on any sandbox.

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
| `POST /policy/network` sets egress rules: domain rules (with methods and paths), address rules, presets. With rules, only what they allow resolves and connects "over DNS, HTTP, and HTTPS". Adding the first rules cold-restarts the Sprite. A Sprite with a network policy may not suspend: it warm-stops at idle, and its processes end. | `NetworkPolicy`, `sprites-2/troubleshooting.md` |
| Running services and background processes do not keep a Sprite awake. Inside the Sprite, `sprite-env keep-awake --for 30m` takes a lease, which replaces any earlier one. | `sprites-2/troubleshooting.md` |
| Three grants reach a Sprite by name prefix or labels, outside its egress policy: connectors (at `http://sprite.internal/v1/gateway`), Fly private network connections ("separate from egress policy"), and service grants. `GET /v1/sprites/{name}/service-grants` and `GET /v1/sprites/{name}/discovery` list what reaches one. | `sprites-2/connectors.md`, `sprites-2/fly-private-network.md`, OpenAPI |
| At most 32 exec sessions per Sprite. | `sprites-2/overview.md` |
| `PUT /fs/write?path=...&mode=...` writes a file from the body. | `fs/write` |
| A token may carry `name_prefix` and `max_sprites`. `max_sprites` counts every create the token ever made, failed and deleted ones included. | `CreateTokenRequest` |
| Price: $0.0385 per CPU-hour, $0.021875 per GB-hour of memory, nothing for compute while asleep. The owner's plan allows 3 Sprites. | Pricing page, the owner |

## Where a Sprite fits: a sandbox backend, not a machine

A fleet machine is a `dined` with its own key, its own state and its own sandboxes. A Sprite cannot be one: it has no KVM to run microsandbox, and a `dined` inside it would hold the fleet's secrets on hardware the owner does not control.

So a Sprite is a **sandbox backend**, next to msb and gVisor: `Backend::Sprite` in `sandbox.rs`. The **control plane's `dined` runs it**, because the control plane holds the `fly` credential. Every Sprite sandbox is a workspace of the control plane, with a `backend: sprite` mark in its record, and `dined` picks the backend per workspace instead of once per machine. Terminals, tunnels, the profile, port lists and the app all go through the same `Backend` methods, so they work unchanged.

**The `fly` target.** `--on fly` names the control plane with "place it on a Sprite". The CLI's `remote::resolve` turns `fly` into the control plane when no machine is called `fly`; `new` then carries `place: sprite` in its start options (`StartTune`). The app's machine picker does not offer it yet. Every other command needs no mark: the control plane knows which of its workspaces are Sprites. `dine ls` shows them with the place `fly`.

## Lifecycle

Each Sprite is named `dine-<workspace id>`. Nothing outside that prefix is ever touched.

| dine | Sprites API | Notes |
| --- | --- | --- |
| `new` | `POST /v1/sprites` with `name`, no labels, `url_settings` private to admins, `config` (`max_cpus`, `max_ram_gb` from the policy, `image_url` the same pinned `node:22-bookworm@sha256:...` msb uses, `auto_idle: suspend`, `idle_timeout_ms: 300000`), then the [reach check](#nothing-reaches-it-from-outside-dine), then the base recipe (`base.rs`) through exec, then dine-guest through `fs/write` | The recipe runs in each new Sprite instead of being restored from a base snapshot, because a base Sprite would use one of the 3 allowed and the token's `max_sprites` counts every create. |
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

- **While a turn runs**, the agent's status watch (`dine-guest session attach`, which dined holds to learn working, waiting and idle) is an open exec, and that keeps the Sprite awake. dined takes no keep-awake lease of its own: whether a token limited to `dine-` names may take one is unverified, and the watch is enough.
- **When the turn ends** (status idle or needs input, no terminal attached), the watch lets go and stays off until someone uses the sandbox again (types, attaches, sends a message, any request that touches it) or a message waits. With no socket open, the Sprite suspends after `idle_timeout_ms` (5 minutes). Suspend keeps the agent's process, so the next `send` or `attach` finds it where it was.
- **The agent can hold a lease too.** `sprite-env keep-awake` works inside the Sprite, so an agent can keep it awake on its own. A watchdog reads the Sprite's state every minute (a read does not wake it); when it is awake with no turn running and a lease is held, the lease was taken inside it, and dined stops the Sprite (`POST /stop`, which ends any lease). This loses the agent's running processes, which is the price of a lease taken behind dine's back.
- **A daily cap.** Past 8 awake hours in a UTC day for one Sprite (counted by the same watchdog, in memory, so a dined restart starts the count over), dined stops it and says why on the sandbox.
- **When the turn ends** (status waiting or idle), `dined` releases the lease and closes the status pipe. With no socket and no lease, the Sprite suspends after `idle_timeout_ms` (5 minutes). Suspend keeps the agent's process, so the next `send` or `attach` finds it where it was.
- **An attached viewer** keeps it awake through its open exec socket, as it should.
- **`dined`'s background polling must not wake it.** Port and branch lists, the watchdog's health checks and page-cache reclaim skip a Sprite no one is using (no turn, no terminal, no waiting message). Profile learning and the left-over-work check run once at the end of a turn, while it is awake anyway. A poller that wakes a sleeping Sprite every few seconds would keep it awake for good and bill it around the clock.

## Projects

- **Git repositories** are cloned inside the Sprite, as in every sandbox. Until Sprites can be granted credentials, only public repositories clone.
- **Work packs and handoffs** are copied in with `fs/write`.
- **Host folder mounts** are refused: the Sprite is on another computer.

## Network

dine's default rule for a sandbox is "the public internet, never the host or private networks". A Sprite runs on Fly's network, not the owner's, so the owner's home and office networks are out of reach unless the Fly organization has a private network connection that reaches `dine-` Sprites (see below).

The Sprite gets **no network policy**: with one it cannot suspend, so every idle period would end the agent's process. That leaves the Sprite on the open internet, like an msb sandbox with no per-host rules.

### Nothing reaches it from outside dine

Fly can grant a Sprite access by name prefix or labels: connectors (credentials Fly holds), private network connections (into the owner's Fly apps, past any egress policy), and service grants (which can let a Sprite exec into, create or destroy other Sprites). Any of these, added by the organization at any time, would give an agent access dine never granted. So `dined` enforces it, not only warns:

- Sprites are created with no labels.
- After create and before the agent starts, and again at every start, `dined` reads `GET /v1/sprites/{name}/service-grants` and `GET /v1/sprites/{name}/discovery`, and runs `curl -s http://sprite.internal/v1/gateway/list` inside the Sprite. If any connector is usable, any grant or private network route reaches the Sprite, or a read fails, `dined` stops the Sprite and refuses with what it found.
- `dine machine check` lists the organization's connectors, private network connections and service grants that match `dine-` names, with where to change them.

Per-host rules (`dine net allow|deny|only`) map onto Sprites domain rules, but are refused in the first slices, as on gVisor, until that mapping has its own tests.

dine's network audit (`netlog`) does not see a Sprite's traffic. Sprites 2 has an egress audit (`GET /policy/network/audit`); reading it into the audit log is later work, and the app says "not audited" for these sandboxes until then.

## Credentials

**Decision: a Sprite gets no credentials.** `dined` refuses to create, start or change a Sprite sandbox with any credential granted, the same way it refuses on gVisor (`policy::sprite_check`), with the error "Sprites run on Fly.io, where dine cannot keep credentials out of the sandbox yet; start the agent with no credentials (`--no-creds`)". A new Sprite gets no credentials by default.

Why, option by option:

1. **Route the Sprite's egress through dine's own proxy.** This is the only option that keeps dine's rule ("nothing credential-like is ever inside a sandbox") with nothing new trusted. It needs three things dine does not have yet. First, a proxy run by dine that swaps placeholders: today the swap is done by microsandbox's TLS proxy on the host, which a VM on Fly's hardware cannot reach. Second, a path from the Sprite to it: `dined` has no open inbound port, so the path would be a tunnel `dined` opens itself (a dine-guest forwarder inside the Sprite listening as `HTTPS_PROXY`, each connection carried back over a WebSocket exec stream), and the Sprite's network policy would have to deny every other destination so the placeholder cannot leave another way. The dine-run swapping proxy is the same piece gVisor waits for ([internals](../internals.md#what-the-gvisor-backend-refuses-for-now)). Third, the deny-all policy itself: today a Sprite with a network policy cannot suspend, so the agent's process would end at every idle period, and the policy only covers DNS, HTTP and HTTPS, so raw TCP and UDP to an address and DNS through the resolver must be shown closed. The tunnel must carry every connection over one exec stream (a Sprite has 32 exec sessions, and one per connection would let an agent starve `dined`'s terminals), and be open only during a turn (an open exec keeps the Sprite awake). Until all of this exists and passes a live test (below), credentials stay refused.
2. **Fly Connectors.** They keep the value out of the Sprite, but only by handing the real value to Fly, which stores it and adds it at its gateway. That moves every credential the owner grants to a third party's store, and agents would have to call the gateway's URLs instead of `api.github.com`, so `gh`, `git` and the agents' own clients would not work as they are. Rejected.
3. **Refuse until option 1 exists.** Chosen.

**"No credentials" is only dine's part.** An agent with none cannot reach its model, so the owner will often sign in by hand inside the session. That puts a real, long-lived token (a Claude login, say) inside a VM on Fly's hardware, where it is also kept in suspend images and checkpoints. dine cannot stop this; it says so: `dine new --on fly` and the app's Fly choice warn that anything signed in to inside the Sprite is stored by Fly, and `rm` deletes the Sprite's checkpoints before the Sprite (whether Fly then keeps any copy is a live test item).

**The Fly token itself.** It is the vault credential `fly`, on the control plane. Only `dined` uses it, for its own API calls; no sandbox is ever granted it, on any backend: `dined` refuses a grant of the reserved name `fly`, because a sandbox holding it (even as a placeholder swapped for `api.sprites.dev`) could create, read and delete Sprites. It never goes into a Sprite, an argument, a log line or a file: it reaches the `sprite-pipe` child on its stdin, and HTTP errors are logged without request headers. The exec WebSocket's `cmd` and `env` and the `fs/write` path travel in URL query strings, which Fly may log, so no vault value is ever put in them; `no_secrets_inside.rs` gets a case for a Sprite's exec environment.

**The token's scope.** The owner mints it as narrow as the API allows: `name_prefix: dine-`, `max_sprites` for the expected creates, an expiry, no connectors, and only the actions dine uses (read, exec, fs, start, stop, destroy, services, create, update, checkpoint, restore), without fork, automations, proxy, console or organization admin. Keep-awake needs a full-access token; whether `name_prefix` still limits a full-access token to `dine-` names is a live test item, and until it passes, `dined` does without keep-awake (a turn's open status pipe keeps the Sprite awake on its own).

**What is trusted.** Fly runs the hardware and can read everything inside a Sprite: the code, the agent's work, its terminal. With no credentials inside, Fly holds no secret of the owner's. The owner chooses this per agent with `--on fly`; nothing goes to a Sprite on its own.

**Public URLs.** Every Sprite has a URL. dine creates it private to the organization's admins (`url_settings`) and never makes a service public.

## Who may create a Sprite

Only the owner, explicitly: `dine new --on fly` from the CLI or the app's Fly choice. A sandbox's own requests (agents starting agents, [delegation](../delegation.md)) are refused the `fly` place, because each create uses up the token's `max_sprites` for good. Schedules and workflows may name `fly` only when the owner wrote that into them; `any` never picks it.

## Cost limits

- **At most 3 Sprites.** Before each create, `dined` lists `prefix=dine-` and refuses when 3 exist, whatever their state; `rm` frees one. The cap is a constant, `SPRITES_MAX = 3`; a machine setting may lower it, never raise it.
- **The token's own limits** are the second fence: `fly tokens create sprites --name-prefix dine- --max-sprites N`. `max_sprites` counts every create the token ever made, so the owner sizes N for the expected number of agents over the token's life, not for how many run at once.
- **Size.** `max_ram_gb` comes from the agent's memory (default 4 GB on a Sprite) and `max_cpus` is 4, so an hour awake costs at most about 4 × $0.0385 + 4 × $0.021875 = $0.24.
- **Sleep.** `auto_idle: suspend` and a 5 minute `idle_timeout_ms`, and the rules in [Awake mid-turn](#awake-mid-turn-asleep-when-idle).
- **Leftovers.** A `dine-` Sprite with no workspace (left by a crash between create and record) is listed by `dine machine check` with the command to remove it; `dined` never deletes a Sprite it did not record.

## Slices

All pushed, each tested against an in-memory fake of the Sprites API (`crates/dine/src/sprites/fake.rs`):

1. This design, and its security review.
2. `sprites/mod.rs`: the API client, which refuses names outside `dine-` and a create while 3 exist.
3. The exec WebSocket and `dine sprite-pipe`.
4. `policy::sprite_check` and the reserved `fly` credential.
5. `Backend::Sprite` and the per-workspace place.
6. `--on fly` and `new`'s place; Sprites kept out of this machine's memory and disk admission.
7. The reach check, and what lets a Sprite sleep (`daemon/sprites.rs`).

Not built: the app's Fly choice, `dine machine check` listing connectors and grants that match `dine-`, reading Fly's egress audit into the network audit, and credentials (waiting on the dine-run swapping proxy being built for gVisor).

## Live test

Needs the `fly` credential on the control plane (a token scoped to `dine-` names, at most 3 Sprites). With it:

1. `dine new --on fly --no-creds -p "print uname"` creates `dine-<id>`, builds it, and starts the agent.
2. `dine screen`, `dine send` and `dine attach` work on it.
3. With no viewer and the turn over, the Sprite shows `suspended` within `idle_timeout_ms`; `dine send` wakes it and the agent answers.
4. Inside it: `curl http://sprite.internal/v1/gateway/list` shows no usable connector, and nothing (`sprite-env`, `sprite.internal`) can act on another Sprite or mint a token.
5. With the token: keep-awake on a `dine-` Sprite works, and every call on a Sprite outside `dine-` is refused.
6. Setting a test-only deny-all network policy on a scratch `dine-` Sprite: whether it suspends or warm-stops at idle, and whether `dig @1.1.1.1`, `nc <ip> 443` and a lookup of a name on a domain whose server logs can be read get out. (Needed only for the credential tunnel later.)
7. After `rm`, `GET /checkpoints` on the name is 404.
8. A fourth `dine new --on fly` is refused with three present.
9. `dine rm` deletes it; `GET /v1/sprites?prefix=dine-` no longer lists it.

## Security review

An independent review (2026-12-17) of the first draft agreed that Sprites must get no credentials and found these gaps, each now handled above: a network policy stops a Sprite from suspending, so the tunnel plan needs more than a deny-all policy; connectors, private network connections and service grants can reach a `dine-` Sprite outside its egress policy, so `dined` checks for them and refuses instead of only warning; an agent can take its own keep-awake lease, so `dined` checks the lease at the end of a turn and caps awake hours; agents must not be able to create Sprites; the token's scope is spelled out; and signing in by hand puts real tokens on Fly's hardware, which dine says plainly.
