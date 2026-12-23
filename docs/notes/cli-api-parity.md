# dine app vs host CLI: request parity

The web app (`web/src`) and the host CLI (`dine`, `crates/dine/src/main.rs` plus `cli_*.rs`) both send the same `Request` frames (`crates/dine-proto/src/lib.rs`, tagged by `op`) to dined. The tables below list every op the app sends (128 ops, found by grepping `op: "..."` in `web/src`, skipping tests, `types.ts` and the demo), the file that sends it, and the host CLI command that sends the same op. "none" means no host CLI command sends it. One difference applies to every row: the app picks the machine for each request (`dine.request(machine, ...)`), while the host CLI only talks to the local dined socket (`Client::connect(&paths.socket)`), so no CLI command could act on another machine of the fleet. Since this work, `dine --on MACHINE ...` sends any request-only command to another machine as the CLI's own device. `SandboxRequest` (in-sandbox calls from the guest CLI, `crates/dine-guest/src/cli.rs`) is out of scope; it is noted only where the guest CLI has a command the host CLI lacks.

Gap? values: "no" = a host CLI command sends this op with what the app sets; "partial" = a CLI command sends it but cannot set some field the app sets; "yes" = no host CLI command sends it.

Two ops are declared in `web/src/types.ts` but never sent by the app: `connection_rename` and `cred_add_oauth` (the CLI sends `cred_add_oauth` from `dine cred import-gws`).

**Every op in these tables can now be sent from the CLI with `dine api '<json>'`** ([api.md](../api.md) section 7), over the owner's socket, with granting requests signed by the CLI's device key (`dine device key`) as the app signs them. So no app action is out of the CLI's reach; a "yes" below means there is no dedicated, typed command for it yet, not that the CLI cannot do it. Rows closed by this work say so.

## Agents and sandboxes

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| New agent form: start an agent in a new sandbox (`web/src/new-agent.tsx`) | `new` | `dine new [REPO...] --agent A "prompt"` with `--cred`, `--no-creds`, `--net/--allow/--deny`, `--allow-delegate`, `--allow-grandchildren`, `--browser-profile`, `--bare`, `--bare-notify`, `--github`, `--github-repo`, `--github-all-repos` | partial: `--model`, `--instructions`, `--cpus` and `--memory` added by this work; a git branch with `URL#BRANCH` the machine with `dine --on MACHINE new`, and attached files with `--file PATH` |
| Admission check on connect (`web/src/dine.ts`) | `list` | `dine ls` | no |
| Live list of sandboxes and agents (`web/src/ws-transport.ts`) | `watch` | `dine api '{"op":"watch"}'` (one JSON line per event) | no (closed by this work) |
| Stop sandbox (`web/src/lifecycle.ts`, also bulk in `web/src/bulk-view.tsx`) | `stop` | `dine stop WS` | no |
| Start sandbox (`web/src/lifecycle.ts`, bulk) | `start` | `dine start WS` | no |
| Pause sandbox (`web/src/lifecycle.ts`, bulk) | `pause` | `dine pause AGENT_OR_WS` | no |
| Delete sandbox (`web/src/lifecycle.ts`, `web/src/lifecycle-menu.tsx`, bulk); discard a sign-in sandbox (`web/src/browser-profiles.tsx`) | `remove` | `dine rm WS` | no |
| Stop agent / Close shell (`web/src/lifecycle.ts`, bulk) | `stop_agent` | `dine kill AGENT` | no |
| Delete agent, keep its sandbox (`web/src/lifecycle.ts`) | `remove_agent` | none | yes |
| Add agent to a running sandbox (`web/src/settings.tsx`); Open shell (`web/src/shells.ts`) | `add_agent` | `dine agent WS --agent A "prompt"` (a shell: `--agent` with a shell command line) | no |
| Add project to a sandbox (`web/src/settings.tsx`) | `add_project` | `dine project add WS SOURCE` | no |
| Remove project (`web/src/settings.tsx`) | `remove_project` | `dine project rm WS NAME` | no |
| Delegation level (`web/src/settings.tsx`) | `set_delegate` | `dine delegate WS off/children/grandchildren` | no |
| Change sandbox network (`web/src/settings.tsx`, change `net_set`) | `update_policy` | `dine net allow/deny/only/reset WS` (sends `net_allow`/`net_deny`/`net_only`/`net_reset`, same effect) | no |
| Remove a mount (`web/src/settings.tsx`, change `unmount`) | `update_policy` | `dine unmount WS GUEST` | no |
| Grant or revoke a credential on a sandbox (`web/src/settings.tsx` via `web/src/cred-grants.ts`) | `update_policy` | `dine cred grant/revoke WS NAME` | no |
| Resize: preview (`web/src/resize.tsx`) | `resize_plan` | `dine set WS --cpus/--memory/--disk --dry-run` | no |
| Resize: apply (`web/src/resize.tsx`) | `resize` | `dine set WS ...` | no |
| Audit pane (`web/src/audit-pane.tsx`) | `sandbox_audit` | `dine audit WS` | no |
| Network tab (`web/src/net-pane.tsx`); fleet Network page, /network (`web/src/net-page.tsx`) | `net_audit` | `dine audit net --sandbox WS` | no |
| Agent presets list (`web/src/presets.ts`) | `presets` | `dine presets` | no |
| Command bar: sentence to proposed action (`web/src/command-bar.tsx`) | `propose` | none | yes |
| Start the sandbox's Chrome (`web/src/browser/chrome.ts`) | `browser` | `dine browser WS` (`--off` to stop) | no |
| Chrome profiles list (`web/src/browser-profiles.tsx`, `web/src/command-bar.tsx`) | `chrome_profile_list` | `dine browser profile ls` | no |
| Import a Chrome profile (`web/src/browser-profiles.tsx`) | `chrome_profile_import` | `dine browser profile new NAME --from DIR` | no |
| Sign in a profile in a sandbox Chrome (`web/src/browser-profiles.tsx`) | `chrome_profile_sign_in` | `dine browser profile new NAME` / `update NAME` | no |
| Keep the signed-in profile (`web/src/browser-profiles.tsx`) | `chrome_profile_save` | same `new`/`update` flow (on Enter) | no |
| Profile read-only toggle (`web/src/browser-profiles.tsx`) | `chrome_profile_set` | `dine browser profile set NAME --read-only/--rename` | no |
| Remove a profile (`web/src/browser-profiles.tsx`) | `chrome_profile_remove` | `dine browser profile rm NAME` | no |

