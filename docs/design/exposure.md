# Never exposed

Status: built; the relay's host needs one step ([Deploying](#deploying)). The owner's invariant: **under no circumstance is dine exposed externally.** This note lists every listener dine and its relay open, who can reach each, how each authenticates, what must never be reachable from the internet, and the test that keeps each true. The [threat model](../security.md) says what dine protects; this note is about reach.

## The rule

1. No dine process answers a connection from an address that routes on the internet, except the fleet relay on TCP 443 and its QUIC address discovery on UDP 7842, and iroh's own QUIC socket, which answers only fleet keys (below).
2. For every listener dine opens for people (not the sandbox-side egress and DNS listeners, which bind the sandbox link only), "not the internet" is decided by the TCP peer address the kernel reports, never by a header: loopback, RFC 1918 (10/8, 172.16/12, 192.168/16), RFC 4193 (fc00::/7) and link-local (169.254/16, fe80::/10). IPv4-mapped IPv6 addresses count as their IPv4 address. A tailnet address (100.64/10) counts only on a listener the owner put on the tailnet's own address (`DINE_LAN_ADDR`). One function decides: `crates/dine/src/exposure.rs`.
3. A listener refuses to start on a public address. Binding every address (`0.0.0.0`, `[::]`) stays allowed, because then each connection is checked by rule 2 before a byte of it is read.
4. Everything else reaches `dined` through iroh: QUIC with TLS 1.3, both ends proven by key, the key mapped to a fleet member before a request is read.

Why the peer address and not the listen address: a cloud VM's interface carries a private address while a 1:1 NAT forwards its public address to it, so "listening on a private address" is no guarantee. A forwarded connection still arrives from the stranger's public address, and rule 2 closes it.

## Every listener

