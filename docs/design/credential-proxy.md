# Credentials for gVisor sandboxes: microsandbox's own proxy, run by dine

Status: design, being built behind `DINE_GVISOR_CREDS=1` (see [Slices](#slices)). Without the flag nothing changes: gVisor sandboxes are refused every credential, as before.

## Goal

A gVisor sandbox (a Linux machine without KVM) gets credentials the same safe way a microVM does: the sandbox holds a placeholder, and a proxy on the host puts the real value into the credential's own header, on requests to the credential's own hosts only. Today that swap is done by microsandbox's TLS proxy, which gVisor sandboxes do not have, so `policy::gvisor_check` refuses every credential.

Sprites (Fly.io, [sprites.md](sprites.md#credentials)) need the same piece. They are out of scope here; see [Sprites later](#sprites-later).

## Choosing the proxy

### First choice, and the one taken: microsandbox's own

The swap on microVMs is microsandbox's code, which dine already trusts with every credential. It lives in microsandbox's network crate (`crates/network/lib/engine/secrets/handler.rs` for the swap, `engine/tls/proxy.rs` for ending TLS), published on crates.io as [`microsandbox-network`](https://crates.io/crates/microsandbox-network), Apache-2.0, at the same version dine installs (0.7.15).

**Can it be separated from msb?** The swap and TLS modules on their own are private to the crate (`pub(crate)`), and are driven by its user-space TCP/IP stack. But the whole network engine is public: `SmoltcpNetwork::new(config)` takes Ethernet frames in and gives Ethernet frames out (`take_backend()`, a `NetBackend` with `write_frame` and `read_frame`), and the config carries the same secret rules dine hands msb today (`SecretEntry`: the value, the placeholder, the allowed hosts, the header names, where the placeholder may pass unchanged). It also exposes the CA the guest must trust (`ca_cert_pem`) and live secret rotation (`secrets_handle`). msb's own binary has no mode that runs only the network; the engine is created inside its VM runner. So dine runs the engine itself, in a small program of its own, and feeds it a gVisor sandbox's frames.

**Measured (2026-12-17, in a sandbox with no KVM and no root):**

- A 60-line program on `microsandbox-network =0.7.15` builds with no system libraries (cmake and a C compiler for its C dependencies).
- Given an `AF_PACKET` socket on one end of a veth pair whose other end is a network namespace's only interface, and with that namespace's address, MAC and route taken from the engine (`guest_bootstrap_network`), traffic flows.
- With a real `runsc` (release-20261102.0, the version dine pins) running a container in that namespace: `curl --cacert <engine CA> -H "Authorization: Bearer $PH" -H "X-Other: $PH" https://httpbin.org/headers` came back with `Authorization: Bearer <real value>` and `X-Other: $PH`; the same request to `postman-echo.com` (not the secret's host) came back with the placeholder unchanged.
- From that namespace, HTTP to `169.254.169.254`, `10.0.0.1`, `192.168.1.1` and the host's own gateway got the engine's own `403`; DNS to any server on port 53 was answered by the engine.
- The engine turns on rustls with both crypto back-ends (its `tokio-rustls` default features add `aws-lc-rs` beside the `ring` it asks for). The first run panicked: "Could not automatically determine the process-level CryptoProvider". A program using it must install one. In dine's own binary that would change every place dine builds a TLS config without naming a provider. The engine also brings about 140 crates dine does not have, among them microsandbox's VMM crates (`msb_krun*`, for the `NetBackend` trait) and C libraries (`aws-lc-sys`, `zstd-sys`, `bzip2-sys`).

**So:** the engine runs in its own binary, `dine-net`, in its own Cargo workspace (`crates/dine-net`, its own `Cargo.lock`), so none of it reaches the `dine` binary or its dependency tree. It ships next to `dine` and `dine-guest`.

### The others, for the record

Checked on 2026-12-17, and not needed once microsandbox's own engine fits. dine already has its gVisor backend; only the credential proxy was missing, so the measure was what fills that gap, not what replaces the backend.

| Candidate | Licence, upkeep | Why not |
| --- | --- | --- |
| [superfly/tokenizer](https://github.com/superfly/tokenizer) | Apache-2.0 (the licence file is there now), Go, last commit 2026-11-30, no tagged releases, 2 past advisories (GHSA-f28g-86hc-823q, GO-2023-1914). | The client must send a **sealed copy of the secret** in a `Proxy-Tokenizer` header over plain `http://` to the proxy. The sealed blob is a usable credential for anyone who reaches the proxy with it, which breaks dine's rule that nothing credential-like enters a sandbox, and `gh`, `git` and the agents would all need changing. |
| [mitmproxy](https://github.com/mitmproxy/mitmproxy) | MIT, Python, very active, 11 advisories in OSV (request smuggling among them). | Workable with a script, but a second swap implementation with different rules from msb's, plus a Python runtime as root on every gVisor host. |
| [Envoy](https://www.envoyproxy.io/docs/envoy/latest/configuration/http/http_filters/credential_injector_filter) `credential_injector` | Apache-2.0, C++, very active. | Injects a configured value into `Authorization` whatever the request carried; does not replace a placeholder, covers one header. Needs certificates made in advance per host and per-sandbox listeners through xDS. |
| Squid `ssl-bump` | GPL-2.0, C++, maintained; a long record of memory-safety bugs (43 Ubuntu 22.04 advisories in OSV; the 2023 audit that listed 35 issues). | Can add or remove a header, not replace part of one (needs ICAP or eCAP). |
| [agvisor](https://github.com/cr-sbarbouche/agvisor) | MIT (on GitHub; PyPI lists none), Python, 0.3.0 of 2026-12-12, one author. | A whole gVisor wrapper over the `docker` CLI, which dine's own backend already is. Its allowlist and injection proxy runs under `runc`, outside gVisor, parsing the sandbox's bytes, with the credentials in that container's environment; the sandbox reaches it as `HTTPS_PROXY`, so code that ignores the variable simply has no network. |
| mitmproxy placeholder swap, as in [discord-ai-agent PR 497](https://github.com/Slokh/discord-ai-agent/pull/497) (after paradigmxyz/centaur's iron-proxy) | Merged 2026-10-19. | The same pattern as here (swap only inside verified TLS to the matching host, private addresses refused, the sandbox's network allows only the proxy and DNS), built from Kubernetes NetworkPolicy and a shared mitmproxy. The PR itself lists DNS through kube-dns as unfiltered. dine has no Kubernetes on these machines, and the swap would be a second implementation beside msb's. |
| [kubernetes-sigs/agent-sandbox](https://github.com/kubernetes-sigs/agent-sandbox) | Apache-2.0, Go, very active. | Its credential example (a model gateway) gives each run a short-lived **token of its own** to present to the gateway: a usable credential inside the sandbox, which dine's rule forbids. |
| [OpenSandbox](https://github.com/opensandbox-group/OpenSandbox) (Alibaba) egress | Apache-2.0, Go, very active. | Its egress component (`components/egress`: nftables, a transparent mitmproxy, a credential vault) is part of its own sandbox platform and server; taking it means mitmproxy and Python plus a second policy system. |
| [awesome-agent-runtime-security](https://github.com/bureado/awesome-agent-runtime-security) | A list. | Most entries with "secrets isolation" (matchlock, coop, shuru, agentcage, greyproxy, Cleanroom, SPACE) do the same placeholder swap at a host proxy, each inside its own runtime. microsandbox is the one dine already runs, and the only one whose engine takes a gVisor namespace's frames as they are. |
| dine's own egress proxy (`egress/`), extended | In the tree. | It already takes a gVisor sandbox's traffic (redirect mode) and can end TLS. But it would be a second swap, written anew, to keep in step with msb's (Basic auth, HTTP/2, WebSockets, header rules). Started and dropped for microsandbox's. |

## How it fits together

```mermaid
flowchart LR
  subgraph g[guest namespace: dine-gvx-g]
    G[gVisor: the agent's whole kernel] -- frames --> E0[eth0]
  end
  subgraph e[engine namespace: dine-gvx]
    N0[dnet, no address] --> D[dine-net: microsandbox's engine, as nobody]
    D --> U[eth0: link to the host]
  end
  E0 --- N0
  U -- host firewall: no host address, no private range --> I[the internet]
  dined -- secrets, CA key on stdin; the socket --> D
```

For each gVisor sandbox, when the flag is on:

1. **Two namespaces.** dined makes the sandbox's namespace with its link to the host exactly as without the flag (`Gvisor::net_up`: a veth `dgv<id>` and the `DINE-GVISOR` firewall, which drops everything sent to the host itself and to private, link-local, metadata and sandbox ranges). dine-net runs there. The guest gets a second namespace, `<sandbox>-g`, whose only link is `eth0`, paired with `dnet` in the first. gVisor uses `eth0`; nothing else is in the guest's namespace.
2. **dined opens the socket.** As root, from a thread that joins the engine's namespace, dined opens an `AF_PACKET` socket bound to `dnet`.
3. **dined starts `dine-net`** in that namespace (from a thread that joined it, so the child is born there), as `nobody`, with the socket as its only inherited descriptor and its settings on stdin: the secret rules (values included), the CA's certificate and key, and the public name servers its DNS goes to. Nothing of it goes on disk or in arguments. `dine-net` makes itself undumpable with no core files, hands the CA key to the engine through a `memfd`, starts the engine (at most 1024 TCP connections and 1024 UDP flows), prints the guest's MAC, address and gateway as one JSON line, and then only moves frames.
4. **dined sets `eth0`** to that MAC, address and default route, and the guest's `/etc/resolv.conf` to the gateway (the engine's DNS). runsc runs these sandboxes with `--gso=false`: with gVisor's segmentation offload on, its frames leave with checksums left for the device to fill in, which the engine drops (measured: every connection timed out until it was off).
5. **It outlives dined.** `dine-net` runs in its own session, like the sandboxes and the egress proxy, so a deploy cuts no connection. Its pid is kept in the sandbox's directory; stopping or removing the sandbox kills it (only a process in that sandbox's engine namespace, so a reused pid is never another's); each boot starts a new one. If it dies, the sandbox has no network at all (fail closed) until its next boot.

## The guarantees, one by one

| Guarantee | microVM (msb) | gVisor with `dine-net` |
| --- | --- | --- |
| The real value never enters the sandbox | msb holds it on the host | dined and `dine-net` hold it on the host, in memory only |
| Swapped only for the credential's hosts | msb's engine, by verified TLS server name | the same engine, the same rules |
| Only in the credential's header (Basic auth included) | `header_fields` | the same |
| A placeholder elsewhere | passes unchanged (`passthrough: *`), so an agent's conversation that quotes one still reaches its model | the same |
| A placeholder elsewhere is logged | no: msb's passthrough is silent | no, the same. Logging it would mean blocking it (the engine logs only what it blocks), which breaks an agent whose conversation quotes a placeholder: the reason dine set `passthrough: *`. With the audit wired (below), the connection itself is logged. |
| The upstream is the real host | the engine checks the host's certificate | the same |
| No way around the proxy | the VM's only network device is the engine | the guest's namespace has only `eth0` to `dnet`, read by the engine; gVisor's own raw sockets reach only `eth0` |
| Raw TCP and UDP, DNS to any server | through the engine's policy; DNS answered by the engine | the same |
| Private networks and the host | the engine's public-only policy: `403` from the engine | the engine's policy (`403`), and under it the host's firewall on dine-net's own link: measured, the host's public address, its address on another link and on the sandbox link all unreachable, a public server reachable (`scripts/e2e-gvisor-net.sh`) |
| CA key | msb keeps it in the clear in `~/.microsandbox/tls` | made by dined, kept sealed with the database key, handed to `dine-net` on stdin, held in memory; the guest gets the certificate only |
| The proxy process | runs as the user who runs msb | runs as `nobody`, undumpable, no core files, in its own namespace behind the host's firewall |
| Audit log | `DINE_NET_AUDIT=1`: msb dials through the egress proxy (SOCKS) | dine-net's link is a normal gVisor link, so with `DINE_NET_AUDIT=1` the firewall's redirect mode sends its connections through the egress proxy as for any gVisor sandbox (not yet run) |
| Per-host rules (`dine net`) | msb's rules | still refused on gVisor in this change; the engine takes the same rules, a later slice |

What a malicious agent inside can still do is what it can on msb: use a granted credential through its placeholder, against that credential's hosts.

## Which credentials

Fixed values msb swaps in headers: GitHub, the agents' own keys, any `dine cred add NAME --host ... [--header ...]`, token connectors. They become the same rules dine gives msb (`policy::secret_rules`), entry for entry: the variable's secret name, its hosts, its headers, `passthrough: *`.

Still refused on gVisor, with an error that says so: SSH keys, Kubernetes, databases, credential plug-ins, cloud accounts, and the hosts dine's API guard stands in for (Azure, Graph, Cloudflare, Antigravity), each of which needs one of dine's own proxies reached over msb's services pipe, which gVisor does not have yet; and OAuth sign-ins, whose access token dined refreshes into running sandboxes with `msb modify`, which dine-net cannot take live yet (`policy::net_serves`).

## Inside the sandbox

- The variables of every command dined runs there (`runsc exec --env`): each granted variable holding its placeholder, as on msb, plus `SSL_CERT_FILE` and `NODE_EXTRA_CA_CERTS` pointing at the system bundle.
- `/usr/local/share/ca-certificates/dine-net.crt`, the CA's certificate, added to the system bundle with `update-ca-certificates`.
- git's credential helper for github.com, answering with the placeholder, as on msb.

## Sprites later

A Sprite cannot hand dine its frames. What could carry over is `dine-net` itself, fed by a tunnel from inside the Sprite: either frames (a TAP device in the Sprite, carried over an exec stream) or connections (the engine's code mentions connections arriving by HTTP `CONNECT`; whether that is usable from outside the crate is not checked). The Fly side (a deny-all egress policy that still lets the Sprite suspend) is not settled here.

## Slices

Each one tested and safe to deploy alone; nothing changes for anyone until the last, and then only with `DINE_GVISOR_CREDS=1`.

1. This design.
2. `crates/dine-net`: the program, with its own workspace and lockfile; its supply-chain check in the commit. Tested end to end in an unprivileged namespace (a real veth, a real engine, a stand-in HTTPS host).
3. Building and shipping `dine-net` beside `dine-guest` (CI, the edge tarball, the installer).
4. dined: the flag; the namespace, socket and `dine-net` per gVisor sandbox; `gvisor_check` lets header credentials through; the guest's variables, CA and git helper; `no_secrets_inside` covers what a gVisor sandbox is given.
5. The independent security review (below), and its fixes.
6. Live test (below).

## Live test

What was run, and where, on 2026-12-17. The live runs were inside a dine sandbox on Box (a microVM with no KVM inside and no root), so gVisor ran in a user namespace (`runsc --ignore-cgroups`, dine-net as the caller instead of `nobody`); everything else was the code as shipped.

- `scripts/e2e-dine-net.sh`: dine-net alone under a real runsc (release-20261102.0), against public echo services: the value goes into `Authorization` on its host only; another header, another host and plain `http://` keep the placeholder; private and metadata addresses get the engine's `403`.
- `scripts/e2e-gvisor-net.sh`, before the review's fixes (dine-net then in the host's namespace): a sandbox made by dined's gVisor backend, granted a GitHub token, ran `gh api user` and got the account's login; the token was in no process's variables or memory (each process's readable memory dumped from inside) and nowhere on the sandbox's disk, and neither was the CA key. The token used was this sandbox's own GitHub placeholder, swapped for the real token by Box's msb on the way out, so the chain was real end to end.
- `scripts/e2e-gvisor-net.sh` after the fixes, offline: with a stand-in host and public server in namespaces of their own, the sandbox reached the public server through dine-net and the host's firewall, and not the host's own addresses (a public one, one on another link, the one on the sandbox link) where a server listened, nor private or metadata addresses.
- Not run: the online test after the fixes (dine-net's own namespace needs a real uplink, so root on a real host), a whole `dined` with the flag on a machine without KVM, `scripts/e2e-gvisor.sh` (it needs msb, which runs only with KVM), and an ARM machine: dine has no Linux ARM build yet.

## Security review

An independent review of the whole change (a separate agent, read only, threat model: a malicious agent inside the sandbox, root inside gVisor, trying to read or exfiltrate a real credential), 2026-12-17, against commits `08f96ea` and `0d1e6fe`. What it found and what became of it:

| Finding | Severity | Now |
| --- | --- | --- |
| dine-net ran in the host's namespace, and the engine counts only private ranges as off limits: a guest could reach services on the host's own public address (sshd, LAN-open mode, previews), its IPv6 addresses and the links of other gVisor sandboxes. | High | Fixed: dine-net runs in the sandbox's own namespace behind the host's `DINE-GVISOR` firewall, which drops everything sent to the host and to private ranges. Tested offline (above). |
| Every dine-net runs as `nobody`, dumpable: another `nobody` process could read its memory or its CA `memfd`, or kill it. | Medium | Partly fixed: dine-net is undumpable (`PR_SET_DUMPABLE 0`, so no `/proc` or ptrace access by the same user) with no core files, and has its own network. Open: one user for all of them (a `nobody` process can still signal one), no seccomp or Landlock profile. |
| dine-net runs outside the sandbox's memory and CPU limits, with no connection caps. | Medium | Partly fixed: at most 1024 TCP connections and 1024 UDP flows. Open: it runs in dined's cgroup, not the sandbox's. |
| OAuth access tokens would go stale: their refresh reaches sandboxes through `msb modify`. | Low-medium | Fixed: OAuth credentials are refused on gVisor (`policy::net_serves`). |
| A dine-net could outlive its sandbox: deleting the namespace does not end it, and killing by pid could hit a reused pid. | Low | Fixed: it is killed only if it is in that sandbox's engine namespace; a failed start kills it. Open: nothing restarts one that dies before the next boot. |
| The guest's DNS went to the host's own resolver (split-horizon names). | Low | Fixed: the engine asks the host's public upstream servers, as plain gVisor sandboxes do. |
| One CA for all of a machine's sandboxes. | Low | Open. The guest trusts it only inside itself; a CA per sandbox is cheap and would contain a leak. |
| The settings were rebuilt on every call; a doc line named a field that is not sent. | Info | Fixed. |

Checked and found sound by the review: values never in arguments, environment or logs; the CA sealed at rest and handed over only on stdin; the swap rules (header only, never any host, TLS identity required, upstream certificate checked); the refused kinds checked again at every boot; no way around the engine from the guest's namespace; the release path (signed tarball, staging refuses links).
