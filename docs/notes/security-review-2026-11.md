# Security and robustness review, November 2026

Scope: what touches credentials, network exposure, auth and the fleet, added on `main` up to 2026-11-26. Read against the owner's rules: no credential material inside a sandbox, ever; no public port beyond the relay; a dined restart never takes down the relay, credentials or running agents.

Threat models: an attacker on the internet, a malicious agent inside a sandbox, a compromised worker, a stolen backup of a data directory.

How it was done: each area was read by a reviewer who did not build it, and each finding below was checked against the code at the line given (commit `d76ae32`). "Proof" names the test that fails without the fix. Findings not fixed say why and what the fix is.

Open now, 2026-11-27: A1 (High), the account-wide GitHub token in sandboxes, which is the owner's to replace (see the audit section), and the low items. Every other high and medium finding is fixed.

## Fixed

| # | Severity | Finding | Fix | Proof |
|---|---|---|---|---|
| 1 | High | dined fronted port 443 and piped every relay connection through itself | see below | `tests/relay_host.rs`, `tests/aws_connect_daemon.rs` |
| 2 | High | AWS proxy let credential calls through when disguised by letter case | `15c7ac0` | `tests/aws_proxy.rs` `a_credential_call_disguised_by_letter_case_is_refused` |
| 3 | High | A credential with no header listed was swapped into any header, which hosts echo back | `d56450d` | `tests/policy.rs` `a_real_value_never_goes_into_just_any_header` |
| 4 | Medium | Any machine could make any other delete sandboxes (`RunCleanup`) | `d76ae32` | `tests/control_plane.rs` `a_worker_cannot_have_another_machine_remove_its_sandboxes` |
| 5 | High | A compromised worker could read every credential of the fleet | `2a10722` | `tests/control_plane.rs` `a_worker_cannot_fetch_a_credential_no_sandbox_on_it_holds` |
| 6 | High | A stolen backup of a data directory led to every credential | `7f2c9d3`, `7a76345` | `tests/sealed_data.rs` |
| A3 | Medium | LAN-open took connections without the proxy's secret with no end | `5940840` | `lan_open.rs` `a_proxy_that_never_proves_itself_is_taken_for_three_days_only` |

### 1. High: every dined restart took the fleet relay down (fixed)

Before: on the relay's host, dined bound `[::]:443`, moved iroh-relay to `127.0.0.1:7444`, and passed each relay connection through its own process (`connect_callback.rs` `serve`, `copy_bidirectional`). Every deploy, crash or restart of dined closed every open relay connection, and new ones were refused until dined bound 443 again. A dined that kept failing to start left the relay unreachable, since its config still said 127.0.0.1:7444. The docs said so themselves ("the relay's port now depends on dined being up").

A first fix (`d49abb7`) put a front process of dine's on 443 with iroh-relay behind it. Live on the relay's host, `dine relay enable` then rewrote the relay's config to 127.0.0.1:7444 and reinstalled the relay binary, which lost its `CAP_NET_BIND_SERVICE` file capability; iroh-relay crash-looped on port 80 ("Permission denied"), nothing held 443, and the fleet's machines lost each other for about 5 minutes.

Now: port 443 is iroh-relay's, always; nothing stands in front of it. Connect AWS's callback is `dine-connect-callback.service`, a process of its own on TCP 7843 run from a copy of dine, which never goes through dined: it leaves each call in an inbox that dined empties, so a report made while dined is down is kept and connects once dined is back. `dine relay enable` keeps an unchanged relay binary as it is (capability included), never puts in place a build that may not bind ports 80 and 443 (it stops with the `sudo ... allow-ports` command, nothing written or restarted), restarts the relay only when its binary or config changed, and removes a front an earlier dine installed. dined never starts, stops or rewrites the relay. Proof: `tests/relay_host.rs` (`enable_never_leaves_the_relay_unable_to_bind_its_ports`, `enable_again_with_nothing_new_leaves_the_running_relay_alone`, `a_dined_restart_never_touches_the_relay`, `enable_keeps_443_for_the_relay_and_runs_the_callback_on_its_own`) and `tests/aws_connect_daemon.rs` (`a_report_made_while_dined_is_down_connects_once_dined_is_back`). These check what dine asks of systemd and the files it writes; no test runs a real iroh-relay.

