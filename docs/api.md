---
title: API
weight: 2
description: The one request protocol the apps and the CLI speak to dined, who may send what, and how to script it.
---

# API

The web app, the desktop and iPhone apps, and the `dine` CLI all speak one protocol to `dined`, the daemon on each machine. A client opens a stream, writes one request as JSON, and reads the answer. Anything the app can do, a script can do with `dine api`:

```sh
dine api '{"op":"list"}'
```

- Scripting from a shell: [section 7](#7-scripts-dine-api-and-dine-device-key).
- Every request, grouped by area: [section 5](#5-requests).
- Who may send what: [section 4](#4-who-may-send-what).

This page describes the protocol as the code has it. Sources: `crates/dine-proto/src/lib.rs` (the `Request`, `Response` and `Event` types), `crates/dine/src/api.rs` (the stream handler), `crates/dine/src/authz.rs` (who may send what).

## 1. Transports

Every transport carries the same request stream. Only how the client is identified differs.

Every transport is either local to the machine (the Unix socket, reachable only by the owner's user) or end-to-end encrypted and keyed (iroh), or sits behind the owner's own authenticating proxy (LAN-open). Scripts use `dine api` (section 7), which speaks this protocol over the socket. The one exception is a handful of plain HTTP paths on the LAN-open port for moving work from a terminal with nothing installed (section 8): each is authorized only by a one-time code or device token `dined` handed out.

| Transport | Who uses it | Identity (`Principal`) | Source |
|---|---|---|---|
| Unix socket | the `dine` CLI on the machine | `Owner` | `paths.rs`, `client.rs`, `daemon/mod.rs` |
| iroh QUIC, ALPN `dine/client/1` | the web app (wasm, through the relay), other devices | `Client(key)` | `net.rs`, `crates/dine-web` |
| LAN-open WebSocket, port 7435 | the web app behind a sign-in proxy | `LanOpen` or `User { email, role }` | `lan_open.rs`, `gateway.rs` |
| iroh QUIC, ALPN `dine/preview/1` | a preview origin's key | `Preview(grants)` | `net.rs` |
| iroh QUIC, ALPN `dine/join/1` | a machine joining the fleet | `Joining` | `net.rs` |
| iroh QUIC, ALPN `dine/fleet/1` | another machine of the fleet | `Machine(key)` | `net.rs` |

### Unix socket

- Path: `$DINE_HOME/dined.sock` when `DINE_HOME` is set. Otherwise `$XDG_RUNTIME_DIR/dine/dined.sock`, or `$XDG_DATA_HOME/dine/dined.sock` (default `~/.local/share/dine/dined.sock`) when there is no runtime dir.
- The directory is made mode 0700 and the socket 0600.
- `dined` checks the peer's uid with `SO_PEERCRED` and refuses any uid other than its own.
- One connection is one request stream.

### iroh client ALPN

- A device connects on `dine/client/1`. `dined` accepts the connection only if the device's public key is a client of the fleet (admitted with `dine device add KEY --name NAME`, the `add_client` request, at the control plane).
- Each bidirectional QUIC stream on the connection is one request stream. A connection can carry many streams at once.
- Revoking a device closes its open connections. On top of that, `api.rs` checks on every request that the key is still a client, and answers `this device was removed from the fleet` if not.
- Browsers have no UDP, so the web app reaches the machine through its relay.

### iroh pair ALPN

- A device that is not in the fleet yet connects on `dine/pair/1` ([pairing.md](pairing.md)). Any key is accepted, but it may send only `pair_start`, `pair_poll` and `pair_redeem`, in frames of at most 4 KiB, one stream at a time, at most 300 streams and 11 minutes per connection, closed after 20 seconds without a request, and 16 such connections at once per machine.

### LAN-open WebSocket

Started with `dine daemon --lan-open` (or `DINE_LAN_OPEN=1`). Meant only behind an authenticating proxy.

- Port 7435, path `/ws` in the proxy config `dine` prints (`dine lan-proxy`).
- Each WebSocket is one request stream. The client's binary messages are the bytes it would write to an iroh stream, and `dined`'s bytes come back as binary messages. A message is at most 4 MiB + 4 bytes.
- The `Origin` header must be one allowed: the origin of `DINE_APP_URL` plus those in `DINE_LAN_ORIGINS`. A missing Origin is refused.
- The proxy proves itself with the header `X-Dine-Proxy-Secret` on every connection; one without it, or with a wrong one, is refused. Connections from addresses that route on the internet are closed unread ([exposure](design/exposure.md)).
- The proxy names the person in `X-Auth-Request-Email`. With no people listed yet and no email, the stream runs as `LanOpen` (a device's rights). An email named when nobody is listed is refused: the first owner is listed at the control plane with `dine user add <email> --role owner`. After that, only listed people get in, as `User { email, role }`.
- `?machine=<id>` sends the stream to another machine of the fleet through the LAN gateway. The gateway checks the first request against LanOpen rights itself (and never forwards a `revoke` of a machine), then dials that machine on the client ALPN with its own gateway key. For a signed-in person it wraps the request in `as_user`. It signs granting requests with the gateway key for that person.
- At most 64 WebSockets at once. One idle for 5 minutes is closed.

## 2. Framing

A frame is a 4-byte big-endian length, then that many bytes of JSON (`crates/dine-proto/src/frame.rs`, `crates/dine/src/wire.rs`).

- Largest frame: `MAX_FRAME` = 4 MiB (4,194,304 bytes).
- The first frame on a stream is the request. `dined` waits at most 30 seconds for it. From `Joining` and `Preview` principals it takes at most 4 KiB.
- One request per stream. For most requests `dined` writes one response frame and the stream ends.
- A request `dined` cannot parse (an op it does not know, a bad field) is answered, not dropped: `{"result":"error","message":"<machine> runs a dine that does not know the request <op>; update dine there (...)"}`.

Four requests switch the stream after the first reply:

| Request | First reply | Then |
|---|---|---|
| `attach` | `{"result":"ok"}` | terminal frames both ways: `[type u8][len u32 BE][payload]` (`dine-proto/src/term.rs`). The client first sends a `Hello` frame (type 0) with `{"interactive":true,"cols":120,"rows":40,"activity":false}`. Types: 0 hello, 1 data, 2 resize, 3 status, 4 exit, 5 activity, 6 kill, 7 screen request, 8 screen, 9 end, 10 probe, 11 probed. |
| `watch` | `{"result":"ok"}` | length-prefixed JSON `Event` frames, tagged by `event`: `workspaces` (the full list, now and after every change; the first one also names the build) and, with `usage: true`, `usage` every few seconds. |
| `tunnel` | `{"result":"ok"}` | raw bytes to and from a TCP port inside the sandbox. |
| `voice_stream` | `{"result":"ok"}` | voice frames `[kind u8][len u32 BE][payload]` (`dine-proto/src/voice.rs`): 1 microphone PCM up, 2 control, 3 event, 4 speech down. |

## 3. Message shape

- A request is a JSON object tagged by `op`. The enum has `#[serde(tag = "op", rename_all = "snake_case")]`, so `SendMessage` is `"op":"send_message"`.
- A response is tagged by `result`, also snake_case: `{"result":"ok"}`, `{"result":"created","agent":"k3x9ab2q"}`.
- A watch event is tagged by `event`.
- Errors: `{"result":"error","message":"..."}`. Any failure inside `dined` becomes this, with the error chain as the message. Refusals read `not allowed`, `that agent belongs to someone else`, or `this device was removed from the fleet`.

### Ids

- `WorkspaceId`: 8 characters from `a-z` and `0-9`, for example `"k3x9ab2q"`. It also names the sandbox, `dine-k3x9ab2q`.
- `AgentId`: a string. The first agent of a workspace is the workspace id alone (`"k3x9ab2q"`); later ones add `.<n>` (`"k3x9ab2q.1"`, `"k3x9ab2q.2"`). Anything else fails to parse.

### Shared types

| Type | JSON |
|---|---|
| `ProjectSource` | `{"kind":"git","url":"https://...","branch":"main"?}` or `{"kind":"empty","name":"scratch"}` |
| `AgentSpec` | `{"harness": Harness, "prompt": "..." or null}` |
| `Harness` | `{"kind":"claude"}`, `{"kind":"codex"}`, `{"kind":"preset","id":"pi"}`, `{"kind":"command","line":"bash -l"}` |
| `AgentStatus` | `{"state":"starting"}`, `working`, `idle`, `needs_input`, or `{"state":"exited","code":0}` |
| `Network` | `{"allowlist":false,"allow":[],"deny":[]}`. `allowlist: true` means only `allow` hosts. |
| `PolicyChange` | tagged by `change`: `net_allow {host}`, `net_deny {host}`, `net_only {hosts}`, `net_reset`, `net_set {network}`, `grant {credential}`, `grant_ask {credential}` (granted with approval: nothing reaches the sandbox; its agents ask for each use, [approvals.md](approvals.md); the control plane's sandboxes only; no restart), `revoke {credential}` (either way), `mount {host, guest, read_only}`, `unmount {guest}`, `resources {cpus?, memory_mib?}` |
| `VitalsEvent` | `{"at_ms":1765200000000,"kind":"oom"\|"start"\|"stop"\|"resize","process":"cc1plus"?,"memory_limit_mib":8192?}`: `process` on an OOM kill, `memory_limit_mib` on a start or resize. |
| `Resize` | `{"cpus":4?,"memory_mib":4096?,"disk_mib":20480?}` |
| `Vitals` | `{"at_ms":1765200000000,"memory_mib":3174?,"memory_limit_mib":8192?,"cpu_milli":1250?,"memory_max_mib":6100?,"cpu_max_milli":4000?}`: one reading of a sandbox, or one span of them. `memory_mib` is what is in use inside it (its guest's size less what the guest reports available), `memory_limit_mib` its guest's size then (follows a live resize), `cpu_milli` thousandths of a core. On a span (`step_ms` > 0 in the reply) `memory_mib` and `cpu_milli` are averages over it and `memory_max_mib`, `cpu_max_milli` its peaks. Each field is left out when not measured. `list` carries each running sandbox's latest as `vitals` (left out when stopped or none came in the last 10 s), and `usage` events carry `memory_limit_mib` per sandbox. |
| `files::Attachment` | `{"name":"notes.txt","sha256":"...","size":1234}`, a file first sent with `file_upload` |
| `ProfileChange` | tagged by `change`, see `dine-proto/src/profile.rs` (`git`, `put_files`, `put_blobs`, `remove_file`, `learn`, `set_user`, `remove_user`, `set_identity`, `set_github`, `set_terminal`, `set_plugins`, `share`, ...) |

Nested types not listed here (schedules, agent definitions, voice, calls, notifications, update settings) are in the module of the same name under `crates/dine-proto/src/`.

## 4. Who may send what

`authorize` in `authz.rs` runs before anything else. Anything it does not allow is refused with `not allowed`.

### Principals

- **Owner**: the user at the machine, over the Unix socket.
- **Client**: a device of the fleet (the web app's key, the CLI's key, a LAN gateway key). Full control of agents, but not the few requests that give lasting access to the machine.
- **LanOpen**: the LAN-open port with no person named. Exactly a device's rights, with no key.
- **User { email, role }**: a person the sign-in proxy named, or one another machine's gateway vouched for with `as_user`. They get the role's rights, and never more than LanOpen's.
- **Preview**: only `tunnel` to the ports it was granted, until they expire.
- **Joining**: only `join_fleet`.
- **Machine**: another machine of the fleet: only the machine-to-machine requests (section 5.16) and a few reads.

### Roles (`role_allows`)

- **owner**: everything LanOpen may send. Editing who may sign in (`profile_update` with `set_user` or `remove_user`) is for this role only.
- **member**: everything LanOpen may send except what is shared by everyone: `revoke`, `rename_machine`, `machine_settings_set`, `provider_save`, `provider_delete`, `provider_models`, the OAuth clients and GitHub App (`connector_client_set`, `connector_client_rename`, `connector_client_remove`, `github_app_begin`, `github_installed`), Connect AWS (`aws_connect_begin`, `aws_connect_status`, `aws_template_set`), calling settings (`call_limits_set`, `call_connect`, `call_disconnect`), mail (`smtp_set`, `smtp_test`), `voice_set`, updates (`update_set`, `update_pause`, `update_now`) and `conflict_dismiss`. In `profile_update` a member may only send the changes about themselves: `set_identity`, `remove_identity`, `set_github`, `set_terminal`, `put_files`, `put_blobs`, `remove_file`, `learn`, `set_plugins`, `share`, `unshare`, `in_shared`.
- **viewer**: reads only. Allowed: `list`, `watch`, `messages`, `fleet`, `me`, `voice_get`, `voice_voices`, `voice_preview`, `voice_prefs_set`, `avatar`, `user_avatar`, `changes`, `diff`, `profile_get`, `profile_blob`, `cred_list`, `ssh_use_list`, `connector_list`, `chrome_profile_list`, `machine_settings_get`, `update_status`, `presets`, `models`, `web_config`, `push_key`, `schedule_list`, `agent_def_list`, `vitals`, `notify_get`, `notify_set`, `inbox`, `inbox_read`, `artifact_list`, `artifact_get`, `artifact_read`, `call_list`, `conflict_list`, `control_plane_status`. Not `attach` or `screen`: a viewer cannot see a terminal.

### Member scope

For a signed-in person, a request that names a sandbox (`attach`, `screen`, `stop`, `send_message`, `update_policy`, `tunnel` and the rest in `named_workspace`) is refused with `that agent belongs to someone else` unless the sandbox is that person's own. Lists show a person only their own sandboxes. The owner at the machine and devices see all.

### Codes used in the tables below

- **all**: owner at the socket, devices, LanOpen, and every role including viewer.
- **edit**: owner at the socket, devices, LanOpen, owner and member roles. Not viewers.
- **shared**: owner at the socket, devices, LanOpen, owner role. Not members or viewers.
- **local**: only the owner at the machine's Unix socket. Devices, LanOpen and every role are refused, so a stolen phone cannot widen its reach.
- **machine**: only another machine of the fleet.
- `+machine` after a code: machines may also send it.

### Workers and the control plane

One machine of the fleet is the control plane: it holds the fleet's state (credentials, profile, schedules, workflows, connectors, notifications, voice settings). On a worker, those requests (`for_control_plane` in `daemon/control.rs`, and `revoke`) are passed on to the control plane inside `to_control_plane`, which checks them again with the asker's rights. Each must carry its asker's signature (`proof`, below): the control plane takes the signer as the asker, whoever the worker says asked, and refuses it without one; a change's signature is taken once, a read's again while fresh. Only a person's sign-in picture and learned memory go unsigned. A sign-in gateway's signature with no person named has LanOpen's rights. `machine` must be the key of the worker's own connection.

### Signed requests (the grant ledger)

A worker never holds the fleet's credentials. The control plane keeps a grant ledger: which sandbox on which worker may hold which credentials and Chrome profiles. A worker gets a credential's value for a sandbox only when the ledger says so, and the ledger opens a grant only with a proof the worker cannot make itself.

The main proof is a device's signature on the request that asked for the grant:

- `SIGNED_OPS` (`dine-proto/src/control.rs`) = `new`, `update_policy`, `chrome_profile_sign_in`, `db_test`, and every request a worker passes on to the control plane (reads of its state and changes to it: credentials and their hosts, connectors, the profile and people, schedules, workflows, notification, mail and voice settings), plus `net_audit`, `pair_decide` and `revoke`. The CLI signs them with its device key on a worker.
- Before sending one of these, a device calls `sign_request`. It removes any `signed` field, writes the request in canonical form (JSON with every object's keys sorted), and signs with Ed25519 the bytes of `signed_message`:

  ```
  dine-signed-request/1 \0 <machine id> \0 <at_ms> \0 <nonce> \0 <as_user or empty> \0 <canonical request>
  ```

  `<machine id>` is the machine the request is sent to. The signature goes into the request under `signed`, beside `op`:

  ```json
  {"op":"new", "...": "...",
   "signed":{"key":"<device public key>","at_ms":1764331200000,"nonce":"9f2c4e1a7b3d5f60a1b2c3d4e5f60718","sig":"<128 hex chars>"}}
  ```

  `as_user` is set only by a LAN gateway signing for a person.
- The machine that receives it takes the proof out (`grants::proof_of`) and hands it to the control plane with the worker's request for credentials.
- The control plane (`grants::verify`, `daemon/grants.rs`) checks that the signature matches this exact request and this machine, that `at_ms` is within 10 minutes of its clock either way, that the nonce is at least 16 characters and was never used (nonces are kept 20 minutes), and that the key is a device of the fleet. It then checks the request again with the signer's own rights and grants only what that request asked.
- Other proofs: a run the control plane itself started on that worker, and a child that a sandbox on that worker started with `dine new` inside it.

So on a worker, a `new` that names credentials or Chrome profiles, or an `update_policy` with a `grant`, needs a device signature. Without one, `dined` refuses with: `credentials and Chrome profiles reach a sandbox on a worker only when the app or a device of the fleet asks (or a schedule or workflow starts it): grant them from the app, start the agent on the control plane, or sign this machine's CLI in as a device with dine device key`. A `new` without a list of credentials starts without the defaults, and says so in `notes`. On the control plane itself, no signature is needed.

### `as_user`

`{"op":"as_user","email":"alice@example.com","role":"member","request":{...}}` runs `request` with that person's role instead of a device's rights. Only a sign-in gateway may send it: a `Client` the control plane marked as one in the fleet log (a machine's `--lan-open` key, `dine device add KEY --gateway`). A plain device acts as the owner's, never as a person. It may not be nested, and a signature with `as_user` proves nothing unless a gateway made it.

## 5. Requests

Fields: `name: type`. `?` marks a field that may be left out (it has a default or is optional). `T[]` is a list. All responses are tagged by `result`; the table names the variant in snake_case.

### 5.1 Sandboxes and agents

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `new` | `projects: ProjectSource[]`, `agent: AgentSpec`, `credentials?: string[]` (left out: the defaults; a list, even empty: exactly those), `sign_in?: bool` (with a list: also the agent's model sign-in, the one the defaults would give it), `files?: Attachment[]`, `network?: Network`, `delegate?: u8` (0 none, 1 children, 2 grandchildren), `browser_profiles?: string[]`, `bare?: {notify?: bool}`, `model?: string`, `instructions?: string`, `size?: {cpus?, memory_mib?}`, `github?: {access?, repos?: string[], all_repos?: bool}` (what it may do with a GitHub App connection; left out: all the connection may, in the repositories it starts on. `access` is `{level: "full"\|"read"}` or `{level: "custom", permissions: {contents: "write", ...}}`). Signed. | `created {agent, notes?}` | edit | `dine new [REPO...] --agent A "prompt"` |
| `list` | none | `workspaces {workspaces, memory?}` | all | `dine ls` |
| `watch` | `usage?: bool` | `ok`, then events | all | (the app) |
| `attach` | `agent: AgentId` | `ok`, then terminal frames | edit | `dine attach AGENT` |
| `screen` | `agent: AgentId`, `lines?: u32` (default 40) | `screen {status, text, stalled?}`: `stalled` says why while the agent is stalled | edit (anyone who may attach) | `dine screen AGENT [--lines N]` |
| `interrupt` | `agent` | `ok`: one Esc sent into its terminal, nothing else typed. Refused for an exited agent or a sandbox not running. dine never sends it on its own | edit (anyone who may attach) | `dine interrupt AGENT` |
| `rename_agent` | `agent`, `name?` | `ok`: the agent is listed by `name` (its `AgentInfo.name`) in place of its prompt's first line, in lists, notifications and transcripts. Trimmed; at most 80 characters, one line. Blank or left out: cleared. Never starts a stopped or paused sandbox | edit | `dine rename AGENT "NAME"` |
| `rename_group` | `workspace`, `name?` | `ok`: the app lists the sandbox's agents under `name` (its `WorkspaceInfo.group`) in place of its repositories or project folder, whose names stay. Same rules as `rename_agent` | edit | `dine rename --group AGENT "NAME"` |
| `stop` | `workspace` | `ok` | edit | `dine stop WS` |
| `start` | `workspace` | `ok` | edit | `dine start WS` |
| `remove` | `workspace`, `force?: bool` | `ok` once its transcript is stored a last time; refused, deleting nothing, when that fails, unless `force` ([transcripts](transcripts.md)) | edit | `dine rm WS [--force]` |
| `pause` | `workspace` | `ok` | edit | `dine pause AGENT` |
| `stop_agent` | `agent` | `ok` | edit | `dine kill AGENT` |
| `remove_agent` | `agent` | `ok` | edit | |
| `add_agent` | `workspace`, `agent: AgentSpec` | `created` | edit | `dine agent WS --agent A "prompt"` |
| `add_project` | `workspace`, `source: ProjectSource` | `ok` | edit | `dine project add` |
| `remove_project` | `workspace`, `name` | `ok` | edit | `dine project rm` |
| `send_message` | `agent`, `text`, `now?: bool` (default false) | `message_queued {id}` | edit | `dine send AGENT "text" [--now]` |
| `messages` | `agent` | `messages {messages}` | all | `dine messages AGENT` |
| `agent_answer` | `agent`, `since_ms: u64` | `agent_answer {text?}` | edit | |
| `recover` | `workspace` | `ok` | edit | |
| `failure_log` | `workspace` | `failure_log {log?}` | edit | `dine logs WS` |
| `vitals` | `workspace`, `from_ms?`, `to_ms?` (default now), `max_points?` (default 1000, at most 5000) | `vitals {workspace, every_ms, step_ms, samples: Vitals[], ooms: u64[], events?: VitalsEvent[], kept_from_ms?}`: the sandbox's CPU and memory from `from_ms` to `to_ms`, oldest first. Every reading (`step_ms` 0) when they fit in `max_points` and are still kept (24 hours); otherwise at most `max_points` spans of `step_ms` each, from the readings or the per-minute history (90 days), with averages and peaks. Without `from_ms`: the last 15 minutes, every reading. `events` are its starts, stops, resizes and OOM kills in the range, `ooms` the Unix ms of the kills (as older apps read them), `kept_from_ms` its earliest reading kept ([usage.md](usage.md#vitals)). Never starts a paused sandbox | all | `dine vitals WS [--range 1h\|24h\|7d\|30d\|all]` |
| `checkpoints` | `workspace` | `checkpoints {checkpoints}` | edit | |
| `restore_checkpoint` | `workspace`, `project`, `checkpoint` | `ok` | edit | |
| `files_archive` | `workspace`, `offset: u64` | `profile_blob {data, size}` | edit | |
| `new` with `resume: {pack, session?, github?}` (`github`: "owner/name" of the clone it is from) | a pack uploaded with `file_upload` (`dine handoff`) | `created` | | `dine handoff` |
| `work_pack` | `workspace`, `project?`, `offset: u64`, `haves?: [commit]` | `profile_blob {data, size}`: a shell script holding every branch, the working tree and the project's Claude Code sessions, scrubbed ([work-handoff.md](work-handoff.md)). `haves` are commits the clone has, which the bundle leaves out; without it, what the sandbox's remote-tracking branches hold is left out | edit | |
| `work_pack_stream` | `workspace`, `project?`, `haves: [commit]`, `no_session?` | `pack_stream {size}`, then exactly `size` raw bytes of the same pack on the stream (empty `haves`: as `work_pack` without it; `no_session`: the code only, the sandbox's sessions not read) | edit | `dine pull WS [PROJECT]` |
| `pack_link` | `machine`, `workspace`, `project?` | `pack_link {url, expires_secs}`: `https://<app>/handoff/<code>`, for `curl -fsSL <url> \| sh` (section 8). LAN-open gateway only | edit | |
| `device_lookup` | `user_code` | `device_request {user_code, folder, branch, prompt?, github?, from, age_secs, expires_secs}`: the terminal waiting with that code (section 8); `folder`, `branch`, `prompt` (the agent's first message) and `github` (the repository, `owner/name`, its GitHub access is then for) are its own words. 10 codes a minute per person that are not waiting, then refused | edit | |
| `device_decide` | `user_code`, `approve: bool`, `machine?`, `credentials: bool` | `ok`: approves that terminal (its work starts an agent on `machine`, the gateway's when omitted, as the person deciding, with its model sign-in always and their other default credentials only when `credentials`) or denies it. LAN-open gateway only | edit | |
| `sandbox_audit` | `workspace` | `audit {entries}` | edit | `dine audit WS` |
| `net_audit` | `query: {sandbox?, user?, host?, credential?, since_ms?, until_ms?, blocked_only, kinds, limit}`, `summary: bool`, `fleet: bool` | `net_audit {parts: [{machine, records, more, rows, lost, error?}]}`: the network audit log ([net-audit.md](notes/net-audit.md)); a signed-in person gets their own sandboxes' records only | all | `dine audit net` |
| `net_verify` | | `net_verified {report: {files, records, chains, faults, lost}}` | edit | `dine audit verify` |
| `changes` | `workspace` | `changes {projects}` | all | |
| `diff` | `workspace`, `project`, `path` | `diff {text}` | all | |
| `set_delegate` | `workspace`, `delegate: u8` | `ok` | edit | `dine delegate WS LEVEL` |
| `set_model` | `agent`, `model`, `grant?` | `ok` | edit | `dine model set AGENT MODEL [--grant CRED]` |
| `resize_plan` | `workspace`, `resize: Resize` | `resize_plan {plan}` | edit | `dine set WS --dry-run` |
| `resize` | `workspace`, `resize: Resize` | `resize_plan {plan}` | edit | `dine set WS --cpus --memory --disk` |
| `update_policy` | `workspace`, `change: PolicyChange`. Signed. | `ok` | edit; a `mount` change: local | `dine net ...`, `dine cred grant/revoke`, `dine mount`, `dine unmount` |
| `prepare` | none | `ok` (when the base image is built) | edit | `dine setup` |
| `presets` | none | `presets {presets}` | all | `dine presets` |
| `models` | none | `models {providers, default_model}` | all | `dine models [FILTER]` |
| `provider_save` | `provider {id, name, api, base_url, env?, models}` | `machine_settings {settings}` | shared | `dine provider add ID --base-url URL [--env VAR] [--model M]... [--fetch]` |
| `provider_delete` | `id` | `machine_settings {settings}` | shared | `dine provider rm ID` |
| `provider_models` | `base_url`, `env?` | `provider_models {models}` | shared | `dine provider add ... --fetch` |
| `propose` | `text`, `catalog: ProposeCatalog` | `proposal {action, model}` | edit | |

`screen` returns the agent's status and the last `lines` lines of its terminal as plain text (at most 2000 lines and 256 KiB). It types nothing. It does not start a paused sandbox, and a stopped sandbox gives an empty `text`.

### 5.2 Files

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `file_upload` | `sha256`, `size: u64`, `offset: u64`, `data` (base64 piece) | `ok` | edit | |
| `file_upload_stream` | `sha256`, `size: u64` | `ok`, then takes `size` raw bytes on the stream, then `ok` once kept (or `error`) | edit | |
| `file_place` | `workspace`, `files: Attachment[]` | `placed {paths}` | edit | |

### 5.3 Ports and the sandbox's Chrome

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `tunnel` | `workspace`, `port: u16` | `ok`, then raw bytes | edit; Preview for its granted ports | `dine open WS [PORT]` |
| `grant_preview` | `workspace`, `port`, `key`, `ttl_secs?: u64` (at most 12 h) | `granted {expires}` | edit | |
| `lan_preview` | `workspace`, `port` | `lan_preview {url}`: the port's address under the preview domain when `DINE_PREVIEW_DOMAIN` is set, else the home network link | edit | |
| `preview_http` | | `ok`, then HTTP/1 to this machine's preview server, each request checked here ([previews.md](previews.md#sandboxes-on-other-machines)) | owner at the socket and devices (the machine the HTTPS proxy reaches sends it with its LAN gateway's key); not LanOpen or any role | |
| `browser` | `workspace`, `on: bool` | `ok` | edit | `dine browser WS [--off]` |

### 5.4 Chrome profiles

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `chrome_profile_list` | none | `chrome_profiles {profiles, uses}` | all | `dine browser profile ls` |
| `chrome_profile_import` | `name`, `archive` (base64 tar) | `chrome_profile_saved {profile}` | edit | `dine browser profile new NAME --from DIR` |
| `chrome_profile_set` | `profile`, `rename?`, `read_only?: bool` | `ok` | edit | `dine browser profile set` |
| `chrome_profile_sign_in` | `name`, `update?: bool`. Signed. | `created` | edit | `dine browser profile new/update` |
| `chrome_profile_save` | `workspace` | `chrome_profile_saved` | edit | `dine browser profile new/update` |
| `chrome_profile_remove` | `profile` | `ok` | edit | `dine browser profile rm` |

### 5.5 Credentials

Credential values never leave the machine and never enter a sandbox; sandboxes get placeholders.

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `cred_add` | `name`, `env`, `hosts: string[]`, `value?` (left out: keep the stored one), `headers?: string[]` | `ok` | edit | `dine cred add` |
| `cred_add_oauth` | `name`, `env`, `hosts`, `client_id`, `client_secret`, `refresh_token`, `token_url` | `ok` | edit | `dine cred import-gws` |
| `cred_list` | none | `credentials {credentials}` | all | `dine cred ls` (also `ssh-key ls`, `kube ls`, `db ls`, `cloud ls`) |
| `cred_remove` | `name` | `ok` | edit | `dine cred rm` (and the other `rm`s) |
| `cred_check` | `name` | `ok` | edit | |
| `cred_default` | `name`, `on: bool` | `ok` | edit | `dine cred default NAME on/off` |
| `cred_tags` | `name`, `tags: string[]` | `ok` | edit | `dine cred tag` |
| `cred_rename` | `name`, `label?` | `ok` | edit | `dine cred rename` |
| `cred_set_value` | `name`, `value`. Replaces a token's value in place: id, variable, hosts, headers, name, tags, default and grants stay; running sandboxes holding it send the new value from their next connection on, with no restart. Refused for connected accounts, OAuth, SSH keys, clusters, databases, cloud accounts and plug-ins, which sign in again or are added anew. | `ok` | edit (the credentials the asker sees, as for `cred_rename`) | `dine cred update` |
| `ssh_key_add` | `name`, `label?`, `private_key?` (left out: a new Ed25519 key), `passphrase?`, `hosts` | `ssh_key {key}` | edit | `dine ssh-key add`, `dine ssh-key gen` |
| `ssh_key_hosts` | `name`, `hosts` | `ok` | edit | `dine ssh-key hosts` |
| `ssh_key_pin` | `name`, `host`, `port: u16`, `keys: string[]`, `from?` | `ok` | edit +machine | `dine ssh-key pin` |
| `ssh_key_unpin` | `name`, `host`, `port` | `ok` | edit | `dine ssh-key unpin` |
| `ssh_use_list` | `key?` | `ssh_uses {uses}` | all | `dine ssh-key log` |
| `kube_add` | `name?`, `kubeconfig`, `context?`, `namespaces?`, `read_only?`, `cloud?` | `credentials` | edit | `dine kube add` |
| `kube_limits` | `name`, `namespaces`, `read_only` | `ok` | edit | `dine kube limits` |
| `cloud_add` | `name?`, `spec: CloudSpec`, `secret` | `credentials` | edit | `dine cloud add` |
| `db_add` | `name`, `engine?` (default `postgres`), `host`, `port`, `database`, `user`, `password`, `network`, `sslmode?`, `tls_name?`, `ca?`, `read_only`, `statement_timeout_ms?`, `tags?` | `credentials` | edit | `dine db add` |
| `db_guard` | `name`, `read_only`, `statement_timeout_ms?` | `ok` | edit | `dine db guard` |
| `db_test` | `name`. Signed. | `db_tested {report}` | edit | `dine db test` |
| `cred_plugin_install` | `dir` (a folder on this machine), `name?`, `port?`, `upstreams?`, `exec?` | `cred_plugins {plugins}` | local | `dine cred-plugin install` ([credential-plugins.md](credential-plugins.md)) |
| `cred_plugin_remove` | `name` | `ok` | local | `dine cred-plugin rm` |
| `cred_plugin_list` | none | `cred_plugins {plugins}` | all | `dine cred-plugin ls` |
| `cred_plugin_add` | `name`, `plugin`, `fields?`, `secrets`, `tags?`. Checked against the plug-in on the machine asked. | `credentials` | edit | `dine cred-plugin add` |

### 5.6 GitHub

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `github_repos` | `credential?`, `refresh?: bool`, `name?` (`owner/name`) | `repos {repos, loading}` | edit | |
| `github_feed` | `refresh?: bool` | `github_feed {accounts}` | edit | |
| `github_pull` | `credential`, `repo`, `number: u64`, `seen?: bool` | `github_pull {pull}` | edit | |
| `github_usage` | | `github_usage {usage}`: `dined`'s own GitHub calls in the last hour by source and credential, each sandbox's calls to api.github.com from the network audit log, and each GitHub credential's limits now (`/rate_limit`, free) | edit | `dine github usage` |

### 5.7 Connectors

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `connector_list` | none | `connectors {providers, token_providers, github_app?}` | all | `dine connect client ls` |
| `connector_client_set` | `provider`, `client?`, `label?`, `client_id`, `client_secret?`, `redirect_uri` | `ok` | shared | `dine connect client add` |
| `connector_client_rename` | `provider`, `client`, `label` | `ok` | shared | |
| `connector_client_remove` | `provider`, `client?` | `ok` | shared | `dine connect client rm` |
| `connect_begin` | `provider`, `client?`, `scopes?`, `redirect_uri`, `reconnect?`, `account?` | `connect_start {url}` | edit | |
| `connect_finish` | `state`, `code?`, `error?` | `connected {credential}` | edit | |
| `github_app_begin` | `redirect_uri`, `org?` | `github_app_form {action, manifest}` or `connect_start` | shared | |
| `github_installed` | `installation_id: u64` | `connected` | shared | |
| `aws_connect_begin` | `region`, `policies?` | `aws_connect_start {id, url}` (quick-create); on a fleet that hosts no template, `aws_connect_upload {id, template, console_url}` (the template, filled in, to upload on Create stack) | shared | `dine api` |
| `aws_connect_status` | `id` | `aws_connect_state {state, message?, credential?}` | shared | |
| `aws_template_set` | `url` | `ok` | shared | `dine connect aws-template URL` |
| `gcp_connect_begin` | `project_id`, `preset?`, `roles?`, `client?`, `redirect_uri`, `tags?` | `gcp_connect_start {id, url}` (Google's consent) | shared | `dine connect gcp` |
| `gcp_connect_status` | `id` | `cloud_connect_state {state, message?, steps, cleanup, credential?}` | shared | |
| `token_connect` | `provider`, `scope`, `token`, `label?`, `tags?` | `connected` | edit | `dine connect PROVIDER` |
| `connection_rename` | `credential`, `label?` | `ok` | edit | |
| `github_limits` | `credential`, `repositories?`, `workflows?`, `access?` (as in `new`), `copy?` | `connected` (mints a token with the limits, revokes the old one; `copy` makes a second connection) | edit | `dine connect github limit` |

### 5.8 Profile and people

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `profile_get` | none | `profile {profile, max_file?}` | all +machine | `dine profile show` |
| `profile_update` | `change: ProfileChange` | `profile` | edit (member: own changes only; `set_user`/`remove_user`: owner role) | `dine profile git/put/rm/learn/import` |
| `profile_blob` | `sha256`, `offset: u64` | `profile_blob {data, size}` | all +machine | `dine profile cat` |
| `profile_upload` | `sha256`, `size`, `offset`, `data` | `ok` | edit | `dine profile put` |
| `net_default_set` | `network?: Network` | `profile` | edit | `dine net default` |
| `me` | none | `me {email?, role}` | all | |
| `avatar` | none | `avatar {login?, image?, source?}` | all | |
| `user_avatar` | `email` | `avatar` | all | |

### 5.9 Schedules and workflows

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `schedule_list` | none | `schedules {schedules, runs, next}` | all | `dine schedule ls` |
| `schedule_save` | `schedule: Schedule` | `ok` | edit | `dine schedule add` |
| `schedule_delete` | `id` | `ok` | edit | `dine schedule rm` |
| `schedule_pause` | `id`, `paused: bool` | `ok` | edit | `dine schedule pause`, `dine schedule resume` |
| `schedule_run_now` | `id` | `ok` | edit | `dine schedule run-now` |
| `agent_def_list` | none | `agent_defs {defs, warnings, runs}` | all | `dine agents ls`, `dine agents show` |
| `agent_def_save` | `def: AgentDef` | `ok` | edit | `dine agents set` |
| `agent_def_remove` | `id` | `ok` | edit | `dine agents rm` |
| `agent_def_start` | `id`, `prompt?`, `files?` | `created` | edit | `dine agents start` |

`dine workflows` is an alias of `dine agents`. Saved agent definitions are the app's workflows.

### 5.10 Artifacts, transcripts and calls

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `artifact_list` | none | `artifacts {artifacts}` | all | |
| `artifact_get` | `id` | `artifact {artifact, body}` (HTML sanitised), for documents up to 2 MiB (what older apps ask) | all | |
| `artifact_read` | `id`, `path?`, `offset`, `version?` | `artifact_bytes {data, size, version, media?}`: up to 2 MiB (base64) of the document as `artifact_get` shows it, or of its image `path` (`artifact.files`) as sent; `media` is an image's type. Pass the first piece's `version` with the rest | all | |
| `artifact_delete` | `id` | `ok` | edit | |
| `call_list` | none | `calls {calls, settings?}` | all | |
| `call_decide` | `id`, `approve: bool` | `call {call}` | edit | |
| `call_hang_up` | `id` | `call` | edit | |
| `approval_list` | none | `approvals {approvals}`: what agents asked to do with a credential granted with approval, newest first | edit | `dine approvals` |
| `approval_decide` | `id`, `approve: bool` | `approval {approval}`; an approval is done at once, in the background | edit | `dine approvals approve/decline ID` |
| `call_limits_set` | `limits: calls::Limits` | `ok` | shared | |
| `call_connect` | `key` | `calls` | shared | |
| `call_disconnect` | none | `ok` | shared | |
| `transcript_list` | `query?`, `before?: [updated_ms, workspace]` | `transcripts {transcripts, more?}`: those the asker may see, newest first, a page of at most 3 MiB; with `query`, those holding each of its words; `more`: ask again with `before` the last one's | all | `dine transcript ls [TEXT]` |
| `transcript_get` | `workspace` | `transcript {transcript}` | all | |
| `transcript_read` | `workspace`, `name`, `offset` | `transcript_bytes {data, size}`: up to 1 MiB (base64) of log `name` (`<agent>/chat.jsonl`, or `<agent>/<harness>/<file>`, the harness's own) | all | `dine transcript show WS`, `dine transcript export WS [--raw]` |
| `transcript_delete` | `workspace` | `ok` | edit | `dine transcript rm WS` |

Transcripts are answered by the control plane: a worker passes these on. A person sees only the transcripts of their own workspaces.

Agents publish artifacts and ask for calls from inside their sandbox (`dine artifact publish`, `dine call`), through `from_sandbox`, not through these requests.

### 5.10a The orchestrator chat

A person's orchestrator ([design](design/orchestrator.md)): one sandbox per owner on the control plane, and the chat they talk to it in. Each request acts on the asker's own orchestrator: the signed-in person's, or for the owner at the machine and devices, the one nobody signed in started.

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `chat_start` | `harness: Harness` (a preset, not a command line), `credential?: string` (the stored account it signs in to its model with: one of `harness`'s sign-ins) | `created {agent}`: its sandbox, on this machine (the control plane), holding exactly `credential` and no other (none given: no credential; it signs in inside its terminal). Refused when the asker has one, or `credential` is not theirs or not a sign-in of `harness` | edit | |
| `chat_get` | `after: u64` (a revision), `wait_ms?: u32` (at most 25000) | `chat {items, rev, orchestrator?}`: every item changed after `after` (merge by `id`), the revision now, and the orchestrator's agent, state, status, activity line and `credentials` (the account it signs in with; none: not started). With `wait_ms` it answers as soon as something changed, else at the timeout | edit | |
| `chat_send` | `text` | `ok`: kept in the chat and queued for the orchestrator's agent; its sandbox starts if it was stopped or paused | edit | |
| `chat_decide` | `id: u64`, `approve: bool` | `chat_proposal {proposal?}`: on approval the proposal, once (the app then sends its request with the asker's own rights and reports with `chat_outcome`); declined: none, and the orchestrator is told | edit | |
| `chat_outcome` | `id`, `ok: bool`, `text` | `ok`: the approved proposal's result, kept in the chat and told to the orchestrator | edit | |

`ChatItem`: `{"id":3,"rev":9,"at_ms":1764331200000,"from":"owner"|"orchestrator"|"dine","text":"...","proposal"?:Proposal,"decision"?:Decision}`. `Proposal`, tagged by `kind`: `remove {workspace}`, `grant {workspace, credential}`, `new {projects, harness, prompt, credentials, machine?}`, `answer {agent, text}`. `Decision`, tagged by `state`: `pending`, `approved {at_ms}`, `declined {at_ms}`, `expired` (24 hours unanswered), `done {at_ms, ok, text}`.

The orchestrator itself speaks through its sandbox (`dine say`, `dine ask`, `from_sandbox`), never through these requests.

### 5.11 Notifications

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `notify_get` | none | `notify {settings}` | all | `dine mail show` |
| `notify_set` | `prefs: notify::Prefs` | `notify` | all | |
| `smtp_set` | `smtp?: notify::Smtp` (null: email off), `password?` | `notify` | shared | `dine mail set`, `dine mail off` |
| `smtp_test` | none | `notify` | shared | `dine mail test` |
| `inbox` | none | `inbox {items}` | all | |
| `inbox_read` | `ids?: string[]` (none: all) | `ok` | all | |
| `push_key` | none | `push_key {key, subscriptions}` | all | |
| `push_subscribe` | `endpoint`, `p256dh`, `auth` | `ok` | edit | |
| `push_unsubscribe` | `endpoint` | `ok` | edit | |

### 5.12 Voice

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `voice_get` | none | `voice {voice}` | all +machine | |
| `voice_set` | `settings?: VoiceSettings` (null: voice off) | `ok` | shared | |
| `voice_prefs_set` | `prefs: VoicePrefs` | `ok` | all | |
| `voice_voices` | none | `voice_voices {voices}` | all +machine | |
| `voice_preview` | `voice` | `voice_preview {audio}` | all +machine | |
| `voice_check` | none | `voice_check {check}` | edit +machine | |
| `voice_stream` | none | `ok`, then voice frames | edit +machine | |

### 5.13 Fleet and machines

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `fleet` | none | `fleet {machines, clients, relay?, control_plane?}` | all | `dine fleet` |
| `devices` | none | `devices {devices: [{id, name, gateway?, last_used?: {at_ms, machine, via}}], last_used_shown}`: the fleet's devices from the control plane (a worker passes it on, signed). `last_used` is the device key's last request to any machine of the fleet: when, the machine it reached (by id) and `via`: `relay`, `lan` (directly from a private address), `direct` (directly from a public address) or `local` (the CLI at that machine, signed with its device key); none if it made none since dine began keeping them. Devices act for the fleet's owner and belong to no person, so only the owner at the machine, devices, LanOpen and owner-role people see `last_used` (`last_used_shown: true`); members and viewers get the list without it. See below | all | |
| `web_config` | none | `web_config {machines, relay?, control_plane?}` | all | `dine web-config` |
| `add_client` | `key`, `name`, `gateway` (optional) | `ok` | local, on the control plane | `dine device add KEY --name NAME [--gateway]` |
| `pair_start` | `name` | `pair_started {device_code, user_code, expires_secs, interval_secs}`: on the pair ALPN only; the device shows `user_code` ([pairing.md](pairing.md)). 30 a minute per machine | pair | |
| `pair_poll` | `device_code` | `pair_status {status}`: `admitted`, or RFC 8628's `authorization_pending`, `slow_down`, `access_denied`, `expired_token`, `invalid_grant` | pair | |
| `pair_redeem` | `token`, `name` | `pair_started {...}` as `pair_start`, having scanned a code from `pair_invite`, which it uses up | pair | |
| `pair_lookup` | `code` | `pairing {pairing: {name, key, user_code, age_secs, expires_secs}}`: the device waiting with that code, as typed. 10 codes a minute per person or device that fit no device, then refused | owner, devices, owner-role people | |
| `pair_decide` | `code`, `approve: bool`, `key` (the device's key `pair_lookup` showed; needed on a worker) | `ok` once the device with that code is in the fleet (or refused); every owner hears of it | owner, devices, owner-role people | |
| `pair_invite` | none | `pair_invited {token, expires_secs}`: a one-time code for a QR code, 5 minutes | owner, devices, owner-role people | |
| `pair_invite_status` | `token` | `pair_invite_status {pairing?}`: the device that scanned it and waits, to approve with `pair_decide` | owner, devices, owner-role people | |
| `revoke` | `id` | `ok` | shared (the LAN gateway never forwards a machine's revoke) | `dine revoke ID` |
| `rename_machine` | `machine`, `name` | `ok` | shared +machine | `dine machine rename` |
| `create_invite` | none | `invite {token}` | local | `dine invite` |
| `join` | `token` | `ok` | local | `dine join TOKEN` |
| `set_relay` | `relay?` | `ok` | local | `dine relay set URL`, `dine relay reset` |
| `relay_reach` | `host` | `ok` | local | `dine relay check` |
| `machine_settings_get` | none | `machine_settings {settings}` | all | `dine machine show` |
| `machine_settings_set` | `settings: MachineSettings` | `machine_settings` | shared | `dine machine set` |
| `setup_script_get` | none | `setup_script {status: {sha256?, image?, image_base?, wanted?, building?, failed?: {image, at_ms, output}}}` | local | `dine machine show` |
| `setup_script_set` | `script?` (left out: removed). Up to 256 KiB. Answers at once; the image builds in the background ([setup-script.md](setup-script.md)) | `setup_script {status}` | local | `dine machine set --setup-script FILE` |
| `control_plane_set` | `to`: the machine taking over | `ok` | local, on the control plane | `dine machine set --control-plane --to MACHINE` |
| `control_plane_status` | none | `control_plane_status {status}` | all +machine | `dine machine check` |
| `grant_ledger` | none | `grant_ledger {ledger}` | local | `dine machine grants` |
| `conflict_list` | none | `conflicts {conflicts}` | all | |
| `conflict_dismiss` | `id: i64` | `ok` | shared | |

### 5.14 Updates

| op | fields | response | who | CLI |
|---|---|---|---|---|
| `update_status` | none | `update {status}` | all | `dine update` |
| `update_set` | `settings: UpdateSettings` | `update` | shared, but only turning `enabled` on or `paused` off; any other change: local | `dine update --enable/--disable/--channel/--every/...` |
| `update_pause` | `paused: bool` | `update` | shared for `paused: false`; `paused: true`: local | `dine update --pause/--resume` |
| `update_now` | none | `update` (after the check) | shared | `dine update --now` |

### 5.15 Wrapper

| op | fields | response | who |
|---|---|---|---|
| `as_user` | `email`, `role`, `request: Request` | the inner request's | a sign-in gateway only (section 4) |

### 5.16 Machine to machine

These come only from other machines (or a joining one). Owner, devices, LanOpen and people are refused.

| op | fields | response | from |
|---|---|---|---|
| `join_fleet` | `code`, `name`, `relay` | `fleet_log` | a joining machine |
| `sync_fleet` | `fleet`, `profile_head?`, `schedules?`, `updates?` | `fleet_log` | machine |
| `from_sandbox` | `caller: Caller`, `request: SandboxRequest` | depends on `request` | machine (a sandbox's `dine` command, answered with that sandbox's rights) |
| `file_blob` | `sha256`, `offset` | `profile_blob` | machine |
| `notify_relay` | `mails` | `ok` | machine |
| `to_control_plane` | `from: Forwarded`, `machine`, `request: Request`, `proof` (the asker's signature) | the inner request's | worker to control plane |
| `cp_credentials` | `names?`, `workspace?`, `proofs?: GrantProof[]`, `ask?` (granted with approval: recorded, never handed), `born?` (the sandbox's creation mark) | `held_credentials` | worker |
| `cp_approval_ask` | `workspace`, `born?`, `action`, `credential?`, `agent?`, `agent_title` | `approval_asked`; the control plane keeps it and does it once approved, if the ledger gives the sandbox the credential with approval | worker |
| `cp_approval_get` | `workspace`, `born?`, `id` | `approval`, only of that worker's sandbox | worker |
| `cp_github_parts` | `proof: GrantProof` (a signed `new` this worker starts) | `github_parts {add, drop, notes}`: the GitHub connections, limited to the agent's repositories, to give in place of the whole ones; made if there are none yet | worker |
| `cp_grant_import` | `grants` | `ok` | worker |
| `cp_aws_sign` | `request: Secret` | `aws_signed` | worker |
| `cp_chrome_profile_get` | `profile`, `owner?`, `workspace`, `agent`, `started_by?` | `held_chrome_profile` | worker |
| `cp_chrome_profile_put` | `profile`, `workspace`, `archive?`, `force?` | `ok` | worker |
| `cp_transcript_put` | `workspace`, `meta: Secret` (JSON of `transcripts::Meta`), `deleted?` | `transcript_logs {logs}` | worker (only the machine that first stored that workspace's transcript) |
| `cp_transcript_log` | `workspace`, `name`, `at`, `data: Secret` (base64, at most 1 MiB), `replace?`, `last?` | `ok` | worker (the same) |
| `cp_aws_callback` | `code`, `trust_anchor_arn`, `profile_arn`, `role_arn` | | the relay's host |
| `cp_callback_register` | `url`, `pin` | | the relay's host |
| `ssh_uses_record` | `uses` | `ok` | worker |
| `devices_used` | `used: [{key, at_ms, machine, via}]` | `ok`: the control plane keeps each device's latest, with the sending machine (from its connection) as `machine` and no time later than its own clock. It cannot check which devices reached a worker, so a worker that lies can only claim use on itself | worker |
| `creds_changed` | `names` | | control plane to worker |
| `state_export` | none | `state_export` | control plane |
| `state_blob` | `sha256`, `offset` | `profile_blob` | control plane |
| `state_drop` | none | refused | control plane |
| `state_release` | `manifest` | | control plane |
| `state_verify` | `manifest` | | worker |
| `run_start` | `run`, `schedule`, `def?` | `created` | control plane |
| `run_check` | `run` | `run_report` | control plane |
| `run_cleanup` | `workspaces` | | control plane |

That is 176 ops in all.

## 6. Examples

Requests are shown as the JSON inside one frame. Ids, keys and emails are placeholders. Long lists are cut with `...`.

**new**

```json
{"op":"new",
 "projects":[{"kind":"git","url":"https://github.com/example/app"}],
 "agent":{"harness":{"kind":"claude"},"prompt":"Fix the failing test in src/parse.rs"},
 "credentials":["github"]}
```
```json
{"result":"created","agent":"k3x9ab2q"}
```

**list**

```json
{"op":"list"}
```
```json
{"result":"workspaces","workspaces":[
  {"id":"k3x9ab2q","name":"app","state":"running","detail":null,"projects":["app"],
   "agents":[{"id":"k3x9ab2q","harness":{"kind":"claude"},"prompt":"Fix the failing test in src/parse.rs",
              "status":{"state":"working"},"activity":"Running cargo test","since":1764331200000,"stopped":false},
             {"id":"k3x9ab2q.1","harness":{"kind":"claude"},"prompt":"Record the demo",
              "status":{"state":"working"},"activity":"Enchanting…","since":1764330000000,"stopped":false,
              "stalled_since":1764330480000,"stalled_why":"no progress for 12 minutes; tool `python3 -` running"}],
   "ports":[3000],"port_info":[],
   "policy":{"network":{"allowlist":false,"allow":[],"deny":[]},"credentials":["github"],"mounts":[],
             "cpus":2,"memory_mib":1024,"disk_mib":20480},
   "browser_port":null,"resize":true,"delegate":0}]}
```

**watch**

```json
{"op":"watch","usage":false}
```
```json
{"result":"ok"}
```
then, now and after every change:
```json
{"event":"workspaces","workspaces":[...],"build":{"...":"..."}}
```

An agent that says it works but made no progress for the machine's stall window (`stall_minutes`, default 3) carries `stalled_since` (Unix ms since its last progress) and `stalled_why`, and `dine ls` shows it as `stalled`. Progress is its screen changing beyond its spinner glyph and elapsed timer (Claude Code's token counter or a new tool line counts), or the tool it runs using CPU or writing. Both fields go when it makes progress or its turn ends. Its owner's bell rings once per stall (a `needs_input` notification); send `interrupt` to press Esc in its terminal.

**attach**

```json
{"op":"attach","agent":"k3x9ab2q"}
```
```json
{"result":"ok"}
```
then the client sends a terminal `Hello` frame and both sides exchange terminal frames.

**screen**

```json
{"op":"screen","agent":"k3x9ab2q.1","lines":20}
```
```json
{"result":"screen","status":{"state":"idle"},"text":"test result: ok. 42 passed; 0 failed\n> "}
```

**send_message**

```json
{"op":"send_message","agent":"k3x9ab2q","text":"Also update the README"}
```
```json
{"result":"message_queued","id":3}
```


A message waits until the agent is ready (not working, its sandbox running) and is typed in then. With `"now":true` it is typed in at once, even while the agent works (Claude Code and Codex queue what is typed mid-turn); it is marked delivered when its typing begins. It is read once the agent took it: for Claude Code, when its UserPromptSubmit hook reports that it submitted that text (`attempts` lists each typing); for other agents, when a turn starts or ends after the typing.

**messages**

```json
{"op":"messages","agent":"k3x9ab2q"}
```
```json
{"result":"messages","messages":[
  {"id":3,"text":"Also update the README","from":"alice@example.com","queued_ms":1764331260000,
   "delivered_ms":1764331300000,"read_ms":1764331302000}]}
```

**stop**, **start**, **remove** (same shape)

```json
{"op":"stop","workspace":"k3x9ab2q"}
```
```json
{"result":"ok"}
```

**stop_agent**

```json
{"op":"stop_agent","agent":"k3x9ab2q.1"}
```
```json
{"result":"ok"}
```

**add_agent**

```json
{"op":"add_agent","workspace":"k3x9ab2q","agent":{"harness":{"kind":"codex"},"prompt":"Review the diff"}}
```
```json
{"result":"created","agent":"k3x9ab2q.1"}
```

**update_policy**, grant a credential (signed when sent by a device)

```json
{"op":"update_policy","workspace":"k3x9ab2q","change":{"change":"grant","credential":"github"}}
```
```json
{"result":"ok"}
```

**update_policy**, allow a host

```json
{"op":"update_policy","workspace":"k3x9ab2q","change":{"change":"net_allow","host":"pypi.org"}}
```
```json
{"result":"ok"}
```

**resize_plan**

```json
{"op":"resize_plan","workspace":"k3x9ab2q","resize":{"cpus":4,"memory_mib":4096,"disk_mib":null}}
```
```json
{"result":"resize_plan","plan":{"current":{"cpus":2,"memory_mib":1024,"disk_mib":20480},
 "target":{"cpus":4,"memory_mib":4096,"disk_mib":20480},"how":"live","why":null,"refused":null,
 "warnings":[],"capacity":{"...":"..."},"min":{"...":"..."},"max":{"...":"..."},"memory_used_mib":610}}
```

**cred_add**

```json
{"op":"cred_add","name":"github","env":"GITHUB_TOKEN","hosts":["github.com","api.github.com"],
 "value":"<token>","headers":[]}
```
```json
{"result":"ok"}
```

**cred_list**

```json
{"op":"cred_list"}
```
```json
{"result":"credentials","credentials":[
  {"name":"github","id":"github","added":1764330000,"env":"GITHUB_TOKEN",
   "hosts":["github.com","api.github.com"],"headers":[],"grant_by_default":true,
   "identity":{"kind":"github","status":"ok","checked":1764330001,"login":"alice-example","ending":"WXYZ"}}]}
```

**cred_default**

```json
{"op":"cred_default","name":"github","on":true}
```
```json
{"result":"ok"}
```

**schedule_list**

```json
{"op":"schedule_list"}
```
```json
{"result":"schedules",
 "schedules":[{"id":"nightly-tests","name":"Nightly tests","machine":"<machine id>",
   "target":{"kind":"new_sandbox","repos":["https://github.com/example/app"],"harness":{"kind":"claude"},
             "prompt":"Run the test suite and report failures","credentials":null,"machine":null,"size":null,
             "keep":{"kind":"delete"},"delegate":0},
   "when":{"kind":"cron","expr":"0 2 * * *"},"tz":"Europe/Lisbon","paused":false,"idle_wait_secs":600,
   "created_ms":1764330000000,"updated_ms":1764330000000,"deleted":false,"owner":"alice@example.com",
   "overlap":false,"lend_credentials":false,"auto_nudge":false}],
 "runs":[...],
 "next":{"nightly-tests":1764381600}}
```

A target's optional `github` says what each run may do on GitHub, as `new` takes it; without it, a GitHub App connection a run gets reaches the target's repositories only. A run's `note` says what it started without, and why.

**schedule_save**: the same `Schedule` object as above under `schedule`. `dined` sets `machine`, `created_ms` and `updated_ms` itself.

```json
{"op":"schedule_save","schedule":{"id":"nightly-tests","name":"Nightly tests","machine":"","target":{...},
 "when":{"kind":"cron","expr":"0 2 * * *"},"tz":"Europe/Lisbon","paused":false,"idle_wait_secs":600,
 "created_ms":0,"updated_ms":0,"deleted":false,"owner":null}}
```
```json
{"result":"ok"}
```

**schedule_pause**, **schedule_run_now**

```json
{"op":"schedule_pause","id":"nightly-tests","paused":true}
{"op":"schedule_run_now","id":"nightly-tests"}
```
```json
{"result":"ok"}
```

**agent_def_list**

```json
{"op":"agent_def_list"}
```
```json
{"result":"agent_defs",
 "defs":[{"id":"inbox-triage","name":"Inbox triage","icon":"inbox","description":"Sorts new mail",
          "harness":{"kind":"claude"},"instructions":"","prompt":"Triage my unread mail",
          "repos":[],"credentials":["google-alice"],"network":{"allowlist":true,"allow":["gmail.googleapis.com"],"deny":[]},
          "delegate":false,"auto_nudge":false,"untrusted_input":true,"notify":true,"builtin":false,
          "created_ms":1764330000000,"updated_ms":1764330000000,"deleted":false,"lend_credentials":false}],
 "warnings":{"inbox-triage":[]},
 "runs":[]}
```

**agent_def_save**

```json
{"op":"agent_def_save","def":{"id":"inbox-triage","name":"Inbox triage","harness":{"kind":"claude"},
 "prompt":"Triage my unread mail","credentials":["google-alice"]}}
```
```json
{"result":"ok"}
```

**agent_def_start**

```json
{"op":"agent_def_start","id":"inbox-triage","prompt":"Only mail from today"}
```
```json
{"result":"created","agent":"p7m2c8rd"}
```

**artifact_list**

```json
{"op":"artifact_list"}
```
```json
{"result":"artifacts","artifacts":[
  {"id":"3f9a0c1d2e4b5a69","title":"Test report","format":"markdown","size":2048,
   "created_ms":1764331400000,"workspace":"k3x9ab2q","agent":"k3x9ab2q","agent_title":"app",
   "owner":"alice@example.com"}]}
```

**artifact_get**

```json
{"op":"artifact_get","id":"3f9a0c1d2e4b5a69"}
```
```json
{"result":"artifact","artifact":{"id":"3f9a0c1d2e4b5a69","...":"..."},"body":"# Test report\n\n42 passed."}
```

**artifact_read**

```json
{"op":"artifact_read","id":"3f9a0c1d2e4b5a69","offset":0}
```
```json
{"result":"artifact_bytes","data":"IyBUZXN0IHJlcG9ydAoKNDIgcGFzc2VkLg==","size":25,"version":"body"}
```

**fleet**

```json
{"op":"fleet"}
```
```json
{"result":"fleet",
 "machines":[{"id":"<machine key>","name":"desk","relay":"https://relay.example.com"}],
 "clients":[{"id":"<device key>","name":"alice phone"}],
 "control_plane":"<machine key>"}
```

**devices**

```json
{"op":"devices"}
```
```json
{"result":"devices",
 "devices":[{"id":"<device key>","name":"alice phone","last_used":{"at_ms":1764331200000,"machine":"<machine key>","via":"relay"}},
            {"id":"<gateway key>","name":"desk LAN gateway","gateway":true}],
 "last_used_shown":true}
```

Every machine notes each device key's last request in memory. A worker tells the control plane once a minute (`devices_used`); the control plane saves the record once a minute and when `dined` stops, to `device-use.json` in its data directory (a file of its own, not the database, so a build from before ignores it). Revoking a device (or its leaving the fleet any other way) removes its record from memory and disk at once. Members and viewers also do not see which devices are gateways. The record stays with the machine that kept it: after a control plane handover, the new one starts an empty record.

**me**

```json
{"op":"me"}
```
```json
{"result":"me","email":"alice@example.com","role":"member"}
```

**an error**

```json
{"op":"stop","workspace":"zzzzzzzz"}
```
```json
{"result":"error","message":"no workspace zzzzzzzz"}
```

(The exact message text comes from the code path that failed.)

## 7. Scripts: `dine api` and `dine device key`

### `dine api [JSON]`

Sends one request to this machine's `dined` over the Unix socket, as the owner, and prints the JSON answer. The request comes from the argument, or from stdin when there is none. It is checked against this `dine` binary's `Request` type first, so a typo fails before anything is sent. The command exits 1 when the answer is `{"result":"error",...}`. A request whose op is in `SIGNED_OPS` is signed with the CLI's device key when it has one and this machine is a worker, exactly as the app signs it.

```
dine api '{"op":"screen","agent":"k3x9ab2q","lines":10}'
echo '{"op":"list"}' | dine api
dine api '{"op":"watch","usage":true}'     # one JSON line per event until stopped
```

The commands that list or show take `--json` and print the same answer as JSON: `ls` (`list`), `fleet`, `presets`, `models`, `messages`, `screen`, `logs` (`failure_log`), `audit` (`sandbox_audit`), `audit net` (`net_audit`), `audit verify` (`net_verify`), `cred ls` (`cred_list`, which also holds the SSH keys, clusters, cloud accounts and databases those commands list), `schedule ls`, `workflows ls|show` (`agent_def_list`), `browser profile ls`, `connect client ls` (`connector_list`), `mail show` (`notify_get`), `profile show` (`profile_get`) and `machine show` (`machine_settings_get`).

`attach`, `tunnel` and `voice_stream` switch the stream to frames of their own and are refused here: use `dine attach` and `dine open`.

### `dine --on MACHINE`

Sends the command's requests to another machine of the fleet over iroh on the client ALPN, with the CLI's device key, as the app does: that machine sees `Client(key)` and checks it per request like the app. The machine's id and the control plane's come from this machine's fleet log; granting requests are signed for that id. Only commands that do nothing but ask a `dined` take it (`new`, `ls`, `attach`, `screen`, `send`, `api`, `stop`, `rm`, `cred`, `schedule`, `workflows` and the like); setting up or checking a host (`setup`, `machine set --control-plane`, `machine check`, `relay`, `update`, ...) refuses it. Without a device key nothing is sent.

### `dine device key`

Signs this machine's CLI in as a device of the fleet, as `dine device add` does for the app's key. The first time it makes the key (0600, `cli-device.key` in dinery's state directory, `~/.local/share/dine`, which no sandbox may mount, sealed with the database key like the machine's own keys; one in the clear is refused: remove it, run `dine device key` again and revoke the old key) and admits it through this machine, which tells the control plane at once. It prints the public key, and is safe to run again.

From then on the CLI signs granting requests (`new`, `update_policy`, `chrome_profile_sign_in`, `db_test`) as the app does. On a worker, `dine new --cred X` and `dine cred grant` work under the same grant-ledger rules as the app: the control plane checks the signature and grants only what the request asked. Without a key, they are refused on a worker with the message in section 4. A key file another user owns, a link, or one others may read is refused.

`dine revoke <key>` removes it, like any device. Revoking this machine removes it too, since this machine admitted it.

On a worker, `dined` also checks a signed request's signature before it acts (made for this machine, within 10 minutes, by a device it knows) and refuses a bad one at once; the control plane still makes the real check.

## 8. Moving work over plain HTTP

For a terminal with no `dine` and no sign-in cookie ([work-handoff.md](work-handoff.md)), the LAN-open port also answers these paths, and only these, exactly (`crates/dine/src/handoff_http.rs`). The sign-in proxy sends them on without signing in, drops `X-Auth-Request-Email` and `X-Auth-Request-Picture`, and sets `X-Dine-Public: 1` ([self-hosting.md](self-hosting.md#moving-work-from-a-terminal)); `dined` never reads the person's email on them, and refuses any other request carrying `X-Dine-Public` or naming a `/handoff` path (a WebSocket, an image). The proxy's secret is still required.

| Method and path | Authorized by | Answer |
|---|---|---|
| `GET /handoff/<code>` | a live pack code (`pack_link`) | a shell script that fetches the pack below and runs it; a used or expired code gets a script that says so |
| `GET /handoff/<code>/pack?have=<commit>...` | the pack code, used up | the pack (`application/octet-stream`, `Content-Disposition: attachment`, `Content-Length`), streamed from the sandbox's machine as the person who asked for the code |
| `GET /handoff` | nothing (a static script) | the shell script that sends a clone's work |
| `POST /handoff/device` | nothing, rate limited | RFC 8628 3.2: `{device_code, user_code, verification_uri, verification_uri_complete, expires_in: 600, interval: 5}`; form fields `folder`, `branch`, `origin` (the clone's remote: its GitHub repository) and `prompt` (the agent's first message, all the token will send) are shown to the person approving, without control or invisible characters |
| `POST /handoff/token` | the device code | RFC 8628 3.5: `{access_token, token_type: "Bearer", expires_in: 1800, approved_by}` once approved (`approved_by`: who, on which machine, for the terminal to show before sending), else `400 {error}`: `authorization_pending`, `slow_down` (asked sooner than the interval: 5 s more), `access_denied`, `expired_token`, `invalid_grant` (unknown, or its token was given already) |
| `POST /handoff/upload?offset=N` | `Authorization: Bearer <token>` | appends the body (at most 16 MiB, with `Content-Length`) to the upload when `N` is where it ends; `{received}`. At most 2 GiB each, 4 GiB waiting in all; an upload no token can use any more (30 minutes) is deleted |
| `POST /handoff/finish` | the token, used up as it starts | makes a pack of the upload (sessions scrubbed), sends it to the approved machine (`file_upload_stream`), starts the agent there as the approving person (`new` with `resume`) with the first message the person saw, then follows its sandbox as that person (`list` every half second, up to 30 minutes). `text/plain`, one line per step the sandbox reports, ending with `ok <url>` once it runs, or `error <why>` lines when it failed or was stopped or removed; a refusal before the agent is made is a `400` with `error` lines |

The upload is `<size> <name>\n` and that many bytes, in turn: `folder` (the clone's absolute path), `project`, `branch`, `origin`, `session`, `repo.bundle`, and `claude/<session file>`; anything else, a path out of the session folder, or a part cut short refuses it (`work_pack::read_upload`).

Every code and token is 256 random bits, kept only as its SHA-256. Pack codes last 5 minutes and work once (16 waiting per person); a terminal waits at most 10 minutes for approval; its token lasts 30 minutes and starts one agent. Per client (`X-Real-Ip`, which the proxy sets, read only once the proxy has proven itself with its secret; an IPv6 client counts as its /64): 10 sign-ins a minute; 20 requests a minute naming no live code or token, then `429`. At most 32 requests on these paths at once and 4 that move bytes, else `503`; a body must arrive within 30 s.
