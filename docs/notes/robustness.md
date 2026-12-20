# Robustness: the chaos suite

Every failure seen in production becomes a scenario that injects the fault and then checks what a user must be able to count on. A regression in resilience fails CI before anyone meets it.

## A restart never disturbs a running agent

A dine deploy restarts dined, and a deploy can come several times an hour. Whatever dined does on the way down and up, every agent running in a sandbox goes on as if nothing happened. This is the rule every change to dined, dine-guest and the deploy path is held to:

| Invariant | How it is enforced |
|---|---|
| **Same program** | Each agent's program keeps its pid across any number of restarts (graceful, SIGKILL, mid-request, during the socket handover). `dine ls` and the API list the pid (`AgentInfo.pid`, from the watchdog's health check), so a relaunch shows as a new pid. Checked after every restart of `crates/dine/tests/restart_invariants.rs`, and by the deploy gate on each machine. |
| **Same status** | An agent reads after a restart what its session reported before it: nothing is marked exited, lost, stalled or "needs you" by a restart. |
| **Exited only with an exit code** | An agent is shown exited only when its session reported the program's exit code. A crash, and the automatic restart limit (3 in 30 minutes), counts only those exits (`on_agent_exit`, `daemon/recover.rs`). |
| **Unknown is not a crash** | When dined cannot see an agent's program (the sandbox does not answer, msb fails or times out, the VM's state cannot be read, or the program runs on without its terminal session's server), the agent reads "unknown, checking" (`AgentInfo.unseen_since`, Checking in the app), keeps its last status, is never killed, ended or started again, and counts no crash. The watchdog looks again every pass and the status monitor re-attaches every second; the first status the session sends clears it. |
| **Gone is resumed, not crashed** | Only when the guest itself answers that nothing of a session is left (no server, no process carrying its `DINE_SESSION`), on two watchdog passes in a row, is the agent started again on its conversation and told. That is no exit: it is never shown exited (no more "exited (code -1)") and counts toward no restart limit. |
| **Terminals re-attach** | A terminal attached across a restart re-attaches to the same session and sees all of its output; requests made while dined is down wait in systemd's socket (docs/deploy.md). |
| **Credentials keep working** | A sandbox's credential services and model API calls keep answering through a restart, on a worker whose control plane answers late or not at all: the swap of a credential's placeholder runs in the VM's own msb process with the values it booted with, and dined never re-applies secrets it has not loaded (`crates/dine/tests/restart_model_calls.rs`, `restart_invariants.rs`). |
| **No deploy without proof** | Each machine updates alone. Before its restart the deploy gate records every agent's sandbox state, status, pid and terminal attach, and compares them after; any difference puts the previous binary back, marks the build bad for the whole fleet (no other machine installs it), and tells the owner (docs/deploy.md). |

`crates/dine/tests/restart_invariants.rs` runs four agents (working mid-turn, idle, needs input, and one with a cloud account behind its service ports) through these, checking every invariant above after each restart:

| Scenario | Faults |
|---|---|
| Twenty restarts of every kind | 20 restarts in a row cycling SIGTERM, SIGKILL, SIGKILL with every terminal attached and a new sandbox mid-clone, and SIGTERM with a list and an attach made while dined is down (answered by the next dined) |
| The disk full for a minute | dined's data directory unwritable for about 60 s across a SIGTERM, a SIGKILL and a handover restart, then room again and one more kill |
| The control plane unreachable | a worker restarted (SIGTERM, SIGKILL) while its control plane cannot be reached |
| A slow control plane | the control plane frozen (SIGSTOP) through two worker restarts |

`crates/dine/tests/restart_model_calls.rs` sends a working agent's model calls every 20 ms through 16 restarts while the control plane is down, then frozen. CI runs both with every `cargo test`, and `publish` (which makes the build self-update installs) needs that job, so no build reaches a machine unless they pass.