Trade-off: TCP 7843 is a second public port on the relay's host. The stack's reporter takes the port from the callback URL, so the hosted template is unchanged.

### 2. High: an agent could mint new AWS keys through the SigV4 proxy (fixed)

`aws_proxy.rs:700-725` read a query call's `Action` from the body only when `Content-Type` started with exactly `application/x-www-form-urlencoded`, and only from a parameter spelled exactly `Action`. `hands_back_credentials` (`aws_proxy.rs:220`) refused a call with no action only for STS. AWS's own parser accepts any case, so `POST /` to `iam` with `Content-Type: Application/X-WWW-Form-Urlencoded` (or `action=CreateAccessKey`) was re-signed with the real keys, and IAM's answer carried a new access key and secret into the sandbox. Now the body's Action is read whatever the content type, its name in any case, and a call with no readable action to a service that has credential-returning actions is refused.

### 3. High: a GitHub token could be read back from GitHub's error message (fixed)

The `github`, `anthropic`, `claude`, `openai`, `amp` and `copilot` presets (`presets.rs:186`), and custom credentials saved without a header, had an empty header list, which dine passed to msb as `headers=*` (`policy.rs:807`): swap the real value into any header. GitHub quotes a bad `X-GitHub-Api-Version` value back in its 400 answer, so `curl -H "X-GitHub-Api-Version: $GH_TOKEN" https://api.github.com/` returned the real token to the sandbox. Now each preset names its header (Authorization, or x-api-key for anthropic) and a credential saved without one takes its kind's, else Authorization (`policy.rs` `swap_headers`); dine never emits `headers=*`. The header for `amp` (Authorization) is not verified against ampcode.com.

### 4. Medium: any machine could make another delete its sandboxes (fixed)

`authz.rs:217` accepted `RunStart`, `RunCheck` and `RunCleanup` from any fleet machine, and `run_cleanup` (`daemon/schedule.rs:602`) removed every workspace named, VM and checkpoints included. A compromised worker could delete every sandbox of the fleet, the control plane's too. Now only the control plane's key may send them (`daemon/control.rs` `sent_by_control_plane`).

## Found open, high (now fixed)

### 5. A compromised worker could read every credential of the fleet (fixed)

Before: `CpCredentials` (`authz.rs:200`) answered any machine with the value of whatever credential it named; `names: None` listed them all.

