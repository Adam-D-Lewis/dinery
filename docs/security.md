---
title: Security
weight: 1
description: The threat model, how to report a vulnerability, and how updates are signed.
---

# Security

What dinery protects, from whom, how, and where it stops. The [security model](security-model.md) explains the design these rest on: what is trusted, where secrets live, how devices are allowed in. The [November 2026 review](notes/security-review-2026-11.md) names the test behind each fix.

## Reporting a vulnerability

Do not open a public issue. Report it privately through GitHub's private vulnerability reporting, as [SECURITY.md](../SECURITY.md) explains, with what you found, how to reproduce it, and the version (`dine --version`). Only the latest release and the newest `edge` build are supported.

## What dinery protects

1. Your real credentials (API keys, tokens, cloud keys, SSH keys, browser sign-ins).
2. The host machine: its files, processes, network and other users.
3. The fleet: the keys that control agents, and the right to add machines and devices.
4. Your code and your agents' output, from anyone outside the fleet.

## Threat model

### An attacker on the internet

What they can reach:

- **No open port by default.** `dined` talks to other machines and devices only through iroh (QUIC, end to end encrypted, both ends authenticated by key). It opens a UDP socket on a port the system picks and needs no inbound port forwarded. When no direct path exists, traffic goes through a relay, which forwards packets it cannot decrypt.
- **Every connection is authenticated before a byte of a request is read.** `dined` maps the remote key to a principal (a machine, a device, a preview key) and refuses anything else. The one exception is the join channel: any key may open it, but only to send one request per connection, at most a few connections at a time, and only a valid invite token admits it. What each principal may do is one function with a test per row; anything not listed is refused.
- **Invites** (`dine invite`) are single use, expire in 10 minutes, are 128 random bits stored as hashes; a wrong code spoils no open one, so nobody can keep a new machine out by guessing.
- **The web app** served by `dine app` listens on `127.0.0.1` only.
- **Optional, off by default:**
  - A self-hosted relay (`dine relay enable`) opens TCP 443 and UDP 7842 on its host (and TCP 7843 for Connect AWS's callback, only with `--aws-callback`). It admits only keys that are current members of the fleet (or one key the owner at its host admitted by name for minutes), and restarts to drop a key that leaves; the check is answered by `dined` on loopback only and fails closed. See [relay.md](relay.md).
  - LAN-open mode (`--lan-open`) serves the web app's requests on TCP 7435 with no device key. It must sit behind an authenticating proxy: `dined` requires an exact `Origin`, checks a shared secret header from the proxy (`X-Dine-Proxy-Secret`), and can pin the proxy's address. Every connection without the secret is refused, from the first one. Only connections from private, link-local or loopback addresses are answered, and `dined` refuses to listen on a public address ([exposure](design/exposure.md)). Anyone who gets past those controls the agents of every machine. See [users.md](users.md) and [architecture.md](internals.md#lan-open-mode-temporary-off-by-default).
  - Home-network previews listen on the machine's private or tailnet address only, with a one-time link and a per-listener cookie, over plain HTTP. See [previews.md](previews.md).

### A malicious agent inside a sandbox

dinery assumes every agent may be prompt-injected or run a malicious package.

- **The sandbox is the boundary.** Each workspace runs in its own microVM (microsandbox, with its own kernel) on machines with KVM. Machines without KVM use gVisor, a weaker boundary (a user-space kernel over the shared host kernel) that is still much stronger than a plain container. No host folder is mounted unless you mount it, never one that is, holds or sits inside dine's state, its key, a sandbox store, a credential folder of yours (`~/.ssh`, `~/.config`, `~/.aws`, `~/.kube`, ...) or a system path, and only read-only unless `dined` runs with `DINE_WRITABLE_MOUNTS=1` (writable means the agent can run code as you through files your tools act on, like a planted `.git`).
- **The sandbox cannot reach the host or your network.** Measured: requests from a microVM guest to the host's LAN address, the gateway, the Docker bridge, the router and the cloud metadata address `169.254.169.254` all fail, unless you allow specific addresses on your network (`dine new --allow`, `dine machine set --lan-hosts`). Every microVM sandbox, the open-internet one too, is given explicit deny rules before anything is allowed: its gateway (the host), the cloud host services (instance metadata at 169.254.169.254, `fd00:ec2::254` and `fd20:ce::254`, ECS credentials at 169.254.170.2, Alibaba's 100.100.100.200, Oracle's 192.0.0.192 and Azure's WireServer at 168.63.129.16, a public address) and every address of the machine itself with its global IPv6 subnets, read from the kernel at each boot. An address or range given to `--allow` (and `dine net allow`, `dine net only`, `dine net default`, the app and schedules) is either the public internet or at most a /24 (IPv4) or /120 (IPv6) of a private network, reachable on TCP 443 only; loopback, link-local, metadata, shared address space (100.64.0.0/10), IPv4-embedding IPv6 forms and whole private networks are refused for everyone. On gVisor hosts, iptables rules outside the sandbox drop traffic to private, loopback, link-local and metadata ranges, the cloud host services above and the host itself; with the network audit on, TCP to the host's own addresses is not redirected to the egress proxy (it stays dropped), and the proxy refuses them and the host services itself; with `DINE_GVISOR_CREDS=1` microsandbox's network engine, run by dinery (`dine-net`), is the sandbox's only way out, with the same public-only rule as a microVM, and its own connections pass those iptables rules too ([design](design/credential-proxy.md)). On microVM machines you can narrow a sandbox's network further per host name (`dine net`).
- **No real credential is ever inside a sandbox, not even a short-lived token.** The sandbox gets a placeholder. A proxy on the host swaps in the real value only in requests to the hosts the credential is granted for, and only in the header named for it (never "any header", because some services echo headers back). A placeholder sent anywhere else is refused. For most credentials that proxy is microsandbox's TLS proxy; how exactly it matches hosts (SNI or Host header, IP literals, wildcards) has not been independently verified ([review](notes/security-review-2026-11.md#not-verified)). AWS, Azure, Microsoft Graph, Cloudflare, Kubernetes, PostgreSQL and SSH go through dinery's own proxies instead. OAuth refresh happens on the host; only the placeholder reaches the guest. `crates/dine/tests/no_secrets_inside.rs` checks every kind of credential, and `e2e_no_secrets.rs` searches a real microVM's processes, memory and files for the real values.
- **Credential-minting calls are blocked.** The proxies refuse calls that would hand the sandbox a new real credential: AWS key and session calls (and more, listed in the review), GCP's IAM credential APIs, Cloudflare token creation, Kubernetes exec, attach and pods that mount Secrets. dinery's AWS proxy and its API guard (Azure, Graph, Cloudflare, Google Antigravity) also mask credential values out of answers; credentials swapped by microsandbox's proxy get no such masking.
- **Azure, Graph and Cloudflare writes pass only from a list.** On those three, the API guard lets every read through, but a write only when it is one of the ordinary ones it knows (an Azure resource group, storage account, network or DNS record, starting or stopping a VM; Graph mail, calendar, files, chats and to-do; Cloudflare Workers, KV, R2 buckets, D1, Pages and a zone's DNS and rules). Everything else is refused before it leaves: an ARM deployment (its outputs can call `listKeys()`), a VM's run command, any `list...Keys` call, a role assignment, a Graph service principal or app role assignment, sharing and membership changes, R2 temporary credentials and Cloudflare tunnel management. Graph bodies are parsed, so `keyCredentials` written with JSON escapes is still caught. Every text answer from those hosts is read whole and has key-shaped values masked (account keys, connection strings, Entra client secrets, temporary keys).
- **AWS calls that run code or change trust are refused by default.** Code that runs holding a role (an SSM command, a Lambda function's code or invocation, an ECS task, a CodeBuild build, a CloudFormation stack, an EC2 instance given a role) could print that role's keys encoded past any masking, so those calls are refused. So is every IAM, Organizations and IAM Roles Anywhere write, since a role trusting an outside account or a new identity provider gives lasting access. An account whose `--action` list names one such call exactly (no wildcard) may make it: that is the owner's opt-in.
- **Kubernetes workloads never reach the node.** A workload an agent writes, of any kind with a pod template and whether created, replaced or patched, may use only emptyDir, configMap, persistentVolumeClaim, ephemeral and downwardAPI volumes, and must meet the "restricted" Pod Security Standard: no privileged container, host network, PID or IPC, host port, added capability (other than `NET_BIND_SERVICE`), root user, privilege escalation, unconfined seccomp or AppArmor, unmasked `/proc` or sysctls. dinery fills in the safe settings where the agent left them out. The API server's proxies to nodes, services and pods, RBAC writes and PersistentVolume writes are refused under any limits.
- **SSH keys and browser cookies stay on the host.** `dined` makes each SSH login itself, to pinned host keys only ([ssh-keys.md](ssh-keys.md)). A sandbox's Chrome is signed in through a cookie proxy on the host and never holds a cookie value ([browser-profiles.md](browser-profiles.md)).
- **The agent cannot change its own permissions.** Policy lives in `dined` on the host. The guest holds no key and has no route to `dined`. Its only channel, and only when you turn on "Allow agents to start other agents", carries a small fixed set of requests (start, list and talk to its own children), at most 2 levels deep ([delegation.md](delegation.md)).
- **Everything the guest says is untrusted input.** `dined` never runs `git` or other tools on the host in a working tree an agent wrote; host `git` reads checkpoints only as objects in `dined`'s own bare repositories (checked, one ref per bundle, held to a per-sandbox quota), and a files download is streamed from them with the guest's `.gitattributes` turned off and an 8 GiB limit, never unpacked on the host. Every command `dined` runs in a guest has a deadline, so a hostile guest cannot stall checkpoints or pauses for other sandboxes, and session status frames (which a guest can forge) are rate limited, exits included, so they cannot restart an agent or ring its owner's bell without end. In the web app (and the desktop and iPhone apps, which run it) an agent's clipboard write (OSC 52) lands at once only within a second of the owner selecting text by dragging with a mouse or pen in that terminal, never after a key press, a click or a finger's swipe; anything else waits behind a Copy button, and Settings > Appearance can make every write wait or turn them off. Following a link needs a tap, and an image in an agent's answer, a document or a GitHub body loads from another server only when the owner clicks it (until then it is a button naming the server), so the text cannot tell anyone the owner's address or when they read it; a Mermaid diagram's labels keep no image, media or style, and no `%%{init}%%` can bring CSS of its own. The app's service worker keeps only the app itself for offline starts (its page, its build's files and icons), never a document's images, files or `config.json`; each new build drops the last one's cache, and signing out drops it too. Previews run on a separate origin with a key that opens one port for 12 hours.

**What a malicious agent can still do:** use every credential granted to its sandbox, through the placeholder, against that credential's hosts. A GitHub token with access to all your repositories lets the agent push to all of them. Grant narrow credentials: fine-grained tokens on the repositories the agent needs, with an expiry, or the GitHub App connector ([connectors.md](connectors.md)).

### A compromised worker machine

One machine is the control plane: it holds the fleet's credentials, profile, schedules and workflows in one SQLite database. Every other machine is a worker ([control-plane.md](control-plane.md)).

- A worker gets a credential's value only for a sandbox on that worker that the control plane's grant ledger says may hold it. A grant opens only with a proof the worker cannot forge: a request signed by a device's own key (good once, for 10 minutes, for that machine), a run the control plane started itself, or a child agent started by a sandbox the ledger lets start agents (which gets only those of its owner's default credentials that its parent holds too).
- A worker cannot have another machine delete its sandboxes, and cannot redirect AWS connection callbacks after the first registration.
- Every grant, refusal and handout is logged on the control plane (`dine machine grants`).

**What a compromised worker still has:** the credentials of the sandboxes it runs, and the names (not values) of every credential. It can ask the control plane for listing and settings requests in the name of whoever it says asked.

### A stolen backup of a data directory

- On the control plane, every secret value is sealed on its own with XChaCha20-Poly1305 under a 32-byte key, bound to its row, so a value copied into another row does not open.
- What decides where a secret goes is bound to it under the same key: each credential's kind, hosts and headers, the fleet's settings (the mail server the SMTP password goes to among them) and each browser profile's sites. Changed in a copy of the database, the row no longer opens, so a restored backup cannot point a stored token at another host.
- Every private key a machine keeps in its data directory (its iroh identity, the LAN gateway key, TLS keys) is sealed the same way, and one in the clear is refused: a planted identity is never taken.
- Extra release keys for self-update are trusted only from beside the database key (`~/.config/dine/update-keys.pem`), never from the data directory.
- The key is never in the data directory. It is a mode 0600 file at `~/.config/dine/db.key` (or `$DINE_DB_KEY_FILE`); on the control plane systemd reads that file and hands it to `dined` (`LoadCredential=`), so the file is still there. `dined` refuses a key file others can read or one inside the data directory, and refuses a wrong key at start.
- So a copy of `~/.local/share/dine` alone opens no stored credential and cannot connect as the machine. One thing in it is not sealed: cloud access tokens dinery minted, while they are still valid (an open low item in the review). The fleet's Web Push key and the push subscriptions are sealed (`push.sealed`).

**Where it stops:** a backup of the whole home directory holds both the data and the key file. Keep the key apart from your backups (see [self-hosting.md](self-hosting.md#backups)). The key does not protect a running machine: a process running as the same user can read the key file or `dined`'s memory.

### Other attackers dinery considers

| Attacker | Control |
| --- | --- |
| A relay operator or someone on the network | QUIC with TLS 1.3 end to end; relays see only ciphertext and endpoint ids. |
| A lost phone or laptop | `dine revoke <key>` removes it from every machine at the next fleet sync (seconds) and closes its connections. A device cannot add a device by key, create invites, mount host folders or change the relay or update settings, so it cannot widen its own reach. It can let a new device in by the code that device shows; revoking it also removes every device it let in. |
| Another user on the same host | `dined`'s socket is mode 0600 and checks the caller's uid (`SO_PEERCRED`); the data directory is 0700. On a self-hosted relay's host, systemd holds the relay's membership-check port (127.0.0.1:7436) while `dined` restarts, so another local user cannot bind it and answer for `dined` (`relay_daemon::nobody_else_can_answer_the_relays_check_while_dined_restarts`). |
| The host of a separately served web app | It could serve code that steals a device key. Use `dine app`, or a host you control that installs only bundles signed by the release key (`scripts/web-pull.sh`). |
| A compromised dependency | Exact version pins, committed lockfiles, `cargo audit` and `npm audit` in CI, GitHub Actions pinned by commit. |

## Credential handling in short

1. You store a credential once (`dine cred add`, or connect a service in the app). It goes to the control plane and is sealed there.
2. You grant it to a sandbox, per sandbox. An agent started without a chosen list gets only credentials switched on for new agents (`dine cred default NAME on|off`). Stored with `dine cred add` and never switched, a GitHub token (`GH_TOKEN`) and the agents' own sign-in keys count as on; everything else counts as off. `dine cred ls` shows each.
3. The machine running that sandbox fetches only the granted values and holds them in memory (plus a sealed copy, so a restart does not wait for the control plane).
4. The sandbox sees `NAME=<placeholder>`. The host-side proxy swaps the real value into the named header on requests to the granted hosts only.

[internals.md](internals.md#credentials) has the details per kind of credential.

## Updates and signing

- **Installer:** each release's `install.sh` has the SHA-256 of the dinery tarball written into it, and pinned checksums for microsandbox and gVisor. It refuses any download that does not match. See [install.md](install.md#verify-the-download).
- **Self-update** (off by default, `dine update --enable`). `dined` installs only a build whose manifest (`dine-update.json`) carries a valid ECDSA P-256 signature from a key built into the running binary (`crates/dine/release-key.pem`, which holds the project's live release key) or listed in `~/.config/dine/update-keys.pem` (beside the database key). The serial must be higher than the running build's, so an old signed build can never replace a newer one. The tarball's size and SHA-256 must match the signed manifest. A build that fails its health check is rolled back and marked bad for the whole fleet. See [deploy.md](deploy.md).
- **Who can make a signed build.** The private half of the release key is a secret of the repository's `release` GitHub environment, which only the branch `main` may deploy to, so only workflow code as it is on `main` can read it: not a pull request, another branch, or a tag's own workflow. CI signs each passing push to `main` (the `edge` channel); `release-sign.yml`, run from `main`, signs a tagged release (`stable`) only when the tag's commit is on `main` and the files are the ones that tag's `release.yml` run built. Both refuse to sign while the key is still readable outside that environment (`scripts/release-guard.sh`). What this means: **anyone who can push to `main` can ship code to every machine with self-update on**, as with any CI-signed release. Protect `main` (and give the `release` environment required reviewers to approve each signing) in the repository's settings; [deploy.md](deploy.md#the-signing-key) lists them.
- `scripts/release-key.sh` makes the key, keeps the private half only as that environment's secret and sets the environment to `main` only; [deploy.md](deploy.md#rotating-the-key) explains rotation.
- **The short install command** serves the newest release's `install.sh` only when that release's tag is on `main` (`scripts/site-installer.sh`). A release's own files on GitHub are as trustworthy as the repository's writers: a person who can edit releases can replace them, so install from the short command, or check `gh attestation verify` as [deploy.md](deploy.md#releasing-a-version) shows.

## No telemetry

dinery sends no usage data anywhere. Besides iroh traffic to relays and peers and what your agents do, `dined` contacts: browsers' push services for Web Push (payload encrypted per RFC 8291), GitHub for the update check when self-update is on, for people's pictures and for GitHub notifications when GitHub is connected, Docker Hub for the gVisor base image, your mail server when email is set up, the services you connect, and, on `dine relay enable`, GitHub and Let's Encrypt.

## Known limits

The [security model](security-model.md#known-limits) lists the design's limits. Beyond those:

- Work moved out of a sandbox (`dine pull`, Resume on my computer; [work-handoff.md](work-handoff.md)) is the sandbox's: its code and its conversation are as trustworthy as a stranger's pull request. The pack runs no git hook and refuses, unless `--trust-config`, files that make tools run commands or take instructions, links out of the repository and files the clone ignores, but a build script or a test can still run what the agent wrote. A resumed conversation is taken by your Claude Code as its own history, with your computer's sign-ins and reach: read the changes first and resume with permission prompts on. Secrets are masked in the conversation by what dinery recognizes (the sandbox's stored credentials, credential names, known token formats); a token minted for the sandbox that is not a stored credential, or a secret in an unknown format, is only caught by its look. The code itself is not scrubbed.
- Open low-severity items (for example GitHub App installation tokens are not yet narrowed per sandbox, minted cloud tokens are stored unsealed while they live) are listed in the [review](notes/security-review-2026-11.md#open-low).
