# Fresh-machine end-to-end suite

`scripts/e2e-fresh/run.sh` installs dine with the real installer on a machine that has never had it (no config, no credentials, nobody's accounts) and runs every feature as a named step. It prints a table of pass, fail and skip at the end (also in the GitHub run's summary). A step that needs a real third-party account is skipped, naming the variable to set; it never fails for want of one.

CI runs it on fresh GitHub-hosted `ubuntu-24.04` runners (`.github/workflows/e2e-fresh.yml`), weekly and on demand (Actions > e2e-fresh > Run workflow; the `only` field takes step names). The release files are made once, from the dine and dine-guest ci built for the commit (built with the release profile when no passed ci run keeps them). The sandbox base image is built once by the suite's own `install` and `setup` steps on a fresh runner, and msb's store as they leave it (`~/.microsandbox`, packed with its holes) is kept in the Actions cache, and as a 30-day artifact for when the cache has evicted it, under the hash of its recipe's sources (a later run takes only an artifact that an `e2e-fresh` run on `main` kept, never one a fork's pull request uploaded under the same name, and unpacks nothing from it but `~/.microsandbox`); dine's `it` test binary is built once too. The steps run in shards at once (`scripts/e2e-fresh/shards`), each on a runner of its own that installs dine itself; a shard with `setup` restores that store before it installs dine, so `dine setup` finds the base image, and the source steps run the prebuilt test binary (`E2E_IT`). Steps that leave state for others share a shard, and `scripts/e2e-fresh/shards.py` fails the run when a step is in no shard or in one without a step it needs. Each shard's step logs are in the run's `e2e-fresh-logs-SHARD` artifact.

To run it by hand, only on a throwaway Linux machine with KVM and systemd (it installs into your home and starts dined as your user service):

```
scripts/package.sh                      # or build, then scripts/package.sh --prebuilt
E2E_FRESH_MACHINE=1 scripts/e2e-fresh/run.sh --dist dist
E2E_FRESH_MACHINE=1 E2E_ONLY=install,setup,agent_shell scripts/e2e-fresh/run.sh --dist dist
```

`scripts/e2e-fresh/runner.test.sh` tests the step runner and the shard check, and needs nothing.

## Features

"Installed" steps drive the `dine` and dined the installer set up. "Source" steps run this checkout's own e2e tests (`crates/dine/tests`), which start their own dined from the same commit; they need a Rust toolchain, or `E2E_IT` naming the `it` test binary already built (with `DINE_TEST_GUEST_BIN`).

| Feature | Step | Runs against | Unattended in CI | Real account needed to run instead of skip (variable; CI secret) |
| --- | --- | --- | --- | --- |
| Install with the real installer, dined as a systemd user service | `install` | installed | yes | none |
| Sandbox base image | `setup` | installed | yes | none |
| Fresh state: no credentials, one machine, no devices, n0's public relays | `fresh_state` | installed | yes | none |
| Device admit and revoke (`dine device add`) | `device_admit` | installed | yes | none |
| First sign-in: an admitted device attaches over n0's relays, cut off when removed | `signin_relay` | source (`e2e_signin`) | yes | none |
| New agent (plain shell), send, attach, screen | `agent_shell` | installed | yes | none |
| Claude Code | `harness_claude` | installed | starts and shows its first screen; skipped after that | `ANTHROPIC_API_KEY`; `DINE_E2E_ANTHROPIC_API_KEY` |
| Codex | `harness_codex` | installed | same | `OPENAI_API_KEY`; `DINE_E2E_OPENAI_API_KEY` |
| Gemini CLI (installed on demand in the sandbox) | `harness_gemini` | installed | same | `GEMINI_API_KEY`; `DINE_E2E_GEMINI_API_KEY` |
| opencode (on demand) | `harness_opencode` | installed | same | `ANTHROPIC_API_KEY`; `DINE_E2E_ANTHROPIC_API_KEY` |
| Pi | `harness_pi` | installed | same | `ANTHROPIC_API_KEY`; `DINE_E2E_ANTHROPIC_API_KEY` |
| Google Antigravity (on demand) | `harness_antigravity` | installed | same | `GEMINI_API_KEY`; `DINE_E2E_GEMINI_API_KEY` |
| Credentials and the placeholder swap: the sandbox holds only `$MSB_...`, a fake upstream run on the machine receives the real value, another host never does, and the value is in no process's environment or command line, nor in any file the VM wrote outside its image's `/usr` and `/opt` | `cred_swap` | installed | yes (needs passwordless sudo, which GitHub runners have) | none |
| Connectors: an OAuth client stored and listed without its secret | `connectors` | installed | yes | none |
| Connect with nothing set up: GitHub gives its app manifest and reaches GitHub's sign-in; Google Cloud and AWS say what they still need, never a command | `connect_zero_config` | installed | yes | none |
| GitHub connector: account looked up, `gh` in a sandbox works through the placeholder | `connector_github` | installed | no, skipped | `DINE_E2E_GITHUB_TOKEN` (a token that can read public repos); same secret |
| Workflows: saved, started, removed | `workflows` | installed | yes | none |
| Schedules: added, run now in a new sandbox, result listed, deleted | `schedules` | installed | yes | none |
| Pause, resume, stop, start (files kept), rm | `pause_resume_rm` | installed | yes | none |
| Network audit (`DINE_NET_AUDIT=1`): a fresh sandbox clones from github.com, a sandbox's HTTPS, DNS and UDP are in `dine audit net`, ping and DNS to 8.8.8.8 do not leave, `dine audit verify` passes, and HTTPS timing with and without the audit is printed | `net_audit` | installed | yes | none |
| Resource admission: memory shown, a resize past the machine's memory refused | `admission` | installed | yes | none |
| Guest rollout: a new dine-guest reaches a running sandbox when dined restarts, no agent disturbed | `guest_rollout` | installed | yes | none |
| Update by re-running the installer: no agent disturbed; `dine update` status | `reinstall` | installed | yes | none |
| Multi-machine fleet: a second dined joins by invite, both list both, a rename reaches the other | `fleet_join` | installed (two dined on one machine) | yes | none |
| Relay: n0's public relays by default | `relay_public` | installed | yes | none |
| Relay: self-hosted iroh-relay admits only fleet members, `dine relay set` moves the fleet | `relay_self_hosted` | source (`scripts/e2e-relay.sh`) | yes | none |
| Sharing between people behind the sign-in proxy | `sharing` | source (`people`, stand-in msb) | yes | none |
| Voice through local speech servers | `voice` | source (`voice_live`) | no, skipped | `DINE_TEST_STT_URL`, `DINE_TEST_TTS_URL`, `DINE_TEST_WAV` (servers from `scripts/speech/install.sh`); not wired in CI |

Not covered here: phone calls (`dine call`, a Vapi account), email notifications (a mail server), cloud accounts (AWS, GCP, Azure), Kubernetes and databases. Their own tests use stand-in services (`cargo test`).

## Limits

- `admission` checks the resize refusal only. Refusing a new sandbox depends on measured working sets, so it is left to `crates/dine/tests/admission.rs`.
- `fleet_join` runs both machines on one runner. Two dined with separate state talk through iroh exactly as two machines do, but the network between them is loopback.
- `reinstall` re-runs the same version. A self-update to a newer signed build needs a release signing key and is not run.