What the guest says decides, never the absence of an answer: `session_seen` (`daemon/lifecycle.rs`) asks the guest for a session and gets `alive`, `orphaned` or `gone`; anything else (an error, a timeout, garbled output) is unknown. The same answer decides whether a sandbox's start launches an agent, so a restart never starts a second harness on a conversation whose first one still runs.

## The invariants

Each scenario checks, after its fault, the ones that apply (`crates/dine/tests/common/chaos.rs`):

| Invariant | What is checked |
|---|---|
| **Files intact** | The agent's uncommitted work in its project is byte for byte what it was. |
| **Conversation intact** | The harness's session file (`~/.claude/projects/.../*.jsonl`) is byte for byte what it was. |
| **Agents keep running** | An agent the fault should not touch is never launched again, never interrupted, and its session stays alive. On real VMs: the same shell process answers and its background work kept counting. |
| **Agent resumes** | An agent the fault stopped is launched again on its own conversation (`--resume`), once, with nobody pressing anything, and shown cut short for its owner to ask it to continue; dine types nothing into it. |
| **Status truthful** | Within seconds, dined reports the sandbox Running only when its VM runs, the agent's status equals what its session reports (working, idle, needs input), no stale note, and a failure message never says nothing. |
| **No 403** | Every secret rule the VM runs with lets its placeholder through to any host (`passthrough=*`), and the VM holds exactly the credentials its record grants, no revoked one. |
| **Model calls never fail across a restart** | A working agent's model calls, every 20 ms through 16 dined restarts in a row (SIGTERM and SIGKILL) on a worker whose control plane is down, then frozen, then back, all reach a stand-in model API with the real token; msb is never given a secret value and the VM is never restarted (`crates/dine/tests/restart_model_calls.rs`). |

A credential's value never appears in dined's log in any scenario.

## Scenarios

### CI set (no KVM): `crates/dine/tests/chaos.rs`

A real dined against the stand-in `msb` (`crates/dine/tests/fake-msb.sh`), whose VMs are directories that outlive dined as microVMs do. The stand-in can hold a clone, `modify`, `start` or `stop` mid-way so dined can be killed right there, and its snapshots copy the disk so a rebuilt VM keeps its files.

| Scenario | Fault | Production failure it guards |
|---|---|---|
| dined killed again and again mid-turn | kill -9 of dined five times while the agent works | dined OOM/restart/deploy killed every sandbox (c786751) |
| dined deployed mid-turn | SIGTERM and restart three times while the agent works | the same, through a deploy |
| dined OOM-killed | SIGKILL, dined down for a while, the agent ends its turn alone, then dined is back | the same |
| dined killed while cloning a new sandbox | kill -9 during the new sandbox's `git clone` | a sandbox created during a dined restart failed and lost its repos (24a2b53) |
| dined killed while giving a new sandbox its secrets | kill -9 during `msb modify --secret ... --restart` | the same |
| harness OOM-killed while dined is down | dined killed, the harness exits 137, dined comes back | agents interrupted mid-turn sat idle (ce208a5) |
| sandbox out of memory while dined is down | dined killed, msb shows the VM crashed, dined comes back | an agent stalled for hours after an OOM kill showing "working" |
| dined killed while it brings a crashed sandbox back | the VM crashes; dined is killed during the `msb start` that recovers it | the same |
| a stopped sandbox starts after dined restarts | stop, kill -9, start; then a start that fails printing nothing | restarting a stopped sandbox failed with an empty error (3d9379f) |
| secret rules rotate while dined is down | the VM runs with rules that refuse placeholders (403) and its agent waits for input; dined restarts | old sandboxes kept old secret rules (ec9f22d, 3abb8d6) |
| credential revoked, dined killed mid-apply, granted again | revoke the running sandbox's credential, kill -9 while the VM is stopping to apply it, grant it again | a placeholder blocked every model request (24aa93d); a revoke must reach the VM |
| network rule changed, dined killed mid-apply | block a host, kill -9 while the VM is stopping to apply it | the same path for any setting |
| the host's disk fills up | dined's checkpoint store and workspace records cannot be written while a turn ends, then room again and a dined restart | (new) |
| many agents at once near the memory cap | eight `dine new` at once on a host that can back three, then kill -9 | memory overcommit OOM-killed sandboxes (c786751) |
| a deploy to a dead host | one host's ssh connection answers nothing, ever (`scripts/deploy.test.sh`) | deploys hung on a dead SSH connection |

