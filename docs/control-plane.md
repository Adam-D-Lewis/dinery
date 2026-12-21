---
title: Control plane
weight: 3
description: "The machine that holds the fleet's settings and secrets: how to choose it, what it needs, and what happens when it is down."
---

# The control plane

One machine of the fleet is its control plane. It holds everything a person sets up for the fleet in one SQLite database. Every other machine is a worker: it runs sandboxes and asks the control plane for what each one needs, when it needs it. This is the model of Coder or of Nomad with one server.

[internals.md](internals.md#control-plane-and-workers) has the design; this page is how to run it.

## Which machine it is

The first machine of a fleet (the one that ran `dine` first and invited the others) is the control plane. To move it, prepare the machine that should take it, then hand the role over on the control plane:

```
dine machine set --control-plane                 # on the machine that takes it: makes its key and drop-in
dine machine set --control-plane --to MACHINE    # on the control plane
```

The move is a numbered handover the control plane signs in the fleet log, so every member reads the same answer. Only the control plane hands its role on: the owner at a worker is whoever controls that worker, so a worker's own claim moves nothing. The old control plane stays up, serving none of the role's state, until the new one has the log (it pushed it, or the new one synced), for at most a minute, then restarts as a worker. Each machine keeps the handover it accepted for each number (`fleet-pins.json` beside the log), so a former control plane cannot rewrite its past later, even with its key stolen; `dined` logs an error when it sees one try. The control plane cannot be removed (`dine revoke`) until it has handed its role on. `dine fleet` marks it.

A control plane that is gone for good (its disk lost) cannot hand its role on, and no other machine or device can take it: that is the owner's decision to make by hand (start a new fleet, or restore the old control plane's data directory and key on a new host).

The control plane is also the one machine that lets a device in (`dine device add`, `dine device approve`, or Add a device in the app, which asks the control plane), revokes a key, sets the fleet relay and marks a machine's LAN gateway as a sign-in gateway. On a worker these commands say to run them on the control plane, and a new device's sign-in page asks the control plane (`config.json` lists it first).

When the fleet log names another control plane (after `dine machine set --control-plane --to`, or `dine join`, which makes a machine that was its own control plane a worker), `dined` on the old and the new one stops after draining its work and exits with a failure, and systemd (`Restart=on-failure` in the unit the installer writes) starts it again in its new role. Sandboxes keep running through it, as through any `dined` restart. The new control plane then takes in the state of every machine, the old control plane's database included, as below.

## What a host needs

Nothing outside dinery. `dine machine set --control-plane` makes all of it, and does nothing a second time:

1. The database key: 32 random bytes in base64 in `~/.config/dine/db.key` (or `$DINE_DB_KEY_FILE`), mode 0600, never in the data directory. **Back it up**: without it the credentials in the database cannot be read.
2. A drop-in for the systemd user unit, `~/.config/systemd/user/dined.service.d/control-plane.conf`:

   ```
   [Service]
   LoadCredential=dine-db-key:/home/<you>/.config/dine/db.key
   ```

   systemd then hands `dined` the key in `$CREDENTIALS_DIRECTORY/dine-db-key`. `dined` reads it there when that variable is set, and never falls back to the file then: a missing credential is an error that names the `LoadCredential=` line.
3. `systemctl --user daemon-reload`, then the role change above restarts `dined` with the key.

The control plane talks to workers over the fleet's existing iroh connections (ALPN `dine/fleet/1`, authenticated by machine key), so it needs no port, certificate or DNS name of its own. Workers need nothing new.

`dine machine check` reports, on either kind of machine, what is there and what is missing, each missing item with the `dine` command that fixes it, and exits non-zero while anything is missing:

- On the control plane: the key file and its mode, the drop-in, whether `dined` got the key from systemd, which machines' old state is not imported yet, and how many import conflicts wait in the app.
- On a worker: whether the control plane answers.

## What lives where

On the control plane, in `~/.local/share/dine/state.db` (WAL mode, foreign keys on, schema migrated in place):

| Table | What |
| --- | --- |
| `credentials` | Every credential: name, variable, hosts and settings readable; the value and any OAuth refresh secrets sealed. Default grants are its `grant_by_default`. |
| `secrets` | The connectors' OAuth clients (one sealed value), the SMTP password, and the other side of any import conflict. |
| `documents` | The agent profile: git identity, instructions, skills, memory, people and roles, notification and mail settings, default networks, Pi's models and default model. |
| `blobs` | The contents of the profile's files, by SHA-256. |
| `chrome_profiles`, `chrome_profile_uses` | Each person's Chrome profiles: name, owner, sites and counts readable, the cookies and local storage sealed; and every sandbox that used one ([browser-profiles.md](browser-profiles.md)). |
| `schedules`, `runs`, `agent_defs` | Schedules, their run history, and workflows (custom agents). |
| `imports`, `conflicts` | Which machines' old state was imported, and what conflicted. |
| `key_check` | A sealed known value, so a wrong key is refused at start. |