Bulk actions (`web/src/bulk-view.tsx`) send the same lifecycle ops for many selected rows at once; the CLI takes one id per call.

## Terminal and screen

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Open an agent's terminal (`web/src/ws-transport.ts`) | `attach` | `dine attach AGENT` | no |
| See what an agent's terminal shows (the agent page) | `screen` (the app reads it from `attach`) | `dine screen AGENT [--lines N]` | no (closed by this work) |
| Interrupt a stalled agent (its notice's **Interrupt**) | `interrupt` | `dine interrupt AGENT` | no |
| Rename an agent (its More menu, the agents list; `web/src/rename.tsx`) | `rename_agent` | `dine rename AGENT "NAME"` | no |
| Rename a group on the Agents page (`web/src/rename.tsx`) | `rename_group` | `dine rename --group AGENT "NAME"` | no |
| Drop files onto the terminal: write them into the sandbox (`web/src/terminal.tsx`) | `file_place` | none | yes |
| Upload file chunks before `new`, `agent_def_start`, `file_place` or a schedule (`web/src/files.ts`) | `file_upload` | `dine new --file PATH` (for `new`) | partial: not yet for `agents start`, `file_place` or schedules |

## Messages

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Send a message to an agent (`web/src/notice-bar.tsx`, `web/src/voice-button.tsx`) | `send_message` | `dine send AGENT "text"`, `--now` to type it in while the agent works | no |
| An agent's messages and delivery state (`web/src/notice-bar.tsx`) | `messages` | `dine messages AGENT` | no |

## Credentials, connectors, OAuth

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| List credentials (`web/src/my-credentials.tsx`, `agent-fields.tsx`, `command-bar.tsx`, `connectors.tsx`, `cred-name.tsx`, `settings.tsx`, `workflows.tsx`) | `cred_list` | `dine cred ls` (also `dine db/kube/cloud/ssh-key ls`) | no |
| Add a credential (`web/src/my-credentials.tsx` via `web/src/cred-form.ts`) | `cred_add` | `dine cred add NAME --preset/--env/--host/--header/--keep-value` | no |
| Remove a credential or connection (`web/src/my-credentials.tsx`, `web/src/connectors.tsx`, `web/src/ssh-key.tsx`) | `cred_remove` | `dine cred rm` (also `dine db/kube/cloud/ssh-key rm`) | no |
| Check a credential works (`web/src/my-credentials.tsx`) | `cred_check` | none | yes |
| New agents get it by default (`web/src/my-credentials.tsx`) | `cred_default` | `dine cred default NAME on/off` | no |
| Edit tags (`web/src/cred-edit.tsx`) | `cred_tags` | `dine cred tag NAME TAGS...` | no |
| Rename (label) (`web/src/cred-edit.tsx`) | `cred_rename` | `dine cred rename NAME NEW` | no |
| Replace a token's value (`web/src/cred-edit.tsx`) | `cred_set_value` | `dine cred update NAME` (value on stdin) | no |
| Connectors page: providers and clients (`web/src/connectors.tsx`) | `connector_list` | `dine connect client ls [PROVIDER]` | no |
| Add or edit an OAuth client (`web/src/connectors.tsx`) | `connector_client_set` | `dine connect client add PROVIDER --client-id --redirect-uri [--label]` (secret on stdin) | no |
| Rename an OAuth client (`web/src/connectors.tsx`) | `connector_client_rename` | none | yes |
| Remove an OAuth client (`web/src/connectors.tsx`) | `connector_client_remove` | `dine connect client rm PROVIDER CLIENT` | no |
| Connect an account by OAuth: start (`web/src/connectors.tsx`) | `connect_begin` | none | yes |
| Connect an account by OAuth: finish with the code (`web/src/connectors.tsx`) | `connect_finish` | none | yes |
| Install the GitHub App (`web/src/connectors.tsx`) | `github_app_begin` | none | yes |
| GitHub App installed callback (`web/src/connectors.tsx`) | `github_installed` | none | yes |
| Connect AWS (CloudFormation quick-create, or the template to upload on Create stack when the fleet hosts no template): start (`web/src/connectors.tsx`) | `aws_connect_begin` | none (`dine connect aws-template` only sets where the template is hosted; `dine api` sends it) | yes |
| Connect AWS: poll status (`web/src/connectors.tsx`) | `aws_connect_status` | none | yes |
| Connect a token service, e.g. Cloudflare (`web/src/connectors.tsx`, `web/src/token-dialog.tsx` via `web/src/cloudflare-view.ts`) | `token_connect` | `dine connect PROVIDER [--label] [--tag] [--scope]` (token on stdin) | no |

## Cloud, kube, db, SSH keys

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Add AWS, GCP or Azure account (`web/src/cloud-account.tsx` via `web/src/cloud-view.ts`) | `cloud_add` | `dine cloud add aws/gcp/azure ...` | no |
| Add a Kubernetes cluster (`web/src/kube-cluster.tsx` via `web/src/kube-view.ts`) | `kube_add` | `dine kube add --kubeconfig --context --name --namespace --read-only --cloud` | no |
| Change cluster limits (`web/src/my-credentials.tsx`) | `kube_limits` | `dine kube limits NAME --namespace --read-only` | no |
| Add a database (`web/src/db-cred.tsx` via `web/src/db-view.ts`) | `db_add` | `dine db add NAME ...` | no |
| Change database guard (`web/src/my-credentials.tsx`) | `db_guard` | `dine db guard NAME --read-write --statement-timeout` | no |
| Test a database (`web/src/my-credentials.tsx`) | `db_test` | `dine db test NAME` | no |
| Add or generate an SSH key (`web/src/ssh-key.tsx` via `web/src/ssh-view.ts`) | `ssh_key_add` | `dine ssh-key add NAME --file` / `dine ssh-key gen NAME` | no |
| Change a key's hosts (`web/src/ssh-key.tsx`) | `ssh_key_hosts` | `dine ssh-key hosts NAME HOSTS...` | no |
| Pin a host key (`web/src/ssh-key.tsx` via `web/src/ssh-view.ts`) | `ssh_key_pin` | `dine ssh-key pin NAME HOST --key` | no |
| Unpin a host (`web/src/ssh-key.tsx`) | `ssh_key_unpin` | `dine ssh-key unpin NAME HOST` | no |
| Key's login log (`web/src/ssh-key.tsx`) | `ssh_use_list` | `dine ssh-key log [NAME]` | no |

## Workflows and schedules

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Workflows list (`web/src/agent-defs-store.ts`) | `agent_def_list` | `dine agents ls` / `dine agents show ID` | no |
| Save, edit or duplicate a workflow (`web/src/workflows.tsx`) | `agent_def_save` | `dine agents set ID ...` | partial: no flag for sharing (`shared`), "runs use this workflow's credentials" (`lend_credentials`) or "dine may nudge its agents" (`auto_nudge`) |
| Delete a workflow (`web/src/workflows.tsx`) | `agent_def_remove` | `dine agents rm ID` | no |
| Start a workflow (`web/src/workflows.tsx`, `web/src/new-agent.tsx`) | `agent_def_start` | `dine agents start ID [PROMPT]` | partial: no attached files (`files`), no machine choice |
| Schedules list (`web/src/schedules-store.ts`) | `schedule_list` | `dine schedule ls` | no |
| Create or edit a schedule (`web/src/schedules.tsx`) | `schedule_save` | `dine schedule add ...` | partial: create only (no edit of an existing schedule), no attached files, no sharing, no `lend_credentials`, no idle wait |
| Pause or resume (`web/src/schedules.tsx`) | `schedule_pause` | `dine schedule pause/resume ID` | no |
| Run now (`web/src/schedules.tsx`) | `schedule_run_now` | `dine schedule run-now ID` | no |
| Delete (`web/src/schedules.tsx`) | `schedule_delete` | `dine schedule rm ID` | no |

## Profile, skills, memory, sharing

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Read the profile (`web/src/agent-defaults.tsx`, `app-settings.tsx`, `appearance.tsx`, `network-field.tsx`, `profile-page.tsx`, `share.tsx`) | `profile_get` | `dine profile` / `dine profile show` | no |
| Git identity (`web/src/agent-defaults.tsx`, change `git`) | `profile_update` | `dine profile git NAME EMAIL` | no |
| Add instruction, skill or memory files (`web/src/agent-defaults.tsx`, change `put_files`) | `profile_update` | `dine profile put PATH [FILE]` (sends `put_blobs`, same result) | no |
| Remove a profile file (`web/src/agent-defaults.tsx`, change `remove_file`) | `profile_update` | `dine profile rm PATH` | no |
| Let memory flow back (`web/src/agent-defaults.tsx`, change `learn`) | `profile_update` | `dine profile learn on/off` | no |
| A person's own git identity (`web/src/agent-defaults.tsx`, changes `set_identity`, `remove_identity`) | `profile_update` | none | yes |
| Share or unshare the profile, a skill or a file (`web/src/agent-defaults.tsx`, `web/src/share.tsx` via `web/src/share-view.ts`, changes `share`, `unshare`) | `profile_update` | none | yes |
| People: add, change role, remove (`web/src/app-settings.tsx`, changes `set_user`, `remove_user`) | `profile_update` | none | yes |
| Terminal typography (`web/src/appearance.tsx`, change `set_terminal`) | `profile_update` | none | yes |
| GitHub login for a person's avatar (`web/src/profile-page.tsx`, change `set_github`) | `profile_update` | none | yes |
| Download a profile file (`web/src/agent-defaults.tsx`) | `profile_blob` | `dine profile cat PATH` | no |
| Default network for new agents (`web/src/agent-defaults.tsx`) | `net_default_set` | `dine net default ...` / `--reset` | no |
| Who am I and my role (`web/src/use-me.ts`, `bulk-view.tsx`, `network-field.tsx`) | `me` | none | yes |
| My avatar (`web/src/avatar.ts`) | `avatar` | none (browser only) | yes |
| Another person's avatar (`web/src/avatar.ts`) | `user_avatar` | none (browser only) | yes |

`profile_update` is counted once; the CLI covers 4 of its 11 changes the app sends.

## Artifacts

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Artifacts list (`web/src/artifacts-store.ts`) | `artifact_list` | none (guest `dine artifact list` inside a sandbox only) | yes |
| Open an artifact (`web/src/artifact-page.tsx`) | `artifact_read` | none | yes |
| Delete an artifact (`web/src/artifacts-store.ts`) | `artifact_delete` | none | yes |

## Files, changes, pushes, previews, recovery

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Changes pane: changed files and unpushed work (`web/src/changes-pane.tsx`, `web/src/changes.tsx`, warning before delete in `web/src/lifecycle-menu.tsx`) | `changes` | none | yes |
| A file's diff (`web/src/changes-pane.tsx`, `web/src/changes.tsx`) | `diff` | none | yes |
| Open a port in the sandbox (`web/src/ws-transport.ts`) | `tunnel` | `dine open WS [PORT]` | no |
| Preview on the LAN (`web/src/dine.ts`) | `lan_preview` | none (`dine open` forwards to this computer instead) | yes |
| Preview grant for this browser's key (`web/src/dine.ts`) | `grant_preview` | none | yes |
| Recover a failed sandbox (`web/src/recovery-view.tsx`) | `recover` | none | yes |
| Download the sandbox's files (`web/src/recovery-view.tsx`) | `files_archive` | none | yes |
| Failure log (`web/src/recovery-view.tsx`) | `failure_log` | `dine logs WS` | no |
| Checkpoints list (`web/src/recovery-view.tsx`) | `checkpoints` | none | yes |
| Restore a checkpoint (`web/src/recovery-view.tsx`) | `restore_checkpoint` | none | yes |
| Resume on my computer: download a project's work and Claude Code session as a script (`web/src/resume-view.tsx`) | `work_pack` | `dine pull WS [PROJECT]` | no |

## Fleet, machines, devices, people, relay, updates

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Fleet machines and devices (`web/src/dine.ts`, `web/src/profile-page.tsx`) | `fleet` | `dine fleet` | no |
| Remove a device or machine (`web/src/dine.ts`, `web/src/profile-page.tsx`) | `revoke` | `dine revoke ID` | no |
| Rename a machine (`web/src/settings-page.tsx`) | `rename_machine` | `dine machine rename MACHINE NAME` | no |
| Machine settings (`web/src/machine-settings-view.tsx`, `agent-fields.tsx`, `db-cred.tsx`, `workflows.tsx`) | `machine_settings_get` | `dine machine show` | no |
| Save machine settings (`web/src/machine-settings-view.tsx`) | `machine_settings_set` | `dine machine set --pi-models --pi-default-model --lan-hosts --network` | partial: no flag for memory grow limit (`memory_grow_max_mib`) or stall minutes (`stall_minutes`) |
| Control plane status (`web/src/settings-page.tsx`) | `control_plane_status` | `dine machine check` | no |
| Import conflicts list (`web/src/settings-page.tsx`) | `conflict_list` | none | yes |
| Dismiss a conflict (`web/src/settings-page.tsx`) | `conflict_dismiss` | none | yes |
| Update status, polled (`web/src/machine-settings-view.tsx`) | `update_status` | `dine update` / `--status` | no |
| Pause or resume updates (`web/src/machine-settings-view.tsx`) | `update_pause` | `dine update --pause` / `--resume` | no |
| Check for an update now (`web/src/machine-settings-view.tsx`) | `update_now` | `dine update --now` | no |

The app sends no relay or device-admission ops (`set_relay`, `add_client`, `create_invite`, `join`); those are CLI only.

## Notifications and notices

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Bell: inbox (`web/src/bell.tsx`) | `inbox` | none | yes |
| Mark read (`web/src/bell.tsx`) | `inbox_read` | none | yes |
| Notification settings (`web/src/notifications.tsx`) | `notify_get` | `dine mail show` | no |
| Save who gets email and push (`web/src/notifications.tsx`) | `notify_set` | none | yes |
| Set or clear the mail server (`web/src/notifications.tsx`) | `smtp_set` | `dine mail set HOST --from ...` / `dine mail off` | no |
| Send a test mail (`web/src/notifications.tsx`) | `smtp_test` | `dine mail test` | no |
| Push key for this browser (`web/src/dine.ts`) | `push_key` | none (browser only) | yes |
| Subscribe this browser to push (`web/src/dine.ts`) | `push_subscribe` | none (browser only) | yes |

## GitHub views

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Repository picker (`web/src/repos.ts`, `web/src/agent-fields.tsx`, `web/src/command-bar.tsx`) | `github_repos` | none | yes |
| GitHub feed page (`web/src/github-store.ts`) | `github_feed` | none | yes |
| A pull request, marked seen (`web/src/github-store.ts`) | `github_pull` | none | yes |

## Voice

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Voice settings and state (`web/src/voice-button.tsx`, `voice-connector.tsx`, `voice-picker.tsx`) | `voice_get` | none | yes |
| Save or turn off speech settings (`web/src/voice-connector.tsx` via `web/src/voice-settings-view.ts`) | `voice_set` | none | yes |
| Pick a voice (`web/src/voice-picker.tsx`) | `voice_prefs_set` | none | yes |
| List voices (`web/src/voice-picker.tsx`) | `voice_voices` | none | yes |
| Preview a voice (`web/src/voice-picker.tsx`) | `voice_preview` | none | yes |
| Check speech engines (`web/src/voice-connector.tsx`) | `voice_check` | none | yes |
| Talk to an agent: audio stream (`web/src/ws-transport.ts`) | `voice_stream` | none | yes |
| Read the agent's last reply aloud (`web/src/voice-button.tsx`) | `agent_answer` | none | yes |

## Calls

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Calls list (`web/src/calls-store.ts`) | `call_list` | none (guest `dine call` inside a sandbox only) | yes |
| Approve or refuse a call (`web/src/calls-store.ts`) | `call_decide` | none | yes |
| Hang up (`web/src/calls-store.ts`) | `call_hang_up` | none | yes |
| Call limits (`web/src/calls-store.ts`) | `call_limits_set` | none | yes |
| Connect the calling provider's key (`web/src/calls-store.ts`) | `call_connect` | none | yes |
| Disconnect it (`web/src/calls-store.ts`) | `call_disconnect` | none | yes |

## Usage

| App action | Request op | CLI command | Gap? |
|---|---|---|---|
| Usage figures, sent on the live stream (`web/src/ws-transport.ts`, `watch` with `usage: true`) | `watch` (counted above) | none (`dine ls` shows machine memory only) | yes |
| A sandbox's last 15 minutes of CPU and memory (`web/src/vitals-view.tsx`) | `vitals` | `dine vitals WS [--range 1h\|24h\|7d\|30d\|all]` (and `dine ls --range` for each sandbox's peak and average) | no |