### Real-VM set: `crates/dine/tests/e2e_chaos.rs`

A dined with a throwaway state directory against real microVMs, on a machine with KVM. The agent is a shell that runs a background counter, so "keeps running" means the same processes went on.

| Scenario | Fault |
|---|---|
| dined killed again and again mid-work | kill -9 three times; the counter must keep counting while dined is down |
| dined deployed mid-work | SIGTERM and restart twice |
| dined killed while a sandbox is created | kill -9 right after `dine new`, while the VM boots |
| a sandbox runs out of memory | a process in a 1 GB sandbox takes 3 GB; the guest's OOM killer must take it, not the agent |
| a sandbox fills its disk | the agent writes until its disk is full; dined restarts; the file is removed and writes work again |
| a stopped sandbox starts after dined restarts | stop, kill -9, start |
| many agents at once near the memory cap | five sandboxes asked for at once where three fit, then kill -9 |
| a memory spike in one sandbox among many | ten idle agents, two working, one attached; a process in one working sandbox allocates past its size; only that sandbox's scope is OOM-killed, dined, the relay and every other agent keep running, idle ones are paused first, and `dine new` is refused until PSI eases |

## Memory overcommit

Sandboxes are admitted by measured working set, not by their limits, so a machine runs more of them than fit at full size ([sandbox-units.md](sandbox-units.md#memory-overcommit), with the design and its sources). What keeps that safe, and what tests it:

| Safeguard | What it guarantees | Tested by |
|---|---|---|
| each sandbox's scope has `memory.max` (its size plus the VM's own) and `memory.high` just below | a sandbox that grows is throttled, then killed inside its own scope only | `units.rs` an OOM kill of one sandbox leaves the others and dined alone |
| sandbox processes get `oom_score_adj` 500; dined and the relay get `MemoryMin` and `ManagedOOMPreference=avoid` | when the whole machine runs out, the kernel and systemd-oomd take a VM, never dined or the relay | `units.rs` dined and the relay are protected and sandboxes are killed first |
| PSI and working sets give a level: tight, then high | a warning in `dine ls` and the app before anything is refused; idle sandboxes give their page cache back at once when tight | `units.rs` memory pressure warns then refuses; `pause.rs` tight memory takes idle sandboxes' cache back at once |
| under pressure no sandbox boots, and idle ones are paused one per sample, each checkpointed first | room is made without stopping work; a working agent, one waiting for input or one with a terminal attached is never paused | `pause.rs` memory near the cap pauses the least recently active idle sandbox, and the stress case |
| a sandbox that must come back waits out pressure | a crashed sandbox is started again once pressure eases, instead of being marked failed | the stress case |

The stress case, `pause.rs` `a_memory_spike_in_one_sandbox_takes_down_nothing_else`: seven sandboxes, one whose working agent's memory climbs to its limit while PSI reports thrashing, then whose VM the kernel kills; another working agent, one with a terminal attached, four idle. It checks, throughout, that dined answers and the other working and attached sandboxes run untouched (never paused, never rebooted); that all four idle ones are paused for memory, each checkpointed, their agents still idle; that `dine new` is refused under pressure; and that the killed sandbox comes back once it eases. It runs against stand-ins for msb and the cgroup tree; the same on real microVMs is the KVM row above, not run yet.

Found while building it:

- **Nothing was ever measured on a real host.** systemd nests `dine-sandboxes.slice` in `dine.slice`; dined looked for it beside its own unit, so every sandbox counted at its full limit and `dine new` was refused on one fleet machine with 50 GB unused. The tests' fake cgroup trees had the same wrong layout.
- **A dined restart reset every sandbox's warmup.** Each deploy counted every running sandbox at its full limit for ten minutes; the warmup now counts from the VM's boot, read from its scope's name.
- **A crash restart under pressure failed the sandbox for good.** It now waits, Restarting, until pressure eases.

## Running it

- **CI**: `chaos.rs` runs with every `cargo test`. `.github/workflows/chaos.yml` also runs the set three times over nightly and on demand (Actions, chaos, Run workflow): it builds the `it` test binary once (cached by its sources' hash), then runs each round on a runner of its own at once, as `scripts/chaos/run.sh` with `DINE_CHAOS_IT` naming that binary, which is the same as `scripts/chaos/run.sh --soak 3`. The rounds' report is in the run's summary and in the `chaos-report` artifact. `scripts/chaos/run.test.sh` tests run.sh with a stand-in binary.
- **Locally, no KVM**: `scripts/chaos/run.sh` (add `--soak N` to repeat).
- **On a fleet machine**: `scripts/chaos/run.sh MACHINE` with MACHINE an ssh destination (`dine@box`). It copies this tree to `/tmp/dine-chaos-*` there and runs `scripts/chaos/run.sh --here`, which needs `/dev/kvm`, `msb` and Rust on the machine. Every test runs its own dined under a throwaway `TMPDIR`; the machine's own dined and sandboxes are never touched. When the run ends, however it ends, every sandbox a test dined recorded is stopped and removed, and the run fails if one could not be. The report comes back as `chaos-report-MACHINE.jsonl`.
- `scripts/chaos/report.sh REPORT.jsonl [--markdown]` prints a report again.

A new production failure gets a scenario here: a `Scenario::new(name, fault)`, the fault, then the invariant checks.

## Bugs the suite found, fixed at the root

- **A setting changed while dined restarts never reached the VM.** Revoking a credential or blocking a host on a running sandbox marks the record and rebuilds the VM. If dined died after marking and before the VM stopped, the next dined found the VM running, adopted it and marked it Running: the record said the credential was revoked or the host blocked, while the VM still had the credential, or still reached the host, indefinitely for network rules and mounts (a revoked secret was only caught by the secret-rules check, after its quiet minute). Now a dined that adopts a running VM whose record has a setting waiting applies it at once, as asked (`adopt_running` in `daemon/lifecycle.rs`).
- **After a full disk, a project's work never reached the host again.** A checkpoint is taken in the guest, then copied to the host. When the copy failed (the host's disk full), the next turn with no new changes found the checkpoint already there and passed its commit id to `git bundle`, which needs a ref, so every later copy failed and the host kept the older checkpoint: a lost disk would have been rebuilt without that work. The checkpoint script now reports the newest checkpoint's ref with its commit (`checkpoint::Saved::Same`).
- **A deploy to a dead host hung until the CI job was killed, saying nothing.** `scripts/deploy.sh` now runs ssh with keepalives (a dead connection is noticed within a minute) and cuts off a host that takes longer than `DEPLOY_HOST_TIMEOUT` (default 240 s, under the job's 5 minutes), naming it.

- **dined could not start on a full disk.** It saved the fleet log at startup and exited on the error, so every restart on a full disk left the machine without dined until there was room, and with socket activation every request just waited. It now logs it and carries on; the log is saved with its next change (`daemon/mod.rs`).
- **An agent dined could not see was counted as crashed.** A session the watchdog could not reach (an older session server that drops the health probe, a failed exec) was marked exited with code -1, restarted as a crash, and after three marked "needs you" while its program kept running. See the invariants at the top of this page.
- **A stopped sandbox could become unstartable.** msb keeps each sandbox's secret rules in its config and, at every boot (`msb start`, a restarting `msb modify`), reads each rule's value from the variable dined gives it, refusing the boot when one is missing: "invalid config: secret DINE_SECRET_...: host environment variable ... is not set". A rule dined no longer makes (its credential revoked, renamed or connected under another variable since, or named so by an older dined) had no variable, so the sandbox never started again. And a credential removed while a sandbox was stopped (on the control plane, which refuses only while its own sandboxes hold one) made every start of a worker's sandbox ask for a credential that no longer existed. Now: dined starts with every stopped sandbox's saved rules brought up to date, through the same sync a start makes (`repair_rules` in `daemon/rules.rs`), so a rule that is gone is dropped and one renamed is made under its new name; a granted credential the vault no longer has is dropped from the sandbox's policy with a warning in dined's log (`drop_gone_grants` in `daemon/control.rs`); and msb is never asked to boot without a value for each saved rule, given an inert one for a rule dined has none for (`gone_secrets` in `sandbox.rs`). Tests: `tests/dangling_secrets.rs`.
- **A command in a stopped sandbox booted it.** msb boots a stopped or crashed sandbox to `exec` or `cp` into it. dined ran such commands whenever the app asked a stopped sandbox for its changes or a diff, or a monitor raced a VM that had just crashed. Each was a boot past admission and outside the sandbox's unit, and on a sandbox whose config held a secret rule dine no longer gives, it failed with "invalid config: secret ...: host environment variable ... is not set" on every request, which looked like the sandbox could never start. Now dined asks whether the VM runs before every command in it (`MsbCli::up` in `sandbox.rs`) and refuses ("not running: start it first") when it does not; only dined's own start, restore and restart boot a VM. Test: `a_stopped_sandbox_is_never_booted_by_a_command_run_in_it`.
- **An agent idle in its harness's sense was taken as idle.** Moving an agent onto a new dine-guest ended its session when its turn had ended, which also ended what it had left running in the background (an AMI build, EC2 tests, shell watchers). Now nothing ends a running agent's session, or stops its sandbox's VM, while its session runs anything besides its program and its MCP servers, or while a terminal is attached to it: a pause (asked, idle or for memory), a stalled agent's restart and a resize that needs a restart all wait or refuse, naming the work (`work_running` in `daemon/busy.rs`; `busy` in `dine-guest health`). Tests: `background_work_left_by_an_idle_agent_keeps_its_sandbox_from_pausing`, `a_session_with_background_work_is_busy_and_one_with_only_its_mcp_servers_is_not`.

## Found, not fixed here (for the areas that own them)

- **A web app link that goes silent is not noticed for 30 s, or ever.** The browser's iroh endpoint (`crates/dine-web/src/lib.rs`) keeps QUIC's default 30 s idle timeout, while the native client uses 10 s (`net.rs`, `DEAD_AFTER`), so a dropped relay path shows stale agents as online for up to 30 s before the reconnect logic (`web/src/link-state.ts`) starts. A proxied WebSocket (`web/src/ws-transport.ts`) has no idle timeout at all, and dined's watch (`api.rs`, `watch`) sends nothing while nothing changes, so a WebSocket that a proxy or NAT drops without closing shows the machine online, frozen, until the page is reloaded. Fix: a heartbeat event on the watch every 5 s and a client that treats 15 s of silence as a drop; the same 10 s idle timeout in the browser's endpoint. Not covered by the suite: it needs the wasm client built and a browser.
- **An agent hung inside a turn shows "working" for as long as it hangs.** Every crash the suite injects (harness killed, VM killed, either while dined is down) is now recovered. A harness that stays alive but stops making progress (a child the OOM killer took, a model call that never returns) is not a crash: nothing exits, so nothing restarts it. That is stall detection (area A); a scenario for it belongs here once it lands: a session that reports working and prints nothing for longer than the stall limit must be flagged and recovered.
- **Network drops between app, relay and machine on a real fleet** need root on the machine (to drop packets) and are not in the real-VM set; the stand-in set covers what dined does when a link ends.

## Report

**CI set**, 2026-11-25, `scripts/chaos/run.sh --soak 3` in a 4-CPU, 4 GB sandbox: 45 of 45 scenario runs passed over three rounds. The last round:

| Result | Scenario | Fault injected | Invariants checked | Time |
|---|---|---|---|---|
| PASS | network rule changed, dined killed mid-apply | block a host for a running sandbox, kill -9 of dined while the VM is being stopped to apply it | status truthful, files intact, conversation intact, no 403 | 1 s |
| PASS | credential revoked, dined killed mid-apply, granted again | revoke a running sandbox's credential, kill -9 of dined while the VM is being stopped to apply it, then grant it again | no 403, files intact, conversation intact, status truthful | 2 s |
| PASS | a stopped sandbox starts after dined restarts | stop, kill -9 of dined, start; then a start that fails printing nothing | agent resumes, files intact, conversation intact, status truthful, no 403 | 1 s |
| PASS | dined killed again and again mid-turn | kill -9 of dined five times while the agent works (an OOM kill or crash loop of dined) | files intact, conversation intact, agents keep running, status truthful, no 403 | 5 s |
| PASS | dined deployed mid-turn | SIGTERM and restart of dined (a deploy) three times while the agent works | files intact, conversation intact, agents keep running, status truthful, no 403 | 6 s |
| PASS | dined killed while cloning a new sandbox | kill -9 of dined during a new sandbox's git clone | status truthful, files intact, conversation intact, agents keep running, no 403 | 1 s |
| PASS | dined killed while giving a new sandbox its secrets | kill -9 of dined during a new sandbox's msb modify (secrets and restart) | status truthful, files intact, conversation intact, agents keep running, no 403 | 1 s |
| PASS | dined OOM-killed | SIGKILL of dined as the OOM killer sends it, with no restart for a while, then systemd starts it | files intact, conversation intact, agents keep running, status truthful, no 403 | 5 s |
| PASS | dined killed while it brings a crashed sandbox back | the VM crashes, and dined is killed during the msb start that brings it back | agent resumes, files intact, conversation intact, status truthful, no 403 | 4 s |
| PASS | many agents at once near the memory cap | eight sandboxes asked for at once on a host that can back three, then kill -9 of dined | status truthful, files intact, conversation intact, agents keep running, no 403 | 3 s |
| PASS | secret rules rotate while dined is down | the VM runs with old rules that refuse placeholders (403) and its agent waits for input; dined restarts | agent resumes, files intact, conversation intact, status truthful, no 403 | 2 s |
| PASS | harness OOM-killed while dined is down | dined killed, then the agent's harness exits 137 before dined is back | agent resumes, files intact, conversation intact, status truthful, no 403 | 1 s |
| PASS | sandbox out of memory while dined is down | dined killed, then the VM is OOM-killed (msb shows it crashed) before dined is back | agent resumes, files intact, conversation intact, status truthful, no 403 | 1 s |
| PASS | the host's disk fills up | dined's checkpoint store and workspace records cannot be written while an agent ends a turn | agents keep running, files intact, conversation intact, status truthful, no 403 | 8 s |
| PASS | a deploy to a dead host | one host's ssh connection answers nothing, ever | status truthful | 3 s |

15 passed, 0 failed, 0 skipped of 15 scenarios

Before the fixes above, "network rule changed, dined killed mid-apply", "credential revoked, dined killed mid-apply, granted again" and "the host's disk fills up" failed, and `scripts/deploy.test.sh` hung on the dead host.

**Real-VM set: not run yet.** It was written to be run on a fleet machine with `scripts/chaos/run.sh <its ssh destination>`, but the run that produced this report was an agent inside a sandbox on that machine: no `/dev/kvm`, no `msb`, and no ssh access to its host, so neither `--here` nor the remote form could start. `cargo test -p dine --test it -- --ignored e2e_chaos::` compiles and lists its 7 scenarios. Run it from a machine with ssh access to that machine and paste its report here.
