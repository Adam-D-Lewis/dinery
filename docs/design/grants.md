# Grants never vanish

Status: being built (see [Slices](#slices)). This note records the decisions.

## The failure

A sandbox holds credentials because a person gave them to it (a grant). Until now `dined` also decided, at every start, every worker's first fleet sync and every change to the list of people, whether each grant *should* exist, and removed the ones it judged to be "another person's" (`revoke_foreign`, called from `reconcile`, `profile_reached` and the profile task). The rules it judged by changed several times (credentials scoped to a person; devices acting for the fleet's one owner person; a worker not judging before it knows the people). Any build that judged differently, including an older build started after a rollback, silently removed real grants. On London on 2026-12-20 an older build removed 9 of the owner's own grants from 7 sandboxes, and the agents showed "Not logged in". The same happened on 2026-12-05.

A second silent remover did the same thing for a different reason: `drop_gone_grants` removed from a sandbox any granted credential the vault did not list at that moment.

The flaw is the design, not one rule: a grant is a person's explicit decision, and `dined` re-derived it from rules and acted on the guess destructively and without telling anyone.

## The rules

1. **A grant is durable state.** Only two things remove it: an explicit revoke (`update_policy` with `revoke`, from the app, the CLI or the API, by someone allowed to change that sandbox) and removing the sandbox. Nothing else: not a start, a reconcile, an update, a rollback, a fleet sync, a change to the list of people, a missing vault entry, or any rule. The take-back path is deleted, not made smarter.
2. **Who may hold what is checked when the grant is made** (`may_lend`, `lendable`, the grant ledger's proof checks). When `dined` later believes a grant is wrong, it sends a notice to the fleet's owners (inbox, push and email as each chose), naming the sandbox and the credential, and leaves the grant alone. Each such notice is sent once per sandbox, credential and reason (`Workspace::grant_notices`).
3. **At use, one stable rule may withhold a value** (never the grant): a credential kept under the prefix of a person who is no longer on the fleet's list of people is nobody's (the owner may see and delete it, never lend it), so its value is not put into any sandbox. The grant stays, the sandbox starts without that value, and the owners get a notice. On a worker this applies only once the control plane's list has reached it since it started; before that it has no list to judge by and withholds nothing. Grants are never judged at use by who started a sandbox or by role rules, which are exactly the rules that changed.
4. **Each grant records who made it and as whom** (`Workspace::granted`): the person whose rights were checked (or none: the machine's owner at the machine, a device acting for no person), how (app, device key, CLI at the machine, schedule, delegation, start), and when. Ownership is read from that record, never re-derived. Grants made before records existed are stamped once by a versioned migration as "made before dine recorded who grants", and kept.
5. **State has a version.** `<data>/state-version` says which state layout this data directory holds. A `dined` that finds a version newer than its own refuses to start, with an error naming both versions, and changes nothing. Self-update never puts back a build older than the data's state version; the installer and the deploy receiver refuse to install a build older than the one running unless `DINE_ALLOW_DOWNGRADE=1` is set. A downgrade is never silent.
6. **A change to stored grants is a migration**: numbered, run once when the state version moves past it, logged, tested, and announced to the owners. Never a check that runs at every start.

## What this costs

The take-back existed for two real cases. Both are now handled without touching a grant:

- **A person is taken off the list.** Their credentials become nobody's; rule 3 keeps their values out of every sandbox, and the owners are told which sandboxes still name them, so they can revoke or delete.
- **A second owner joins, so devices act for neither** (`f74ead3`). A sandbox no one person started that alice lent her own credential to keeps it: alice decided that, and it is recorded as hers. The owners get a notice naming the sandbox and credential, and either of them can revoke it. Before, it was taken back silently.

## Audit: other state the owner set that dined rewrote on its own

Found by reading every path that runs at start, on reconcile, on a fleet sync and on an update:

| What | Where | Before | Now |
| --- | --- | --- | --- |
| Grants judged "another person's" | `lifecycle::reconcile` / `revoke_foreign` | revoked on every start | removed; notice only |
| Same, on a worker's first sync | `profile::profile_reached` | revoked | removed; notice only |
| Same, on any change to the people | profile task `take_back_foreign` | revoked | removed; notice only |
| Grants the vault did not list | `control::drop_gone_grants` | revoked at every hold | kept; the sandbox starts without the value; notice |

(The audit table is completed as each slice lands; see Slices.)

## Slices

Each is pushed to main on its own, tests first.

1. The take-back is gone; a grant believed wrong raises a notice and stays.
2. A grant whose credential the vault lacks is kept; the sandbox starts without it; notice.
3. State version; an older `dined` refuses newer state.
4. Grant records and the migration that stamps existing grants.
5. Downgrades are refused by self-update's rollback, the deploy receiver and the installer, unless forced.
6. The rest of the audit; the independent security review and its fixes.
