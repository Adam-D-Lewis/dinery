---
title: Security model
weight: 2
description: What dinery trusts and what it does not, where secrets live, and how devices are allowed in.
---

# Security model

dinery assumes every agent may be tricked into acting against you: a prompt injection in a web page, a poisoned package, a malicious issue. The design keeps that agent inside a box, keeps your secrets out of the box, and keeps everything outside the fleet out of your machines.

For the attacks this defends against, one by one, see [Security](security.md). To report a vulnerability, see [SECURITY.md](../SECURITY.md).

## What it protects

1. Your real credentials: API keys, tokens, cloud keys, SSH keys, browser sign-ins.
2. Your machines: their files, processes, network and other users.
3. The fleet: the keys that control agents, and the right to add machines and devices.
4. Your code and your agents' output, from anyone outside the fleet.

## Trusted and untrusted

| | Trusted with | Not trusted with |
| --- | --- | --- |
| **`dined`** on each of your machines | Everything: it holds the policy, the keys and, on the control plane, the secrets. It runs as your user (as root on Linux machines without KVM). | |
| **The control plane** | The fleet's credentials, sealed in its database. | |
| **Worker machines** | The credentials of the sandboxes they run, in memory. | Any credential no sandbox of theirs is granted ([control-plane.md](control-plane.md#the-grant-ledger)). Acting for anyone: a worker adds no device, revokes no key, moves no control plane, and changes nothing on the control plane (credentials and their hosts, people, schedules) without the signature of the device or person that asked. |
| **Your devices** (phone, browser, desktop app, the CLI with `dine device key`) | Controlling agents, within a device's rights, as the fleet's owner. | Lasting access: adding machines, joining fleets, mounting host folders, changing the relay or update settings, sending a stored secret to new hosts. Those need the owner at the control plane. Speaking for another person: only a sign-in gateway does. |
| **A sign-in gateway** (the key of a machine's `--lan-open`, which the control plane marked as one) | Speaking for the people signed in through it. | A device's key on a machine makes that machine as trusted as a device: the control plane admits one only when the owner says so. |
| **Credential plug-ins** the owner installs | The secrets of the one credential each serves, for one sandbox, and that sandbox's sessions with it. | Anything else: they run confined, with no file of yours, no socket of their own and no way out but their manifest's upstreams through `dined` ([credential-plugins.md](credential-plugins.md#security-model)). |
| **Agents and everything in a sandbox** | Nothing. | Any secret, any route to the host, any say over their own permissions. Their output is untrusted data. |
| **Relays and the network** | Carrying packets. | Reading or changing them: every connection is end to end encrypted and authenticated by key. |
| **A web app host you do not control** | | It could serve code that steals a device key. Serve the app yourself (`dine app`, or your own host). |

## The sandbox is the boundary

- Each workspace runs in its own microVM with its own kernel (microsandbox, on machines with KVM and on Apple-silicon Macs). Linux machines without KVM use gVisor, a user-space kernel: weaker than a VM, much stronger than a plain container ([internals.md](internals.md#linux-without-kvm-the-gvisor-backend)).
- No host folder is mounted unless you mount one. dinery refuses to mount `/`, the host's system paths (`/etc`, `/var`, `/usr`, `/run` and the like), its own state, the database key's folder, the sandbox stores, and your credential folders (`~/.ssh`, `~/.config`, `~/.aws`, `~/.kube`, `~/.gnupg`, `~/.docker` and others), or any folder that holds one of them (your home). Mounts are read-only unless the machine's `dined` runs with `DINE_WRITABLE_MOUNTS=1`: a writable mount lets the agent run code as you, since it can leave a `.git` whose config runs a command the next time git runs there (even from a shell prompt), and even then a folder holding a git repository is refused writable. A writable mount that an agent later turns into a git repository is made read-only, and saved so, at the next boot rather than blocking it, but anything planted before that boot stays, so do not run git on the host inside a writable mount.
- The sandbox cannot reach the host or your network. Requests from a guest to the host's address, the gateway, the router and the cloud metadata address `169.254.169.254` fail. Every sandbox is denied the host's own addresses (public IPv4 and global IPv6 included, with the LAN's global IPv6 subnet) and the cloud host services (metadata, Azure's WireServer) before anything is allowed. You can allow a few addresses on your network (`--allow` takes at most a /24 of a private network, on TCP 443; never loopback, link-local, metadata or shared address space) or named LAN hosts (`dine machine set --lan-hosts`), and narrow the public internet per sandbox (`--net`, `dine net`).
- The agent cannot change its own permissions. The policy lives in `dined` on the host. The guest holds no key and has no route to `dined`. Its only channel, and only when you turn on "Allow agents to start other agents", carries a small fixed set of requests (start, list and talk to its own children) ([delegation.md](delegation.md)).
- `dined` treats every byte from the sandbox as untrusted input. It never runs `git` or other tools on the host in a working tree an agent wrote. Host `git` reads the guest's checkpoints only as objects in `dined`'s own bare repositories: checked on the way in (`transfer.fsckObjects`, one ref per bundle), held to a quota, and archived for a download with the guest's attributes turned off and a size limit, never unpacked on the host. The app lets an agent set the clipboard at once only right after the owner selects text by dragging in its terminal (never after a key press); otherwise the text waits behind a Copy button. Following a link needs a tap.

## Where secrets live

**The rule: nothing credential-like is ever inside a sandbox, not even a short-lived token.**

| Secret | Where it lives | Where it never goes |
| --- | --- | --- |
| Credential values (API keys, tokens, cloud keys, database passwords) | The control plane's database, each sealed on its own with XChaCha20-Poly1305. The worker running a sandbox granted one holds it in memory. | Inside a sandbox: the sandbox sees a placeholder. |
| OAuth refresh tokens and client secrets | The control plane only. It refreshes access tokens itself. | Workers and sandboxes. |
| Plug-in credentials' secrets | The control plane, sealed; the worker running a sandbox granted one holds it in memory and hands it to that sandbox's plug-in process only. | Sandboxes, the plug-in's arguments or environment, logs. |
| SSH private keys | The control plane. `dined` makes each login itself, to pinned host keys only ([ssh-keys.md](ssh-keys.md)). | Sandboxes. |
| Browser sign-ins (cookies) | The control plane, sealed. A sandbox's Chrome is signed in through a proxy on the host ([browser-profiles.md](browser-profiles.md)). | Sandboxes. |
| The database key | `~/.config/dine/db.key` (mode 0600), handed to `dined` by systemd. Never in the data directory. | Backups of the data directory, if you keep it apart. |
| Agents' transcripts | The control plane's database, each piece sealed on its own; scrubbed of anything credential-like before it leaves the worker ([transcripts](transcripts.md)). | Anyone who may not see the workspace. |
| Each machine's own key | Its data directory, sealed. | Other machines. |
| Each device's key | The device: the Keychain in the iPhone and desktop apps, local storage in a browser. | Anywhere else. Machines know only its public half. |

**How a placeholder works.** The sandbox sees `GH_TOKEN=<placeholder>`. When the agent sends a request with it, a proxy on the host swaps in the real value, but only for the hosts the credential is granted for and only in the header named for it. Sent anywhere else, the placeholder is refused. Most credentials go through microsandbox's TLS proxy; AWS, Azure, Microsoft Graph, Cloudflare, Kubernetes, PostgreSQL and SSH go through dinery's own proxies, and protocols like Redis through [credential plug-ins](credential-plugins.md) the owner installs, which also refuse calls that would mint a new real credential. dinery's own proxies go further: on Azure, Graph and Cloudflare a write passes only when it is on a list of ordinary ones; on AWS, calls that run code holding a role, change who may act as the account or let another account in are refused unless the owner names them; on Kubernetes, a workload may not mount the node or run privileged ([security.md](security.md#a-malicious-agent-inside-a-sandbox)). `crates/dine/tests/no_secrets_inside.rs` checks every kind of credential, and `e2e_no_secrets.rs` searches a real microVM's processes, memory and files for the real values. [internals.md](internals.md#credentials) has the mechanism.

**What an agent can still do** is use every credential granted to its sandbox, through the placeholder, against that credential's hosts. Grant narrow credentials: fine-grained tokens on the repositories the agent needs, with an expiry, or the GitHub App connection, which limits each new agent to the repositories it starts on ([connectors.md](connectors.md#github)). On a worker the control plane works out that limit from the request a device signed, so the worker never holds the wider token.

A GitHub credential also reaches the repositories' Actions secrets: code an agent pushes can run on GitHub's runners with them, where dinery cannot see it. The GitHub App's tokens cannot change workflow files unless the owner allows it on a connection; existing workflows still run on what the token can do (a push, a pull request, a tag, a dispatch, a comment). Keep secrets in environments with required reviewers ([connectors.md](connectors.md#github)).

## How devices are allowed in

A fleet is a list of machines and devices that trust each other: an append-only log, each entry signed by a machine of the fleet. Every machine keeps a copy and syncs it with the others. Only the control plane's signature adds a device, revokes a key, sets the fleet relay or marks a sign-in gateway; any other machine's counts for nothing, so a compromised worker cannot let a key of its own in or lock the owner's devices out ([internals.md](internals.md#fleet)).

- **Every connection is checked before a request is read.** Connections are QUIC through iroh, with TLS 1.3 authenticating both ends by key. `dined` maps the key to who it is (a machine, a device, a preview key, a device still pairing) and refuses anything else. What each may do is one function, `authorize` in `crates/dine/src/authz.rs`, with a test per row; anything not listed is refused.
- **On the machine itself**, the CLI talks over a Unix socket that only your user can open (mode 0600, checked with `SO_PEERCRED`).
- **A new device** makes its own key pair and is let in in one of two ways: someone approves the code its sign-in screen shows (on a device already signed in, or with `dine device approve CODE`), or the owner runs `dine device add KEY`, both on the control plane. Either way the control plane appends the device's key to the fleet log. Pairing happens on the control plane only, so no worker stands between the approver and the key it approves. [pairing.md](pairing.md)
- **The control plane moves** only by a numbered handover the control plane signs (`dine machine set --control-plane --to MACHINE` on the control plane). A worker's own claim moves nothing, however it is dated; each machine keeps the handover it accepted for each number, so a former control plane cannot rewrite one later; and the control plane gives its state only to the machine the log names.
- **A new machine** joins with a one-time invite from a member (`dine invite`, `dine join TOKEN`): single use, 10 minutes, 128 random bits stored as a hash; wrong guesses spoil no open code.
- **What a device cannot do.** Devices control agents, but anything that gives lasting access to a machine is for the owner at that machine: adding a device by key, creating invites, joining a fleet, mounting host folders, choosing the control plane, the relay or update settings (a device may only turn self-update on, resume it and check now, and the owner is told). A device may approve another device's code, and the devices it approved leave the fleet with it; so do the devices a person approved, once that person is no longer listed as an owner. A device acts as the fleet's owner, never as another person: only a sign-in gateway may pass on a person's request (`AsUser`). A lost phone therefore cannot widen its own reach.
- **Changing the fleet needs proof.** A request that gives a sandbox a credential, or that changes the fleet's state on the control plane (a credential or where it goes, connectors, the people, the profile, schedules and workflows, devices, the control plane), is signed by the device that asked (the sign-in gateway, for a signed-in person). The control plane checks the signature, that it was made for the worker passing it on, recently and once, and the signer's rights, so a compromised worker cannot grant itself credentials or change anything in anyone's name ([control-plane.md](control-plane.md#the-grant-ledger)). A worker passes nothing on unsigned but a person's sign-in picture and what a sandbox there learned: reads (transcripts, the profile, credentials' names) need the signature too.
- **A stored secret keeps its kind and its hosts.** Keeping a stored value while changing a credential (`--keep-value`) works on a plain token only, and only where it already goes: sending it to new hosts or headers takes the value again, or the owner at the control plane. A cloud account, SSH key, cluster, database or OAuth credential never becomes a token in a header.
- **Revoking** (`dine revoke KEY`) is permanent. It closes the key's connections on that machine at once and on every other machine at the next fleet sync, within seconds.

## Other controls

- **Secrets at rest are sealed.** A copy of the data directory alone opens no secret and cannot connect as the machine. Where each secret may be sent is bound to it under the same key, and a private key file in the clear is refused, so a changed copy cannot redirect a credential or plant an identity either.
- **Previews run on another origin**, with a key that opens one port of one sandbox for 12 hours.
- **No open port by default.** iroh needs no inbound port. The optional self-hosted relay and LAN-open mode open ports, and say so ([security.md](security.md#an-attacker-on-the-internet)).
- **Supply chain.** Exact version pins, committed lockfiles, `cargo audit` (a vulnerable, yanked or unsound crate fails it) and `npm audit` in CI, a crate or npm package a change adds must be a week old (`scripts/lock-age.py`), GitHub Actions pinned by commit, and every download in the installer checked against a SHA-256 written into it.
- **No telemetry.** dinery sends no usage data anywhere ([security.md](security.md#no-telemetry)).

## Known limits

- The database key protects copies of the data directory, not a running control plane: a process running as your user can read the key file or `dined`'s memory. A backup of your whole home directory holds both the data and the key.
- A compromised worker holds the credentials of the sandboxes it runs. It can record, unsigned, a person's sign-in picture and what a sandbox there learned (into that person's own profile; profile learning is off by default).
- A device key held by a machine (its CLI's key from `dine device key`, or a sign-in gateway's) makes that machine as trusted as that key, and a gateway may speak for everyone listed (its own signature has only the app's LAN-open rights, never a device's). The control plane admits such a key only when the owner says so; run `--lan-open` on the control plane when you can.
- A control plane that is lost for good cannot be replaced by any machine or device on its own; the owner restores it or starts a new fleet.
- Linux machines without KVM (gVisor) refuse host folder mounts and per-host network rules, and refuse credentials unless `DINE_GVISOR_CREDS=1` (experimental) gives each sandbox microsandbox's proxy as its only way out; even then only header credentials ([design](design/credential-proxy.md)).
- A compromised web app host can serve code that steals a device key. Serve the app with `dine app` or from a host you control.
- The preview origin is shared by all previews in one browser, and serves one preview at a time.
- Web Push goes through the browser vendor's push service. The payload is encrypted (RFC 8291).
- With profile learning on (off by default), one agent's project memory (Claude Code's `~/.claude/projects/<project>/memory/`) reaches your later agents working on a project of the same name, so a tricked agent could plant notes there. Only memory of the sandbox's own projects is taken: an agent on one repository cannot write notes for another's agents. Nothing waits for your review before it is used. Learning never takes `~/.claude/CLAUDE.md` or any other instruction file, never reads a bare sandbox, a workflow that reads untrusted input or the orchestrator, and the orchestrator gets no project memory at all. You can read and remove learned memory on the Profile screen.
- A workspace that opts out of the sandbox runs as an unprivileged host user with none of the isolation above.
- The desktop app on Linux hands preview links to `xdg-open` on its command line, where other accounts on the same computer can read them for a moment.
- How microsandbox's proxy matches hosts (SNI or Host header, IP literals, wildcards) has not been verified independently.