| Listener | Where | Default | Who can reach it | Authentication | Test |
| --- | --- | --- | --- | --- | --- |
| iroh QUIC (`dined`) | UDP, all addresses, port the OS picks | on | anyone who can send it UDP | TLS 1.3 with raw public keys; the key must be a fleet machine (`dine/fleet/1`), device (`dine/client/1`) or preview key, else the connection is closed before a request. Two channels take any key: join (`dine/join/1`, one request per connection, a 128-bit one-time invite) and pair (`dine/pair/1`, ask for a code only) | `exposure::by_default_dined_listens_on_loopback_only_and_iroh_refuses_strangers` |
| CLI and app socket | Unix socket, mode 0600 | on | the user only (`SO_PEERCRED`) | uid | existing |
| `dine app` | 127.0.0.1:7433 and :7434 | off | this host | none needed (loopback) | existing |
| LAN-open WebSocket | TCP 7435, all addresses (`dined-lan.socket`) | off (`--lan-open`) | private, link-local and loopback sources only; a public bind address refuses to start | `X-Dine-Proxy-Secret` on every connection, an exact `Origin`, optionally pinned proxy addresses; the person is named by the proxy and must be listed (`dine user add`) | `exposure::lan_open_takes_only_private_sources`, `exposure::lan_open_refuses_to_start_on_a_public_address`, `lan_open::over_a_real_websocket::list_watch_and_the_origin_rule`, `exposure::the_first_owner_is_named_at_the_machine_never_by_a_header` |
| Home-network app | `DINE_LAN_ADDR` or the detected private address, TCP 7433 | off (`dine lan-app on`) | private sources only, even when a NAT forwards a public address to it | none: it serves only the app's files and `config.json` | `exposure::the_lan_app_takes_only_private_sources` |
| LAN previews | same address, a port the OS picks | per preview link | private sources only | one-time link, then a per-listener HttpOnly cookie | shares `exposure::answers` with the above |
| Preview server | `DINE_PREVIEW_LISTEN` | off | private sources only (and `DINE_PREVIEW_PROXY` when set); a public listen address refuses to start | preview session per origin | `exposure::previews_take_only_private_sources`, `exposure::previews_refuse_to_listen_on_a_public_address` |
| Relay access check | 127.0.0.1:7436 on the relay host, held by `dine-relay-access.socket` | relay host only | this host | loopback; systemd holds the port while `dined` restarts, so no other local user can bind it and answer "yes" | `relay_daemon::nobody_else_can_answer_the_relays_check_while_dined_restarts` |
| Fleet relay (iroh-relay) | TCP 443, UDP 7842 (QUIC address discovery) | relay host only | the internet, by design | admits only current fleet members, asked of `dined` at every connect; dropped when they leave | [The relay](#the-relay) |
| iroh-relay's captive-portal HTTP | 127.0.0.1, a port the OS picks | relay host only | this host | none (loopback); TCP 80 is closed | `relay_host::the_relay_answers_the_internet_only_on_443_and_quic` |
| Relay counters | 127.0.0.1:9090 | relay host only | this host | none (loopback) | same test: not reachable from outside |
| Connect AWS callback | TCP 7843, all addresses | off; only with `dine relay enable --aws-callback` | the internet, on purpose, when on (closed on Box today; the daily check fails if it opens) | one-time codes | `relay_host::enable_keeps_443_for_the_relay_and_runs_the_callback_on_its_own`, daily outside check |

## The relay

A relay forwards QUIC packets between keys. It never holds a fleet key.

- **Members only.** iroh-relay asks `dined` (`access.http`) about every key that connects, and `dined` says yes only for a current machine or device of the fleet. The one exception is a key the owner at the relay's host names for some minutes (`dine relay admit KEY`), so a new machine can `dine join` or a new device can ask for a code through the fleet's own relay. Before, any 16 unknown keys per 10 minutes got on and could relay to each other.
- **Dropped when they leave.** iroh-relay asks only when a key connects. `dined` keeps every key it said yes to (`relay-answered`, so a restart forgets none) and, within 2 seconds of one no longer being admitted (revoked, or its admission ran out), restarts the relay: every connection drops, members reconnect at once, the departed key is refused. The cost is a reconnect of every member on each revoke.
- **The check cannot be answered by anyone else.** systemd holds 127.0.0.1:7436 (`dine-relay-access.socket`) and passes it to `dined`; `dine-relay.service` and `dined.service` require it.
- **Cannot read, change or replay.** Every packet between a device and `dined` is sealed by QUIC with TLS 1.3 between the two keys. The relay sees which keys talk, packet sizes and times, never content. A changed packet fails authentication and is dropped; a recorded connection played back fails the relay's fresh challenge and reaches no `dined`.
- **Its host answers the internet on TCP 443 and UDP 7842 only.** No port 80 (iroh's captive-portal probe stays on loopback; a probe that cannot connect changes nothing in iroh), counters on loopback, no TLS before 1.2. iroh-relay 1.4.1 reads but does not apply its connection-rate settings, so none are set; the per-client receive limit (4 MiB/s, 16 MiB bursts) applies to members.

## The outside check

`.github/workflows/exposure.yml` runs every day (and on changes to its files) on a GitHub runner, with no secret. `scripts/exposure-scan.py` reads `.github/exposure.toml`, which lists each host's public addresses (plus what its name resolves to) and what it may answer, and checks every TCP port, a set of UDP ports with probes a DNS or QUIC server answers, HTTPS paths that must be 404, and TLS 1.0 and 1.1. Anything else fails the run, which is the owner's alarm. A new host is one more `[[host]]`. `scripts/exposure_scan_test.py` runs first and proves the scanner reports a listener it should.

## Tests, and the broken build each failed on first

| Test | Broken how | Failure seen |
| --- | --- | --- |
| `exposure::lan_open_takes_only_private_sources` | the build before the source check | "stranger 198.51.100.7 got an answer: HTTP/1.1 101" |
| `exposure::lan_open_refuses_to_start_on_a_public_address` | same | dined served LAN-open on 203.0.113.1 |
| `exposure::previews_refuse_to_listen_on_a_public_address` | the listen check removed | "dined started" |
| `exposure::previews_take_only_private_sources` | the build before | a stranger got "HTTP/1.1 404" from the preview server |
| `exposure::the_lan_app_takes_only_private_sources` | the build before | a stranger got `config.json` |
| `exposure::by_default_dined_listens_on_loopback_only_and_iroh_refuses_strangers` | dined made to bind 0.0.0.0:0 at start | "dined listens on 0.0.0.0:41949" |
| `exposure::the_first_owner_is_named_at_the_machine_never_by_a_header` | the build before | the first email named became the owner |
| `lan_open::over_a_real_websocket::list_watch_and_the_origin_rule` (with `DINE_LAN_TRUST_NETWORK=1`) | the build before | a connection with no secret got "101" |
| `pairing::wrong_guesses_never_spoil_an_open_code` | the build before | "the owner's code was spoiled" |
| `relay_live::strangers_cannot_use_the_fleets_relay_even_between_themselves` | the build before (guest places) | "a stranger got onto the relay" |
| `relay_live::a_revoked_device_is_dropped_from_the_relay_at_once` | the build before | "the revoked phone still uses the relay" |
| `relay_daemon::the_relay_refuses_a_key_the_fleet_does_not_know` | the build before | the first stranger was admitted |
| `relay_daemon::nobody_else_can_answer_the_relays_check_while_dined_restarts` | the build before (dined ignored the passed socket) | the check was never answered |
| `relay_host::the_relay_answers_the_internet_only_on_443_and_quic` | the config before | "TCP ports open to the internet: [80, 443]" |
| `relay_live::the_relay_cannot_read_or_alter_what_a_device_and_dined_say` | the oracle checked against bytes the relay does see in clear (the destination key) | "the relay read ..." (so the recorder sees what is in clear); the changed-packet half blocks the request while changing |
| `relay_live::roles_hold_over_the_relay_whatever_a_request_claims` | a viewer allowed `ProfileUpdate` in `authz.rs` | "a viewer changed files" |
| `relay_live::a_replayed_connection_is_refused` | not broken: the fresh challenge is iroh-relay's own, with no dine code to break | |
| `scripts/exposure_scan_test.py` | the scanner made to ignore TCP | "TCP ... answers not found" |

All of these run in every CI run: the tests that need an address on the internet run in a user and network namespace of their own (`tests/common/netns.rs`), and the relay tests start the pinned iroh-relay themselves (`tests/common/relay.rs`).

## What still reaches dined from the internet, and why it is safe

- **iroh's UDP socket**, on every address, a port the OS picks. Direct paths between machines need it. Every connection is authenticated by key in the TLS handshake and refused unless the key is a member, with two exceptions any key may open: the join channel (one request per connection, a 128-bit one-time invite; wrong ones spoil nothing) and the pair channel (asks for a code a person must approve).
- **Through the relay**, nothing: only members get on.

## Choices

- Binding every address stays allowed for LAN-open and previews (London's `dined-lan.socket` binds 0.0.0.0:7435), because each connection is filtered by its source address; a specific public address is refused at start.
- A tailnet address counts as private only on a listener the owner put on the tailnet's own address (`DINE_LAN_ADDR`).
- The relay's guest places are gone. A new machine or a device that asks for a code needs the owner at the relay's host (`dine relay admit KEY`), or `dine device add KEY`.
- LAN-open has no mode without the proxy's secret, and the first owner is listed with `dine user add EMAIL --role owner`.
- Connect AWS's callback (TCP 7843) is the one dine listener meant for the internet, so it is off unless the owner asks (`dine relay enable --aws-callback`); a default enable stops one an earlier run left. Turning it on is a decision to add TCP 7843 to `.github/exposure.toml`.

## Known limits (from the independent review)

- iroh-relay (and the AWS callback, when on) run as `dined`'s own user. A remote bug in iroh-relay's TLS or WebSocket code would reach `dined`'s data directory. Running them as a system user of their own, with only the certificate directory writable, needs root once: a job for the host's Ansible.
- A relay restart on every revoke drops every member for a moment; iroh-relay 1.4.1's binary offers no per-key disconnect.
- A preview key's grants are read when its connection opens, so a removed person's open preview connection keeps its tunnels until the grant's 12 hours end; a home-network preview connection already open lives until 5 minutes idle.
- Anyone who reaches a machine's iroh UDP port directly can hold the 16 pair and 8 join places, which keeps new devices and machines waiting (no data reached). A join place is held at most 15 seconds per connection.
- A forwarder that rewrites the source address (Docker's userland proxy, a tunnel such as Cloudflare Tunnel, ngrok or Tailscale Funnel) makes internet traffic look local. LAN-open still needs the proxy's secret; the home-network app and LAN previews have only the source check, their link and cookie: never put such a forwarder in front of them.
- GitHub's runners have no IPv6, so the outside check cannot scan IPv6 addresses; a host with an AAAA record fails the check as unreachable rather than passing. London is not in `.github/exposure.toml`: its public address is not in this repository.

## Load nobody signed in can make (security review NET-2, NET-3, NET-5, NET-6, NET-8, NET-9)

Every listener takes connections through `crate::accept`: an accept error never ends a listener (before, the CLI socket's loop ended `dined` on it) and never makes it spin (three loops spun a core each while out of file descriptors); out of descriptors or memory, it waits 100 ms and logs once a minute. `dined` and the connect callback raise their open-file limit to the hard limit at start, and the units the installer and `dine relay enable` write set `LimitNOFILE=65536`.

| Listener | Before a byte is read | Head |
| --- | --- | --- |
| Home-network app and `dine app` | at most 128 connections, 32 from one address (an IPv6 /64 counts as one); the rest closed at once | 10 s, and only for a `Host` that is an address, `localhost` or in `DINE_APP_HOSTS` (else 421, so a DNS-rebinding page reads no `config.json`) |
| LAN-open | not a pinned proxy address: closed; at most 64 connections sending their head, 8 from one address; a WebSocket's slot (64) is taken only once the proxy's secret checked | 5 s |
| Connect AWS callback | at most 256 connections, 16 from one address (a /64), before the TLS handshake; the per-minute limit counted per address before the handshake | 10 s |
| Join channel (iroh) | 8 at once | the whole request in 15 s |

A relay's access-check port that `dined` binds itself (a host set up before systemd held it) and finds taken no longer stops `dined`: it logs the error and runs on.

Tests: `listeners::daemon_survives_running_out_of_descriptors`, `listeners::silent_neighbours_do_not_starve_the_proxy`, `listeners::a_flood_of_idle_connections_leaves_room_for_a_stack`, `listeners::dined_runs_when_the_relay_access_port_is_taken`, `lan_app::idle_neighbours_cannot_hold_the_home_network_app`, `lan_app::a_rebound_page_reads_no_config`, `lan_users::a_lan_host_without_the_proxy_secret_cannot_name_itself_owner`. Each failed on the build without its fix.

## Not done

- A Linux installer test that a default install writes no `dined-lan.socket`: the Linux branch picks its backend from `/dev/kvm` and needs systemd, so it needs a harness of its own (the macOS one does not cover it).
- Sign-in end to end (`e2e_signin.rs`) still boots real sandboxes and runs with `scripts/e2e.sh` only.

## Deploying

- `dined` (both machines): by self-update. On London, LAN-open now needs the sign-in proxy to send `X-Dine-Proxy-Secret` and to reach port 7435 from a private address.
- The relay's host (Box): run `dine relay enable --host relay.iakte.ch --contact <the same email>` once after the update. It writes the new iroh-relay config (port 80 closed), `dine-relay-access.socket` and the `dined` drop-in, and restarts `dined` and the relay. Until then `dined` binds 7436 itself (with a warning) and the daily outside check fails on TCP 80.

## Slices

1. Source-address rule for every TCP listener, refusal of public bind addresses.
2. LAN-open requires the proxy's secret on every connection; no header names the first owner.
3. Wrong invite codes spoil no open invite.
4. The relay admits only current members and drops a key that leaves.
5. systemd holds the relay's access-check port.
6. The relay's own config: no port 80, no public counters, tested against the real iroh-relay.
7. The daily outside check.
