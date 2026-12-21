# Grants never vanish

Status: built (see [Slices](#slices)); reviewed (see [Security review](#security-review)). This note records the decisions.

## The failure

A sandbox holds credentials because a person gave them to it (a grant). Until now `dined` also decided, at every start, every worker's first fleet sync and every change to the list of people, whether each grant *should* exist, and removed the ones it judged to be "another person's" (`revoke_foreign`, called from `reconcile`, `profile_reached` and the profile task). The rules it judged by changed several times (credentials scoped to a person; devices acting for the fleet's one owner person; a worker not judging before it knows the people). Any build that judged differently, including an older build started after a rollback, silently removed real grants. On London on 2026-12-20 an older build removed 9 of the owner's own grants from 7 sandboxes, and the agents showed "Not logged in". The same happened on 2026-12-05.

A second silent remover did the same thing for a different reason: `drop_gone_grants` removed from a sandbox any granted credential the vault did not list at that moment.

The flaw is the design, not one rule: a grant is a person's explicit decision, and `dined` re-derived it from rules and acted on the guess destructively and without telling anyone.

## The rules

1. **A grant is durable state.** Only two things remove it: an explicit revoke (`update_policy` with `revoke`, from the app, the CLI or the API, by someone allowed to change that sandbox) and removing the sandbox. Nothing else: not a start, a reconcile, an update, a rollback, a fleet sync, a change to the list of people, a missing vault entry, or any rule. The take-back path is deleted, not made smarter.
2. **Who may hold what is checked when the grant is made** (`may_lend`, `lendable`, the grant ledger's proof checks). When `dined` later believes a grant is wrong, it sends a notice to the fleet's owners (inbox, push and email as each chose), naming the sandbox and the credential, and leaves the grant alone. Each such notice is sent once per sandbox, credential and reason (`Workspace::grant_notices`).
3. **No check at use takes a value away.** A value is not put into a sandbox only when it cannot be had (deleted, or not yet on a control plane just taken over); the grant stays and comes back to life with the value, and the owners are told once. A use-time refusal by ownership rules was considered and left out: the checks at grant time (`may_lend`, `lendable`, and on a worker the control plane's ledger, which hands a worker only the values its sandboxes were granted with a proof) already stop another person's sandbox from getting a credential, and a use-time rule would be one more place where a changed rule logs agents out. A person taken off the list keeps no way in (they cannot sign in, so they reach no sandbox); their credentials become nobody's, which the owner can see and delete but nobody can lend.
4. **Each grant records who made it and as whom** (`Workspace::granted`): the person whose rights were checked (or none: the machine's owner at the machine, a device acting for no person), how (app, device key, CLI at the machine, schedule, delegation, start), and when. Ownership is read from that record, never re-derived. Grants made before records existed are stamped once by a versioned migration as "made before dine recorded who grants", and kept.
5. **State has a version.** `<data>/state-version` says which state layout this data directory holds (`crate::state_version::CURRENT`; absent means 0, from before versions). `dined` checks it before it reads or writes anything else; one that finds a version newer than its own refuses to start, with an error naming both versions, and changes nothing. Each build says what it is and which layout it reads (`dine build-info`, JSON). One rule decides installs (`state_version::may_replace`, behind `dine install-check`): a build that reads only an older layout than the data holds is never installed, forced or not; a build older than the installed one (by version, or by serial on the same channel) only with `DINE_ALLOW_DOWNGRADE=1`, and then it says so. `install.sh` and the deploy receiver ask the new binary that question before they move the link. Self-update installs only a later serial than the running build, and never replaces a build with no serial (built from a shallow checkout; `scripts/build.sh` gives every other source build its commit and serial from git), since it cannot tell whether a release is older code; when a new build fails its health check, it puts the previous build back only if that build reads the data's layout (`state_version::may_run`); otherwise the new build stays and runs, and the outcome says why. The deploy receiver does the same. A downgrade is never silent. A build from before this change has no `build-info` and counts as reading layout 0, so once a machine runs a build with versions, nothing puts the old take-back builds back on it. Layout 3 is bound data: a new build writes no row tags until it binds the control plane's rows (`Db::bind`, once it outlived its health check), and only then records 3. Until then the build before may be put back and rewrite rows freely; from then on no build from before binding runs on it, since it would rewrite rows without their tags and they would no longer open. Rows an older build did rewrite after they were tagged open again only through the owner's `dine state retag` on the control plane, which lists them first.
6. **A change to stored grants is a migration**: numbered, run once when the state version moves past it, logged, tested, and announced to the owners. Never a check that runs at every start.

## What this costs

The take-back existed for two real cases. Both are now handled without touching a grant:

- **A person is taken off the list.** They can no longer sign in, so they reach none of their sandboxes. Their sandboxes kept their own credentials before this change too. Another person's sandbox holding theirs is told to the owners, who revoke it or delete the credential.
- **A second owner joins, so devices act for neither** (`f74ead3`). A sandbox no one person started that alice lent her own credential to keeps it: alice decided that, and it is recorded as hers. The owners get a notice naming the sandbox and credential, and either of them can revoke it. Before, it was taken back silently.

## Audit: other state the owner set that dined rewrote on its own

Found by reading every path that runs at start, on reconcile, on a fleet sync and on an update:

| What | Where | Before | Now |
| --- | --- | --- | --- |
| Grants judged "another person's" | `lifecycle::reconcile` / `revoke_foreign` | revoked on every start | removed; notice only |
| Same, on a worker's first sync | `profile::profile_reached` | revoked | removed; notice only |
| Same, on any change to the people | profile task `take_back_foreign` | revoked | removed; notice only |
| Grants the vault did not list | `control::drop_gone_grants` | revoked at every hold (also right after a control plane handover, before its import finished) | kept; the sandbox starts without the value; notice; it returns when the value does |
| Chrome profiles a sandbox was given that the control plane did not hand over | `chrome::chrome_load` | dropped from the sandbox at start, the later profiles moving up a slot | kept; that slot starts empty and signed out, nothing is handed back for it at stop (so an empty profile never overwrites the real one), notice |
| A worker's credentials "not loaded yet" when one granted value is missing | `control::held_credentials` | the sandbox failed to start | it starts with the values it has |

Checked and left as they are, because they change only on an explicit request or touch only dined's own bookkeeping: resources (`resize`, `update_policy` resources), network and mounts (`PolicyChange` only), the delegate level (`set_delegate`), the network default (read once, when a sandbox is made), the start-time fix-ups in `daemon::run` (`since`, `fresh_vm`), the secret-rule repair (`rules::repair_rules` regenerates msb's rules from the policy, never the policy), the proofs a worker hands on once the control plane recorded them, the grant ledger's `narrow`/`close` (they follow the worker's own policy, which now changes only by a revoke or removal), and the profile and schedules a worker adopts from the control plane (the control plane's copy is the fleet's; a worker keeps none of its own).

Not covered: version skew between machines. The state version guards one machine's data directory. A fleet whose machines run different builds still exchanges profiles, schedules and ledger requests; a newer field an older machine does not know is dropped when it rewrites that document. Self-update moves a fleet to one build within minutes, which keeps the window small, but nothing refuses it.

## Slices

Each is pushed to main on its own, tests first.

1. The take-back is gone; a grant believed wrong raises a notice and stays.
2. A grant whose credential the vault lacks is kept; the sandbox starts without it; notice.
3. State version; an older `dined` refuses newer state.
4. Grant records and the migration that stamps existing grants.
5. Downgrades are refused by self-update's rollback, the deploy receiver and the installer, unless forced.
6. Chrome profiles a sandbox was given follow the same rule (from the audit).
7. The independent security review and its fixes.

## Security review

An independent review (one agent, given the code and the threats, not these conclusions) checked: another person's sandbox getting the owner's credential, a grant surviving a revoke, and an older build acting on newer state. What it found and what was done:

| Finding | Introduced here? | Done |
| --- | --- | --- |
| A grant left without its credential could take a different credential added later under the same name: the control plane refused deleting a credential only while its own sandboxes held it, so a worker's sandbox kept a grant naming a deleted credential, and a new credential of that name reached it. | Yes (grants are no longer dropped) | The control plane refuses deleting a credential while any sandbox on any machine holds it (its grant ledger), naming each, as it already did for its own. Revoke first. Test: `dangling_secrets::a_credential_a_workers_sandbox_holds_is_not_deleted_until_revoked`. |
| Revoking a worker sandbox's last credential never reached the control plane: with nothing left to ask for, the worker asked nothing, so the ledger still listed the credential, AWS signing still answered for it, and a compromised worker could fetch it again. | No (before this change) | A worker tells the control plane when a sandbox that held values is left with none; the ledger narrows. Removal and this are told apart (`CpCredentials.removed`), so a revoke keeps the sandbox's Chrome profiles on the ledger. Covered by the same test (the delete succeeds only once the ledger forgot the grant). |
| A grant being checked (not yet saved) that the ledger refused raised a "could not get its value" notice and stored its key, hiding a later real loss; the Chrome profile notice key was never cleared. | Yes | Notices only for saved grants; both keys clear when the value or profile is back (`grant_well`). |
| A worker returned every value it last held, not only what the sandbox is granted now. | No | `held_credentials` returns only the granted ones. |
| Grants another person's by today's rules keep their values (a device-started sandbox lent alice's own keeps it after bob becomes a second owner, and bob can drive that sandbox). | By design | Kept: it was alice's explicit decision. The owners are told once, naming the sandbox, the credential and who granted it. |
| The install check reads the data directory from the installer's environment; with a different `DINE_HOME`/`XDG_DATA_HOME` than the unit it could read an empty directory. An older release's own `install.sh` has no check. `DINE_DEPLOY_INSTALL_CHECK` replaces the check in the deploy receiver. | Yes / not fixable / as other hooks | Left, and stated here. `install.sh` and dined run as the same user with the same environment the installer writes into the unit. The receiver's override is a test hook like `DINE_DEPLOY_GATE`; the forced command's environment is the host's, not the deployer's. |
| Running sandboxes are no longer restarted for new secret rules, so a release that narrows a secret's hosts reaches a running VM only at its next boot. | No: `e543ef5`, another change made the same day | Reported to the owner; not changed here. |
| A person's credential prefix is 32 bits of SHA-256 of their email; an invitee could search for an email that collides with another person's. | No | Reported to the owner; not changed here. |

Checked with no issue: grant-time checks are as strict as before (`require_held` on create and grant; `may_lend`, `lendable`, `lent` unchanged; a worker's values still need a ledger proof); records decide nothing; the migration only adds records; a revoke replaces the worker's held copies, narrows the ledger and rebuilds a running VM (and the pending rebuild survives a dined restart); Chrome profiles are bound to a random id and their owner, so they cannot rebind; self-update's rollback and the deploy receiver fail closed for a build without `build-info`.
