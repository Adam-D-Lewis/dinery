# A credential proxy dine runs itself

Status: design, being built behind `DINE_GVISOR_CREDS=1` (see [Slices](#slices)). Without the flag nothing changes: gVisor sandboxes are refused every credential, as before.

## Goal

A gVisor sandbox (a Linux machine without KVM) gets credentials the same safe way a microVM does: the sandbox holds a placeholder, and a proxy on the host puts the real value into the credential's own header, on requests to the credential's own hosts only. Today that swap is done by microsandbox's TLS proxy, which gVisor sandboxes do not have, so `policy::gvisor_check` refuses every credential.

Sprites (Fly.io, [sprites.md](sprites.md#credentials)) need the same piece. They are out of scope here, but the swap is written so a Sprite's tunnel could hand its connections to the same code later (see [Sprites later](#sprites-later)).

## Choosing the proxy

The brief: use an existing, maintained open-source proxy if one fits. Each candidate was checked on 2026-12-17.

| Candidate | Licence, upkeep | Why it does not fit |
| --- | --- | --- |
| [superfly/tokenizer](https://github.com/superfly/tokenizer) | Apache-2.0 (the licence file is there now), Go, last commit 2026-11-30, no tagged releases, 2 past advisories (GHSA-f28g-86hc-823q, GO-2023-1914). | The client must send a **sealed copy of the secret** in a `Proxy-Tokenizer` header, and speak plain `http://` to the proxy so it can add the header. The sealed blob is itself a usable credential for anyone who reaches the proxy with it, so it breaks dine's rule that nothing credential-like enters a sandbox. And `gh`, `git` and the agents speak HTTPS to the real host; they would all need changing. |
| [mitmproxy](https://github.com/mitmproxy/mitmproxy) | MIT, Python, very active, 11 advisories in OSV (request smuggling among them). | Fits technically (transparent mode, a script could swap headers). But it brings a Python runtime and its dependency tree onto every gVisor host, running as root next to the real values; the sealed hand-over of values, dine's audit log and the per-sandbox rules would all be glue around it. dine already has the same pieces in Rust (below). |
| [Envoy](https://www.envoyproxy.io/docs/envoy/latest/configuration/http/http_filters/credential_injector_filter) `credential_injector` | Apache-2.0, C++, very active. | It **injects** a configured value into `Authorization`, whatever the request carried; it does not replace a placeholder, and covers `Authorization` only. Ending TLS for a sandbox needs a certificate per host made in advance and a listener per sandbox through xDS. A 100 MB binary and a control-plane protocol for what is a few hundred lines in the existing proxy. |
| Squid `ssl-bump` | GPL-2.0, C++, maintained; a long record of memory-safety bugs (43 Ubuntu 22.04 advisories in OSV; the 2023 audit that listed 35 issues). | Squid can add or delete a header, not replace a substring of one (needs ICAP or eCAP on top). GPL-2.0 would also need care beside dine's licence. |
| microsandbox's own TLS proxy (`crates/network/lib/engine/secrets/handler.rs`) | Apache-2.0, Rust, the proxy dine trusts today. | It is a part of microsandbox's user-space network stack (`netstack::shared::SharedState`), not a library: it sees the guest's packets from inside msb's VMM. Lifting it out means forking microsandbox's network crate. |

**Decision: extend dine's own egress proxy** (`crates/dine/src/egress/`), and reuse the header swap and answer masking of dine's API guard (`api_guard.rs`). Nothing new is written from scratch except the glue, because the hard parts are already in the tree, tested and running:

- `egress` already takes **every** TCP connection and DNS question of a gVisor sandbox (the firewall redirects them; `gvisor::firewall_rules(true)`, built for the network audit), refuses private addresses, keeps a sandbox's allow and deny names, and writes each connection, DNS answer and HTTP request to the audit log (`netlog`).
- `egress::mitm` already ends TLS with a machine CA whose key lives only in the proxy's memory (handed over on its stdin), checks the real host's certificate against the Mozilla roots, and passes HTTP/1.1 requests on with hyper.
- `api_guard` already puts a real value in only where its placeholder is, only in the credential's own headers, and masks the real value out of every answer (`scrub`).

No new dependency, binary or image is added.

## How a gVisor sandbox's traffic reaches the proxy

The firewall dine sets on a gVisor machine (`gvisor.rs`, `firewall_rules`) runs in **redirect mode** whenever credentials are allowed there (`DINE_GVISOR_CREDS=1` turns it on, as `DINE_NET_AUDIT=1` does today). Each sandbox has its own network namespace and one veth link (`dgv<id>`) to the host, IPv4 only.

| What the sandbox sends | What happens to it |
| --- | --- |
| Any TCP connection, to any address and port | `nat PREROUTING` redirects it to the egress proxy on the host end of the sandbox's own link (port 7455). The proxy reads the real destination (`SO_ORIGINAL_DST`), refuses private ones, and dials for it. |
| DNS, UDP or TCP port 53, to any server (`8.8.8.8` too) | Redirected to the proxy's resolver on the same link (port 7453), which asks the host's upstream and logs the question. |
| Any other UDP (QUIC, DNS on another port), ICMP | Dropped: the `DINE-GVISOR` chain ends in `DROP` for everything from a sandbox link in redirect mode. |
| Anything to the host itself | `INPUT` drops every packet from a sandbox link except to the two proxy ports. |
| IPv6 | The link has IPv6 off, and the guest has no IPv6 route. |

So there is no path out except through the proxy. A placeholder sent anywhere is either read by the proxy (and not swapped, below) or carried as plain bytes to a public address and logged as a connection; it is worth nothing there.

**Which sandbox is it.** The proxy knows a connection's sandbox by the link it arrived on: one listener per sandbox, on its link's host address. A link's address is reused once its sandbox stops. So that a new sandbox on a reused address can never be served with the old one's credentials, each listener is also bound to its link device (`SO_BINDTODEVICE`, by name, which carries the workspace id), and the registry names the device's index at boot; a listener whose device is gone or replaced takes no connection, and the proxy binds again when dined lists the new one.

## Ending TLS

- **The CA** is the egress proxy's machine CA (`egress::mitm::Material`): a CA certificate constrained to issue end certificates only (path length 0), its key made once, stored sealed with the database key, and handed to the proxy on its stdin. It never touches disk in the clear and never enters a sandbox.
- **The guest trusts its certificate** (the public half only): dined writes it to `/usr/local/share/ca-certificates/dine-egress.crt` inside the sandbox and runs `update-ca-certificates`, and every command dined starts there gets `SSL_CERT_FILE` and `NODE_EXTRA_CA_CERTS` pointing at the system bundle. Only sandboxes trust it; the host does not.
- **Which connections are ended.** Only a TLS connection on port 443 whose SNI is a host one of the sandbox's credentials names (exactly, or under its `*.` wildcard). Every other connection passes through unread, as now.
- **The other side.** The proxy does not trust the address the sandbox dialed: for a swapped connection it resolves the SNI name itself on the host, keeps only public addresses (`egress::refused_for_gvisor`), dials one, and checks the host's certificate for that name against the Mozilla roots (`webpki-roots`). A sandbox that sends `SNI api.github.com` to its own server's address reaches GitHub or nothing.
- HTTP/1.1 only: the proxy offers no ALPN, so clients do not try HTTP/2.

## Swapping

Each request on an ended connection, one at a time (`egress::swap`):

1. Its authority (the `Host` header, or an absolute URI's) must be the SNI name, on port 443 or none. Otherwise it is refused with 421 and logged: a request for another site behind the same front (domain fronting) never gets a value.
2. The credentials whose hosts include that name are read **now**, from what dined last listed, so a revoked or refreshed value applies from the next request, even on a kept-alive connection.
3. In each of the credential's own headers (`Authorization` unless the credential names others), its placeholder is replaced by the real value: as the whole value, after a scheme (`Bearer`, `token`), or inside HTTP Basic (both halves, decoded, replaced, encoded again). Nothing else of the request is changed: no other header, not the path, not the body.
4. A placeholder found anywhere else in the request's head (another header, the path or query) is not swapped; the request is refused with 403 and logged as blocked, naming the credential. Bodies are not read, so an agent's conversation that quotes a placeholder still reaches its model.
5. A request that got a value has `Accept-Encoding: identity` (so the answer can be read) and may not switch protocols (`Upgrade` is dropped).
6. The real value is masked out of the answer's headers and body (`scrub::Scrub`), as the API guard does, in case a service echoes it.
7. The request is logged (`Event::Http`, `via: "egress"`) with its method, its path with query values replaced, its status, and the name of the credential that went in. Never a value.

A placeholder in the first request of a plain `http://` connection, to any host, is refused the same way. TLS to hosts no credential names is not read: a placeholder in it goes out unchanged, which is safe because it is worthless.

## Where the values live

| | Where |
| --- | --- |
| Real values | The control plane's vault (sealed); the memory of the worker's dined running the sandbox; the egress proxy's memory. |
| On the way from dined to the proxy | `netaudit/registry.json` (mode 0600, the data directory), each value sealed with XChaCha20-Poly1305 under a key derived from the proxy's material (`HMAC-SHA256(tag_key, "dine egress credential seal")`), bound to the sandbox, the host and the header names, so a sealed value copied to another sandbox's entry does not open. The material itself is stored sealed under the database key, so a copy of the data directory opens nothing. |
| In the sandbox | Placeholders (`$MSB_DINE_SECRET_<hash>`), in the variables of every command dined starts there, and git's credential helper for github.com, as on msb. The CA's certificate. Nothing else. |

## Network rules and the audit log

- **No private networks.** The firewall drops them when forwarding, and the proxy refuses them for every redirected connection, swapped ones included (the swap's own lookup too).
- **Allow, deny, only.** A sandbox's deny names (its own, the LAN hosts it is not given and the credential-minting hosts, `policy::minting_hosts`) are kept by the proxy by name (SNI, Host, the name the sandbox looked up), as with the audit today. Per-host rules on gVisor stay refused for now (`policy::gvisor_check`): lifting that is its own change, with its own tests.
- **The audit log** gets every connection, DNS question, ended request (with the credential's name) and refusal, as on msb with the audit on.

## Which credentials

This first version covers credentials that are a value in a header: GitHub, the agents' own keys, any `dine cred add NAME --host ... [--header ...]`, connected accounts and OAuth refresh credentials (their access token). The rest stays refused on gVisor, with an error saying so: SSH keys, Kubernetes, databases, credential plug-ins, cloud accounts and the hosts dine's API guard stands in for (Azure, Graph, Cloudflare, Antigravity), because each needs a dine proxy reached over msb's services pipe, which gVisor does not have yet.

## Same guarantees as the microVM path

| Guarantee | msb today | gVisor with this proxy |
| --- | --- | --- |
| The real value never enters the sandbox | msb holds it on the host | dined and the proxy hold it on the host; the registry holds it sealed |
| Only to the credential's hosts | msb's TLS proxy, by SNI | by SNI, and the authority must match it |
| Only in the credential's header | msb's rule | the same headers, Basic included |
| A placeholder elsewhere is not swapped | passed through unchanged | refused and logged where the proxy reads it; passed unread elsewhere |
| The sandbox cannot go around the proxy | msb's network stack is the only way out | firewall: all TCP and DNS redirected, the rest dropped |
| Upstream is the real host | msb checks the certificate | the proxy resolves the name itself and checks the certificate |
| Private networks blocked | msb's rules | firewall and proxy |
| The answer cannot return the value | not masked | masked |
| Audit log | with `DINE_NET_AUDIT=1` | always, on these machines |

## Sprites later

The swap takes a byte stream, its SNI and the sandbox's entry; it does not care how the stream arrived. A Sprite's tunnel (a forwarder inside the Sprite listening as `HTTPS_PROXY`, its connections carried back over an exec stream, [sprites.md](sprites.md#credentials)) would hand each `CONNECT` to the same function. What the tunnel needs on Fly's side (a deny-all egress policy that still lets the Sprite suspend) is not settled here.

## Slices

Each one tested and safe to deploy alone; nothing changes for anyone until the last, and then only with `DINE_GVISOR_CREDS=1`.

1. This design.
2. `egress::swap`: the per-request rules above as pure functions, and sealing values for the registry. Unit tests.
3. The egress proxy ends TLS and swaps for transparent (gVisor) entries that list swaps; listeners bound to their link device. Tests against stand-in hosts.
4. dined: the flag; `gvisor_check` lets header credentials through; the registry carries sealed swaps; the guest gets placeholders, the CA and the git helper; `no_secrets_inside` gets a gVisor case.
5. The independent security review (below), and its fixes.
6. Live test.

## Tests

- Swapped only for the credential's hosts and header (`egress::swap` units; the proxy against a stand-in host).
- A placeholder sent to another host, or in another header, is not swapped and is logged.
- No way around the proxy: the firewall rules redirect all TCP and DNS and drop the rest (unit test on `firewall_rules`); live: direct IP, another port, UDP, `dig @1.1.1.1`.
- Private networks: refused for redirected and swapped connections.
- The CA key never enters the sandbox: the guest is given only the certificate; `no_secrets_inside` searches what a gVisor sandbox is given for the CA key and every real value.

## Security review

To be filled in when the code is done.
