# Never exposed

Status: being built. The owner's invariant: **under no circumstance is dine exposed externally.** This note lists every listener dine and its relay open, who can reach each, how each authenticates, what must never be reachable from the internet, and the test that keeps each true. The [threat model](../security.md) says what dine protects; this note is about reach.

## The rule

1. No dine process answers a connection from an address that routes on the internet, except the fleet relay on TCP 443 and its QUIC address discovery on UDP 7842, and iroh's own QUIC socket, which answers only fleet keys (below).
2. "Not the internet" is decided by the TCP peer address the kernel reports, never by a header: loopback, RFC 1918 (10/8, 172.16/12, 192.168/16), RFC 4193 (fc00::/7) and link-local (169.254/16, fe80::/10). IPv4-mapped IPv6 addresses count as their IPv4 address. A tailnet address (100.64/10) counts only on a listener the owner put on the tailnet's own address (`DINE_LAN_ADDR`). One function decides: `crates/dine/src/exposure.rs`.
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
| Relay access check | 127.0.0.1:7436 on the relay host | relay host only | this host | see [The relay](#the-relay) | `relay_daemon.rs` |
| Fleet relay (iroh-relay) | TCP 443, UDP 7842 | relay host only | the internet, by design | the relay admits only current fleet members, asked of `dined` at every connect | see [The relay](#the-relay) |
| Relay counters | 127.0.0.1:9090 | relay host only | this host | none (loopback) | relay config tests |
| Connect AWS callback | TCP 7843 | relay host only | closed from outside today | one-time codes | daily outside check |

## The relay

A relay forwards encrypted QUIC packets between keys. It never holds a fleet key, so it can neither read nor alter traffic between a device and `dined`: every packet is sealed end to end and a changed one fails authentication and is dropped.

## The outside check

A scheduled GitHub Actions workflow scans every public address the fleet has, from outside, every day, and fails on anything not in a short allowlist. The hosts and the allowlist are one file in the repository, so a new host is one line.

## Slices

1. Source-address rule for every TCP listener, refusal of public bind addresses. Done.
2. LAN-open requires the proxy secret on every connection; no header names the first owner. Done.
3. Wrong invite codes spoil no open invite. Done.
4. Relay admits only current members, drops revoked ones, access check on a socket systemd holds.
5. The relay's own config: no port 80, no public counters; tested against the real iroh-relay.
6. The daily outside check.