## Totals

- Ops the app sends: 126.
- A host CLI command sends it: 74 (68 fully, 6 partially: `new`, `agent_def_save`, `agent_def_start`, `schedule_save`, `machine_settings_set`, `profile_update`).
- No host CLI command: 52.

## Gaps by likely use

Closed by this work, besides 2 and 3 below: `--json` on every command that lists or shows; starting an agent with credentials from the CLI on a worker (`dine device key`, then `dine new --cred`), and every row through `dine api`.

1. `new` options: `--model`, `--instructions`, `--memory`, a git branch per repo, attached files, and a machine choice (`--machine`; today every CLI command only reaches the local dined).
2. Closed: `dine screen AGENT` reads a screen without attaching.
3. Closed: `dine api '{"op":"watch","usage":true}'` follows sandboxes, agents and usage live.
4. `remove_agent`: delete one agent and keep its sandbox (`dine kill` only stops it).
5. `changes` and `diff`: see what an agent changed and what is unpushed.
6. `file_place`: send files into a running sandbox, and into `agents start` and schedules (`dine new --file` is done).
7. `schedule_save` editing: change an existing schedule; files, sharing, `lend_credentials` on schedules.
8. `agent_def_save` sharing, `lend_credentials`, `auto_nudge`; `agent_def_start` files.
9. Connectors by OAuth: `connect_begin`/`connect_finish`, `github_app_begin`/`github_installed`, `aws_connect_begin`/`aws_connect_status`, `connector_client_rename`.
10. `cred_check`: test a credential.
11. Recovery: `recover`, `checkpoints`, `restore_checkpoint`, `files_archive`.
12. Notifications: `inbox`, `inbox_read`, `notify_set`.
13. Artifacts on the host: `artifact_list`, `artifact_get`, `artifact_read`, `artifact_delete`.
14. Sharing and people: `profile_update` changes `share`, `unshare`, `set_user`, `remove_user`, `set_identity`, `remove_identity`; `me`.
15. GitHub views: `github_repos`, `github_feed`, `github_pull`.
16. Calls: `call_list`, `call_decide`, `call_hang_up`, `call_limits_set`, `call_connect`, `call_disconnect`.
17. Machine settings: `memory_grow_max_mib`, `stall_minutes` flags on `dine machine set`; `conflict_list`, `conflict_dismiss`.
18. Previews: `lan_preview`, `grant_preview`.
19. Command bar: `propose`.
20. Voice: `voice_get`, `voice_set`, `voice_prefs_set`, `voice_voices`, `voice_preview`, `voice_check`, `voice_stream`, `agent_answer`.
21. Browser only, little CLI value: `avatar`, `user_avatar`, `push_key`, `push_subscribe`, `profile_update` changes `set_terminal`, `set_github`.