Each secret is sealed on its own with XChaCha20-Poly1305 under the key above, with a random 24-byte nonce, and bound to its row (the row's kind and name are the associated data), so a value copied into another row does not open. Deleted rows are zeroed (`secure_delete`).

On every machine, workers and the control plane alike, and why:

| What | Why it stays |
| --- | --- |
| Its sandboxes (`workspaces/`), their repositories, checkpoints (`checkpoints/`), failure logs and published artifacts | They are the sandbox's own disk and history; they exist only where the VM runs, and a copy elsewhere is of no use. |
| Hardware facts: LAN hosts sandboxes may reach, the auto-grow memory ceiling, the stall window (`machine.json`), CPUs and memory | They describe this machine's network and hardware, which differ per machine. |
| Its identity key, the fleet log, the relay URL | They are how the machine proves who it is and finds the others; the control plane is found through them. |
| Preview grants (`grants.json`) and LAN preview links | Each names one port of one sandbox on this machine, is checked on every preview connection here, and expires in 12 hours; asking the control plane each time would break previews of running agents while it is down. |
| Web Push keys and subscriptions (`push.sealed`), the notification outbox and inbox | Each machine signs and sends the pushes for its own agents' events. |
| Files dropped into the app (`files/`) | Held only until placed in a sandbox here; a schedule's files are fetched from where they were dropped. |
| Self-update settings and state (`updates/`) | They are about the binary installed on this machine. |

A worker holds a sandbox's Chrome profile in memory only, never on its own disk, and gives the guest none of its cookies ([browser-profiles.md](browser-profiles.md#the-cookie-proxy)). A worker keeps the credentials each of its sandboxes is granted in memory, for the msb calls and host services of that sandbox. It also keeps a copy of them in `held.sealed` in its data directory, sealed (XChaCha20-Poly1305) under the database key, which is never in the data directory (`~/.config/dine/db.key`, or the systemd credential `dine-db-key`; `crates/dine/src/state/key.rs`). That way a worker restarted while the control plane is away serves its sandboxes at once; it loads them again from the control plane once it answers. A copy of the data directory alone holds nothing readable. It keeps the agent profile in memory only, as the control plane last gave it.

## When the control plane is down

- Agents already running keep running on every machine: their VMs belong to microsandbox, and msb holds a reference to each secret, not the value ([below](#what-microsandbox-stores)).
- Starting an agent, a scheduled run or a workflow fails with `the control plane <name> cannot be reached (...): agents already running keep running; starting agents and runs and changing the fleet's settings need it`.
- Reading or changing credentials, connectors, the profile, notifications, mail, schedules or workflows fails with the same message, from any machine. Nothing falls back to an older copy.
- Schedules do not fire: they fire on the control plane only. A due time that passed while it was down runs once when it is back.
- The app shows Credentials, Connectors and Agent defaults as waiting for the control plane, by name.
- A worker whose `dined` restarts while the control plane is down cannot load its sandboxes' credentials, so attaching to or changing those sandboxes fails until the control plane answers; it retries every 10 seconds. The agents in them keep running.

## Importing the old state

Before the control plane, each machine kept its own JSON files (`vault/`, `connectors.json`, `smtp-password`, `profile.json` with `profile-blobs/`, `schedules.json`, Pi's settings in `machine.json`). On its first start the control plane imports its own, then, during each fleet sync, asks every worker it has not imported yet for its files (`StateExport`, over the fleet connection) and imports them in one transaction each:

- A credential, connector client or mail password found once is taken as it is.
- The same name with the same contents is taken once.
- The same name with different contents is a real conflict: the control plane's version keeps the name, the other is kept as `<name>-<first 6 characters of the machine's id>` (a credential) or under a name of its own (the others), and the app lists it under Settings > Machines > Kept both ways until the owner dismisses it.
- The profile was already the same on every machine (newest wins); an older copy is kept in the database, unused. Pi's models from two machines that differ are a conflict like the above.
- Schedules, runs and workflows merge as the fleet sync merged them.

A machine that was the control plane before exports its whole old database: every credential, secret, document (the profile among them), profile file, schedule, run and workflow. It answers only the machine the fleet log names as control plane, and only once its own `dined` no longer runs as the control plane (it restarts as a worker first). Anything it cannot read, such as a database its key does not open or a file that does not parse, is an error: nothing is exported and nothing is deleted.

The import reads every piece back inside its transaction; one missing fails the whole import. It then keeps, sealed, a manifest of what it took: each piece's name and a SHA-256 of its contents. Nothing is deleted on the old machine until:

1. the control plane sends that manifest (`StateRelease`), and
2. the old machine reads its state again and gets exactly the same manifest.

Only then does it delete its old files, secrets included, and the GitHub caches the control plane now keeps. An old database is first copied whole to `state-backup-<UTC date and time>.db` in the data directory (its secrets stay sealed), then deleted. The backup is deleted only after a later check: `dine machine check` on that machine asks the control plane whether it still holds every piece the backup has, with the same contents.

Every failure keeps everything where it was, retries on each fleet sync, and shows on the control plane in `dine machine check` (a `MISSING` line naming the machine and why) and in the app under Settings > Machines. A worker that is offline is imported when it comes back.

## What microsandbox stores

Checked in microsandbox v0.7.15's source (`crates/cli/lib/commands/common.rs`, `packages/microsandbox-types/rust/lib/domain.rs`): `msb create --secret` and `msb modify --secret` save a reference to a host environment variable (`SecretSource::Env`), not the value, and read the value from msb's own environment when the VM starts; the saved config keeps an empty value. dinery passes values only in msb's environment, never in its arguments, so msb's database and sandbox configs hold no credential value. A value-based secret (msb's library API, which dinery does not use) would be saved in the config.

## The grant ledger

The control plane keeps, for each sandbox on each worker, which credentials and Chrome profiles it may hold (`crates/dine/src/grants.rs`). A worker asking for credential values (`CpCredentials`) names the sandbox, and gets only those the ledger holds for that sandbox on the asking machine's key. Asking for names only (to choose a new sandbox's grants) still lists every credential, with no value. `CpAwsSign` is signed only for an account a sandbox of the asking machine holds, and `CpChromeProfileGet` only for a profile that sandbox was given.

A grant is opened only with a proof the worker cannot make:

- **A device's signature.** The app (its device key, in the browser) and the sign-in gateway (its `lan-gateway` key, for the signed-in person) sign every request that grants (`new`, `update_policy`, `chrome_profile_sign_in`, `db_test`): Ed25519 over the target machine, the time, a random nonce, the person and the request itself. The worker hands the signature on; the control plane checks it against the fleet log's devices, then checks the request again with the signer's own rights (a person's role and their own credentials only). A signature is good for 10 minutes, for that machine, once.
- **A run the control plane started there** (a schedule, a workflow): it records what the run may hold before it sends `RunStart`, for one sandbox, for 15 minutes.
- **A child** that a sandbox there started with `dine new`, when the ledger says that sandbox may start agents: the parent owner's default credentials, nothing of the parent's.

Revoking a grant narrows the ledger at the sandbox's next hold; removing the sandbox ends its grants. The control plane's own sandboxes need no ledger.

**Whose sandbox.** The control plane keeps no other machine's sandboxes, so for a person's `update_policy` it reads whose the sandbox is from its ledger row (the person it was first granted for; none for one a device, the CLI or a run started): the owner role may change one of no person's, anyone else only their own. A person's own credential (under their private prefix) goes only to a sandbox of theirs. The worker refuses such a grant before it keeps the proof or restarts the sandbox, and the app does not offer the switch.

**A refused proof.** A proof that does not open (forged, too old, used already, for another sandbox, or asking for what the signer may not grant) is logged as refused and opens nothing, but the answer still carries what the ledger already grants the sandbox. The worker drops every proof it sent once answered, so a refused one is never sent again. Failing the whole answer instead would leave the proof on the sandbox, refused at every start, and the sandbox could never start again.

**Making a sandbox a person's.** A sandbox a device or the CLI started belongs to no one person, so it can hold only the fleet's credentials. There is no way to hand it to a person; for one of your own credentials, start the sandbox signed in to the app (or have its agent hand its work over to one you start).

**On a worker's own command line**, `dine new` proves nothing to the control plane (whoever controls the worker controls its socket): an agent started there gets no credential, a named `--cred` or `--browser-profile` is refused, and `dine policy grant` is refused. Grant them from the app, or start the agent on the control plane.

**After the upgrade**, each worker that was in the fleet when the ledger began reports its sandboxes' grants once (`CpGrantImport`), recorded as imported. A report never widens a proved grant, a second report is ignored, and machines that join later have nothing to report.

**Audit log.** Every grant, refusal, handout, narrowing and import is recorded with the machine, sandbox, credentials and who asked (the newest 2000). The owner reads it, with the ledger, with `dine machine grants` on the control plane.