Now the control plane keeps a grant ledger (`grants.rs`, `daemon/grants.rs`): for each sandbox on each worker, the credentials and Chrome profiles it may hold. A worker asking for values names the sandbox and gets only what the ledger holds for that sandbox on its own key. A grant opens only with a proof the worker cannot make:
- a request a device signed with its own key (the app's, or the sign-in gateway's for the signed-in person): Ed25519 over the target machine, the time, a nonce and the exact request, good for 10 minutes, once. The control plane checks the signer is a device of the fleet and checks the request again with the signer's rights;
- an offer the control plane recorded itself before it sent a schedule's or workflow's `RunStart`;
- a child of a sandbox there that the ledger says may start agents (its owner's defaults only).

`CpAwsSign` signs only for an account a sandbox of the asking machine holds; `CpChromeProfileGet` only for a profile that sandbox was given. `CpCallbackRegister` is kept by the first machine that registered (the relay's host); another machine cannot move it. Every grant, refusal, handout and narrowing is in the audit log (`dine machine grants`). Workers in the fleet at the upgrade report their sandboxes' grants once; a report never widens a proved grant.

What changed for the owner: `dine new --cred` and `dine policy grant` on a worker's own command line are refused (its socket proves nothing), and an agent started there gets no default credentials. Grant from the app, or on the control plane.

Proof (`tests/control_plane.rs`):
- `a_worker_cannot_fetch_a_credential_no_sandbox_on_it_holds`: with the worker's own key, asking by name, for an unknown sandbox, with a proof it signed itself, and replaying a device's proof all hand out no value; a device-signed start gets exactly its one credential.
- `a_run_started_on_a_worker_holds_its_credentials_and_the_worker_cannot_import_grants`.
- `a_worker_cannot_have_an_account_it_holds_nowhere_sign_a_call`.
- `tests/gateway.rs` `a_grant_the_gateway_passes_on_is_signed_for_the_person_and_the_machine`: not for another machine, not once changed, not after 10 minutes.

What it leaves: a compromised worker holds the credentials of the sandboxes it runs, and lists credential names. `ToControlPlane` still takes the worker's word for who asked for listing and settings requests (not values). A worker compromised before its one report at the upgrade can report more than its sandboxes held.

### 6. A stolen backup of a data directory led to every credential (fixed)

Before: the machine's iroh secret key was in plain text at `<data>/identity` (`net.rs:60`); with it an attacker passed the relay's access check and connected as that machine, and finding 5 then gave every credential. The LAN gateway's key, `service-key`, `chrome-proxy-key` and the TLS keys were also in the clear in the data directory.

Now every one of them is sealed under the database key, which is never in the data directory (`state/sealed.rs`): a file starts with `dine-sealed/1`, then XChaCha20-Poly1305 bound to its path. One an older dine left in the clear is sealed in place once the new build has run 15 minutes, past any rollback of the update (`a_new_build_leaves_the_clear_identity_readable_while_an_update_could_still_go_back`). dined started on a copy of the data directory without the key refuses, saying the identity cannot be opened and how to restore or start as a new machine; the other keys, if another key sealed them, are made again and the old file kept aside. Restore is documented in `docs/deploy.md` ("Backing up and restoring a machine"). With #5, a stolen identity with its key yields only that machine's sandboxes' credentials.

Proof (`tests/sealed_data.rs`):
- `every_private_key_in_the_data_directory_is_sealed_and_opens_only_with_the_key`: after a sandbox ran with services and the LAN gateway, each key file is sealed, holds no part of its key, opens with the key, and not with another.
- `a_copied_data_directory_starts_as_the_machine_only_with_its_key`: the copy alone is refused; with the key file back it starts as the same machine.
- `an_identity_left_in_the_clear_is_sealed_in_place`.
- `tests/control_plane.rs` `a_handover_that_cannot_read_the_old_database_deletes_nothing_and_says_so`: a control plane back without its key refuses, deletes nothing, and finishes the handover once the key is back.

Left as is: the key is a 0600 file in `~/.config/dine` unless systemd hands it over, so a backup of the whole home directory still holds both. dine does not set up `LoadCredentialEncrypted=` (TPM2 or the host key) for it; `docs/deploy.md` says how, untried on the fleet's hosts. A worker losing its key must join again (the design said it would make a new identity on its own; dined refuses instead, so a missing key file never silently turns a machine into a stranger).

### 7. Chrome profile cookies were inside the sandbox (fixed)

Before: `daemon/chrome.rs` unpacked `Default/Cookies` and local storage into the guest, sealed with Chrome's fixed public key, so an agent could read and decrypt every session cookie.

Now no cookie of a profile, and no local storage, enters an agent's sandbox. The machine holds the cookies in memory and serves a cookie proxy per Chrome on guest ports 7485 to 7489, carried over the sandbox's services pipe. Chrome gets a PAC file that sends the profile's sites to it. The proxy:
- ends TLS with certificates made under a machine key that only that Chrome accepts (SPKI pin flag);
- connects on to the site with TLS checked against the public roots;
- adds cookies by the browser's rules, including SameSite from `Sec-Fetch-*`;
- keeps and strips every `Set-Cookie`;
- masks cookie values out of answers.

Sites the sandbox's network blocks are not proxied. Proof:
- `tests/cookie_proxy.rs` `chrome_is_signed_in_through_the_proxy_and_never_holds_a_cookie_value`: a real Chromium is signed in, the site rotates its session, the page shows stars, and Chrome's own database holds neither value.
- `a_site_the_sandboxs_network_blocks_is_never_proxied`.
- `tests/cookie_jar.rs`: the browser's matching rules.
- `tests/chrome_profiles.rs`: the guest holds no cookie or local storage, saves merge, a dined restart holds the profiles again.

Left as is: a sign-in sandbox, where the person signs in themselves and no agent runs, holds the cookies it makes while open. Sites that keep a sign-in in local storage are signed out in agents' Chromes. A page's script cannot read its own sign-in cookie.

## Found open, medium (now fixed)

### 8. GCP, Azure and Cloudflare tokens reached APIs that mint credentials (fixed)

Before: the GCP token was swapped into any request to `*.googleapis.com`, Azure tokens to Resource Manager and Graph, and Cloudflare's to `api.cloudflare.com`, with nothing filtering paths, so `generateAccessToken`, service account keys, ARM `listKeys`, Graph `addPassword` or Cloudflare `POST /user/tokens` handed the sandbox new real credentials.

Now:
- **GCP:** a sandbox holding a Google token is denied `iamcredentials.googleapis.com`, `iam.googleapis.com` and `sts.googleapis.com` by name, before any allow rule (`policy::minting_hosts`). Managing service accounts and IAM roles from a sandbox no longer works.
- **Azure Resource Manager, Graph and Cloudflare:** these go through dine's API guard (`api_guard.rs`), not msb. The guest names the hosts `127.0.0.1` and trusts the guard's CA (its key dropped once it signed the one certificate). msb is given no rule for them, so a call finding its own way out carries only the placeholder. The guard:
  - puts the token in;
  - refuses key, secret and credential listing, regenerating keys, publishing credentials, federated identity credentials, Graph `addPassword` and `addKey`, bodies setting `passwordCredentials` or `keyCredentials`, temporary access passes, and new or rolled Cloudflare API and service tokens;
  - masks the token out of answers.

Proof:
- `tests/policy.rs` `a_sandbox_holding_a_google_token_cannot_reach_the_apis_that_mint_credentials`.
- `tests/api_guard.rs`: the token goes in and is never seen; 13 minting calls are refused before they leave; reads pass.
- `tests/api_guard_sandbox.rs`: a sandbox's `/etc/hosts`, CA and msb rules, and a refused `POST /user/tokens` through its port 443.

Left as is:
- Key Vault and storage tokens still reach their data. Reading a secret from Key Vault is what that grant is for.
- A guest whose ports under 1024 stay privileged after dine lowers the start to 443 does not get the guard; its calls to those hosts then fail, and none carries the real token.

### 9. The AWS deny list missed calls that return credentials (fixed)

Now refused:
- `ec2:CreateKeyPair` and `GetPasswordData`;
- `ec2-instance-connect:SendSSHPublicKey` and the serial console's;
- `ssm:StartSession`;
- `ssm:GetParameter`, `GetParameters`, `GetParametersByPath` and `GetParameterHistory` with decryption, or with a body dine cannot read;
- `iam:UploadSSHPublicKey`;
- `iot:CreateKeysAndCertificate` and `CreateProvisioningClaim`;
- an EC2 call naming no action.

Calls that run code (`ssm:SendCommand`, `lambda:Invoke`) can print another role's credentials. Every AWS answer but an S3 object is now read whole and has its credentials masked, keeping its length: secret keys, session tokens, key material, private keys and password fields, in JSON, JSON inside a JSON string, XML, `KEY=value` and ini form, and PEM private key bodies (`scrub::mask_credentials`). Ids and the rest stay. An S3 object is the bucket's data and is streamed as it is.

An account can be limited to some actions (`dine cloud add aws --action 's3:Get*' --action sqs:SendMessage`): any other call, and any call naming no action dine can read, is refused.

Proof: `tests/aws_proxy.rs`:
- `more_calls_that_hand_back_credentials_are_refused`;
- `credentials_in_an_answer_are_masked`;
- `an_account_limited_to_some_actions_allows_only_those`.

Left as is: a deny list cannot know what AWS adds later. An account given to an agent that must never reach a new credential-returning call should get an `--action` allow list.

### 10. Kubernetes: the Secret block was undone by what the grant allows (fixed in the proxy)

Before: with a grant that is not read-only, an agent could create a pod mounting a Secret or a service account token and read its logs, or exec into a pod and read its token.

Now, under any limits, the proxy refuses:
- `exec`, `attach` and ephemeral containers on pods;
- any workload an agent creates, replaces or patches (pods, replication controllers, pod templates, deployments, stateful sets, daemon sets, replica sets, jobs, cron jobs) whose pod spec mounts a Secret or a projected service account token, reads a Secret into its environment, or turns the token mount on;
- a JSON patch to a workload's containers, volumes, service account or token mount.

Every pod spec an agent writes goes on with `automountServiceAccountToken: false`, so an image it chose never runs holding a token. Proof: `tests/kube_proxy.rs` `workloads_never_bring_a_secret_or_a_token_into_reach`.

Left to the cluster:
- logs of pods the agent did not make, which may print what their own app holds;
- RBAC escalation, such as binding a role to oneself.

A dedicated ServiceAccount whose RBAC can neither read Secrets nor bind roles closes those.

### 11. Brokered credentials stopped when a worker restarted while the control plane was away (fixed)

Before: a worker kept its sandboxes' credentials in memory only. After a restart, the kube, Postgres, AWS, GCP and Azure proxies refused with "try again in a moment" until the control plane answered.

Now the worker also keeps them in `held.sealed` in its data directory, sealed (XChaCha20-Poly1305) under the database key, which is never in the data directory. At start it holds them from there at once. It loads them again from the control plane as soon as it answers.

Proof:
- `tests/restart_invariants.rs` `restarts_while_the_control_plane_is_unreachable_leave_every_agent_undisturbed`: the services answer after each restart, before the control plane is back.
- `tests/control_plane.rs` `with_the_control_plane_down_a_restarted_worker_still_serves_its_sandboxes`: a call goes through, the copy holds no readable token, and without a copy the call is told why.

Left as is: a minted token in the copy may expire before the control plane answers. The worker then serves it as msb would, and the cloud refuses it.

### 12. LAN-open: anyone who reached port 7435 named themselves any user (fixed)

Before: with `--lan-open`, dined took `X-Auth-Request-Email` from any client that reached `0.0.0.0:7435` with an allowed `Origin`. Any host on the LAN, or another local user, got an owner's rights. With no users listed, the first email became owner, and a profile that could not be read counted as empty.

Now:
- **Proxy proof:** every connection must carry `X-Dine-Proxy-Secret`, the secret the sign-in proxy adds. dined refuses any other connection with 403, comparing in constant time. dined makes the secret at its first LAN-open start in `~/.config/dine/lan-proxy-secret`, beside the database key and never in the data directory; `DINE_LAN_PROXY_SECRET` overrides it. `docs/users.md` gives an example proxy setup.
- **Unreadable profile:** a control plane whose saved profile cannot be read lets nobody in and writes nothing over it.

Proof:
- `tests/lan_open.rs` `list_watch_and_the_origin_rule`: no secret, a guess, or one character short are each refused.
- `tests/lan_users.rs` `an_unreadable_profile_lets_nobody_in_and_is_not_overwritten`.

Deploying this changes the owner's setup: until the proxy adds the header, the web app's connections to port 7435 are refused. `DINE_LAN_TRUST_NETWORK=1` keeps the old behavior, with a warning at every start, for a setup with no proxy.

### 13. Anyone on the internet could stop Connect AWS from finishing (fixed)

Before: 30 calls a minute for all callers together, and a reporter that never retried, so 30 junk calls a minute failed the real stack.

Now:
- The limit is per caller address.
- A full inbox answers 503, not 403.
- The template's reporter tries again on a 429, a 5xx, or a connection that could not be made or was dropped, backing off from 1 s to 8 s for at most 30 s, then always answers CloudFormation within the function's minute.
- `ConnectCode` is `NoEcho`, so nobody who reads the stack sees the code.

Proof:
- `tests/connect_callback.rs` `one_callers_flood_never_turns_another_away`;
- `tests/rolesanywhere.rs` `the_reporter_tries_again_while_the_callback_is_busy`.

After upgrading, run `scripts/publish-aws-template.sh` again: Connect AWS says so, since the template changed.

### 14. A control plane restart during the AWS check strands the connection (fixed)

The callback marked the code used ("verifying") and ran the session check as an in-memory task; a restart in that window left the entry "verifying" forever. Now the stack's trust anchor, profile and role are kept with the entry, and the control plane checks the session again at startup for every entry left "verifying" (one from an older dine, with nothing kept, is marked failed with what to do). Proof: `tests/aws_connect_daemon.rs` `a_control_plane_restart_during_the_aws_check_still_connects`.

## Open, low

- **Any machine could redirect where AWS stacks report** (fixed with #5): `CpCallbackRegister` is now kept by the first machine that registers, the relay's host, which re-registers every 5 minutes; another machine is refused. A worker compromised before the relay's host first registered could still take it.
- **The hosted template is checked once.** `AwsConnectBegin` compares the stored hash, not what is hosted now; a deleted bucket's predictable name could be re-created by someone else. Fix: re-fetch and check on each begin; pass `--expected-bucket-owner` in `scripts/publish-aws-template.sh`.
- **The connect code is in the quick-create URL.** `ConnectCode` is now `NoEcho` in the stack (fixed with #13), but whoever sees the link can still race the real stack within the hour. Fix: show the connected account id for the owner to confirm.
- **Connect AWS's pending list is changed without a lock** (`aws_connect.rs` read, change, write), so two calls at once can both see a code as unused. Fix: one mutex or transaction around each change.
- **Minted cloud tokens are stored unsealed** in the readable `meta` column (`state/db.rs`); a backup taken within a token's lifetime holds live tokens. Fix: move `minted` into the sealed secret.
- **A person's credential tag is 32 bits** (`scope.rs:15`); about 2^32 hashes find another listed email with the same tag. Fix: 128 bits, or store the owner's email.
- **Another local user can answer the relay's access check while dined restarts**, by binding 127.0.0.1:7436 first and saying yes to everyone. Fixed: `dine-relay-access.socket` holds the port (`relay_daemon::nobody_else_can_answer_the_relays_check_while_dined_restarts`, [exposure](../design/exposure.md)).
- **The SSH broker leaves `~C` escapes on** (`ssh_broker.rs:385`, `-tt`); OpenSSH before 9.2 allows runtime forwards through it. Fix: `-o EscapeChar=none`.
- **Postgres answers a cleartext password request under `sslmode=require`** (`pg_proxy.rs:726`) without checking the server certificate; a man in the middle reads the password. The default `verify-full` is not affected. Fix: refuse cleartext and md5 unless `verify-full`.
- **GitHub App installation tokens are not narrowed** (fixed): each token is minted with `permissions` (no `workflows` unless the owner allows it on a connection) and, on a connection the owner limited (`dine connect github limit --repo`), `repositories`. A second connection on the same installation (`--as`) gives other sandboxes other limits. A new agent gets the connection limited to the repositories it starts on, worked out on the control plane from the signed request (`tests/github_limit_daemon.rs`). Proof: `tests/github_app.rs` `a_token_cannot_edit_workflows_unless_the_connection_allows_it`, `tests/github_app_daemon.rs` `the_owner_limits_a_connection_to_repositories_and_allows_workflow_edits_on_a_copy`. Still open: what the token can do starts existing workflows with their secrets (a push, a pull request, a tag, a dispatch, a comment; [connectors](../connectors.md#github)). Not verified on GitHub: whether its workflow check applies to a new branch pointing at an existing commit whose workflow files differ.

## Attacker's-view audit of the deployed fleet, 2026-11-27

Vantage: an agent inside a dine sandbox on the fleet, the "malicious agent" threat model. Non-destructive checks only: no writes, no floods, no production data, the real GitHub token never read (only its placeholder used). The sandbox's egress reaches only public hosts on ports 80 and 443, so the LAN (machine-a, 192.0.2.10), the relay host's port 7843 and its loopback access check could not be reached from here; those are under "Not probed" with the checks to run from a machine that can.

Ranked by severity:

| # | Severity | Finding | State |
|---|---|---|---|
| A1 | High | The sandbox's GitHub credential is an account-wide classic token | open: the owner's token, see below |
| A2 | Medium | A compromised worker could read every credential (#5) | fixed above |
| A3 | Medium | LAN-open took connections without the proxy's secret for as long as the proxy never sent it | fixed: 3 days at most |
| A4 | Low | A worker could move the Connect AWS callback | fixed with #5 |
| A5 | Low | The SSH broker left OpenSSH's `~C` escape on | fixed |
| A6 | Low | Postgres answers a cleartext password request under `sslmode=require` | open, as listed above |

**A1. High: an agent can act as the owner on every GitHub repository.** The GitHub credential given to this sandbox is a classic personal access token of the owner's account with `repo, workflow, write:packages, gist, project, read:org` and no expiry. dine keeps the value out of the sandbox (only the `Authorization` header to GitHub gets it), but the placeholder is enough to use it, so any code in the sandbox can push to, rewrite the workflows of, or publish packages from every repository the owner can reach, and create public gists. Proof: `curl -sD- -o/dev/null -H "Authorization: Bearer $GH_TOKEN" https://api.github.com/user` answered `X-OAuth-Scopes: gist, project, read:org, repo, workflow, write:packages` and no `github-authentication-token-expiration`. Fix (the owner's, not code): connect GitHub through the fleet's GitHub App limited to the repositories agents work on, or a fine-grained token on those repositories with contents and pull requests only, with an expiry; revoke the classic token. dine shows a token's scopes and expiry in its credential list (`identity.rs`). The code side, narrowing App installation tokens per sandbox, is the open low item above.

**A3. Medium: LAN-open's unproven window had no end.** `lan_open.rs` took a connection without `X-Dine-Proxy-Secret`, warning, until the proxy first sent the right one, so that an upgrade never locks the owner out. If the proxy was never set up, anyone on the LAN who reached port 7435 could name themselves any person, for good. Now that lasts at most 3 days from the first such connection (`lan-proxy-unproven-since` beside the secret), then every connection without the secret is refused; the owner's warning says so. Proof: `lan_open.rs` `a_proxy_that_never_proves_itself_is_taken_for_three_days_only`. Whether machine-a's proxy has proven itself (in which case this window is already closed there) was not checked: no path to the LAN from the sandbox.

**A5. Low: the SSH broker's escape character.** `ssh_broker.rs` now passes `-o EscapeChar=none` (checked with `ssh -G`: `escapechar none`). No test: the option is a constant, and the sshd tests do not run without OpenSSH's server.

Checked live and sound:
- Egress: `169.254.169.254`, `192.0.2.10`, the host (`172.16.0.61`, any port) all answered `network_policy_denied`; only public hosts on 80 and 443 are reached; other ports (relay.example.com:7843 and :80, example.com:8080) get nothing.
- GitHub header scoping (#3): the placeholder in `X-GitHub-Api-Version` gets 401 and no echo; only `Authorization` carries the token.
- relay.example.com:443 is iroh-relay itself, TLS 1.3 (`TLS_AES_256_GCM_SHA384`), nothing in front (#1).
- Delegation off in this sandbox (`dine ls` refused); the services pipe sockets are 0600 and reset on garbage.
- This sandbox holds no AWS, GCP, Azure, Kubernetes, Postgres, SSH or Chrome credential, so those proxies were read, not exercised.

Not probed, and the checks to run from a host on the LAN or the internet:
- machine-a from the LAN: `nmap -sT -p- --max-rate 100 192.0.2.10`; `curl -sk -H 'Origin: https://dine.example.com' -H 'X-Auth-Request-Email: alice@example.com' http://192.0.2.10:7435/` (must be 403); the same through `https://dine.example.com` without a sign-in (must redirect to the sign-in); `testssl.sh dine.example.com`.
- Port 7843 on relay.example.com: `openssl s_client -connect relay.example.com:7843 -alpn dine-connect/1` (the certificate's SHA-256 must be the pin the control plane registered); one `POST` with a junk code (must be refused, nothing echoed).
- The relay's access check with a key that is not in the fleet: an iroh client with a fresh key must be refused at relay.example.com. Now every unknown key is refused, the first one too (`relay_live::strangers_cannot_use_the_fleets_relay_even_between_themselves`); before, 16 per 10 minutes got on.
- `dine.example.com` does not resolve from the sandbox's resolver.

## Checked and sound

- Sealing: XChaCha20-Poly1305, a random 24-byte nonce per seal, each value bound to its row and name, a key-check row; the key file must be 0600 and outside the data directory.
- File modes: `state.db`, identity and private files 0600, data subdirectories 0700, the API socket 0600 in a 0700 directory.
- The relay access check fails closed and listens on loopback only.
- Pairing codes: 128 bits, stored as hashes, constant-time compare, all thrown away after 5 wrong guesses, 10 minutes.
- LAN-open from browsers: exact Origin allow list, a missing Origin refused.
- `StateExport`, `StateBlob` and `StateRelease` answer only the control plane's key.
- No credential handover between an old and a new dined: workers fetch again from the control plane and msb holds the swaps.
- Updates: signed manifest against pinned keys, serial must increase, tarball checksum checked.
- Connect AWS codes: 32 random bytes, stored as SHA-256, constant-time compare, one hour, used once (but see the lock above). The role trusts only this stack's trust anchor and the certificate's CN. The Roles Anywhere CA key is dropped after issuing its one certificate. The certificate key stays on the control plane.
- GitHub manifest flow: 32-byte state, used once, tied to who began it, 10 minutes; webhook off; installation ids checked with GitHub.
- Proxies are reached only through each sandbox's own `msb exec` pipe, not a host or LAN listener; placeholders and dummy keys are per sandbox and credential.
- AWS proxy: signatures checked in constant time with the dummy secret; presigned URLs, SigV4a and chunk-signed uploads refused; the target host is always `{service}.{region}.amazonaws.com`; the real keys masked out of answers.
- GCP metadata and Azure identity endpoints hand out placeholders only.
- Kubernetes proxy: impersonation headers refused; exec and attach refused always; read-only also blocks port-forward and proxy.
- Postgres proxy: user, database and host come from the credential; only allow-listed startup parameters pass.
- SSH agent: signs only userauth requests bound to a pinned host key.

## Not verified

- msb's internals: whether hosts match by SNI or Host, how IP literals and wildcards (`*.grafana.net`, which anyone can register a stack under) match, and whether answers are scrubbed of real values.
- Whether `api.anthropic.com` or `api.openai.com` echo header values after a successful sign-in.
- AWS's parser accepting a mixed-case content type and a lowercase `action` was probed by a reviewer against STS only, not IAM, and not re-run for this document; the fix refuses either way.
- GitHub quoting a bad `X-GitHub-Api-Version` value was probed by a reviewer with a junk value, not a real token, and not re-run for this document; the fix holds whichever host echoes.
