---
title: Self-host a relay
weight: 13
description: Run your fleet's own relay on a machine with a public address, so no traffic goes through n0's public relays.
---

# Self-host a relay

At the end of this guide every machine and device of your fleet connects through a relay you run, which lets in only your fleet's members, and no traffic goes to n0's public relays.

By default, machines and devices reach each other through the public iroh relays run by n0. A relay only forwards encrypted traffic and sees public keys, never content ([relays](concepts/relays.md)). Running your own is optional.

## Prerequisites

- A machine of the fleet with a public IP address, dinery installed and `dined` running.
- A DNS name for the relay, such as `relay.example.com`.

## Steps

1. At your DNS provider, add an `A` record (and `AAAA` for IPv6) for `relay.example.com` with the machine's public address.
2. Open these ports to the machine (in its firewall, and the cloud's security group if it has one): TCP 443 and UDP 7842, and TCP 7843 only if you will connect AWS accounts (then enable with `--aws-callback`). Keep everything else closed; the relay answers nothing else.
3. On that machine, install and start the relay:

   ```sh
   dine relay enable --host relay.example.com --contact admin@example.com
   ```

   The contact is the email for the Let's Encrypt account. If it stops because the relay may not use ports 80 and 443, run the `sudo ... dine relay allow-ports ...` line it prints, once, then run `dine relay enable` again.
4. Check it, and repeat until every line says `ok`:

   ```sh
   dine relay check
   ```

5. On any machine of the fleet, move everyone to it:

   ```sh
   dine relay set https://relay.example.com
   ```

**What you should see:** `dine relay` on any machine lists every machine at the new relay, none "not moved yet". Open apps reconnect by themselves within seconds; running agents keep running.

## What `dine relay enable` does

- Downloads n0's iroh-relay at the version dinery uses, checks it against a SHA-256 pinned in dinery, and installs it in `~/.local/share/dine/relay/`.
- Gets a Let's Encrypt certificate and writes the relay's config, with rate limits and access limited to the fleet.
- Runs it as the user service `dine-relay.service`, and keeps it running at boot. With `--aws-callback`, also `dine-connect-callback.service` for Connect AWS; without it, one an earlier run left is stopped and removed.
- Has `dined` answer the relay's access checks on `127.0.0.1:7436`.

Run it again to change the name or contact, or to repair. It restarts the relay only when something changed. No secret is involved: the relay holds no key of the fleet.

## Who the relay lets in

Only current members of the fleet (machines, devices), checked every time one connects. Nobody else, not even to talk to another stranger. When a key that is on the relay leaves the fleet (revoked on any machine), `dined` restarts the relay within seconds: every connection drops, members reconnect at once, and the revoked key is refused.

A new device or machine is not a member yet. Add a device by its key with `dine device add KEY` on any machine. For a new machine (`dine join`) or a device that should ask to sign in with a code, the owner lets its key on first, on the relay's host:

```sh
dine relay admit KEY --minutes 10
```

It may use the relay for that long; if it is not a member by then, it is dropped.

> [!NOTE]
> A preview opened from a phone through the fleet's own relay is refused for now; previews then work on the home network, or at their own HTTPS address ([previews](previews.md)).

## Ports

| Port | For |
| --- | --- |
| TCP 443 | The relay, and Let's Encrypt's certificate check |
| UDP 7842 | Address discovery, so machines behind NAT can connect directly |
| TCP 7843 | Connect AWS's callback, only with `dine relay enable --aws-callback` |
| TCP 7436 on 127.0.0.1 | `dined`'s access check, on a port systemd holds (`dine-relay-access.socket`) so no other local user can take it while `dined` restarts. Never open it. |
| TCP 9090 on 127.0.0.1 | The relay's counters (connections, refusals, traffic) in Prometheus text: `curl -s http://127.0.0.1:9090/metrics` on the relay's machine. Never open it. |

## Connect AWS's callback

When you connect an AWS account, the CloudFormation stack reports back to `https://relay.example.com:7843/dine/aws-connect` ([cloud accounts](cloud.md#once-per-fleet)). `dine relay enable --aws-callback` sets this up as `dine-connect-callback.service` (it is the one dine listener that answers the internet on purpose, so it is never on by default; add TCP 7843 to `.github/exposure.toml` when you turn it on), a process of its own, so restarting `dined` never stops it. It accepts only one-time codes the control plane issued. Calls that arrive while `dined` is down are kept and handled when it is back.

## Check that no traffic goes to n0

1. `dine relay` on any machine: every machine is at the fleet relay.
2. On each Linux machine, look for connections to n0's relays:

   ```sh
   for h in euc1-1 use1-1 usw1-1 aps1-1; do getent ahosts $h.relay.n0.iroh.link; done | awk '{print $1}' | sort -u > /tmp/n0
   ss -tnp | grep -F -f /tmp/n0 || echo "no connection to n0"
   ```

3. In the app, the browser's network panel shows WebSockets only to your relay.

A separately hosted web app or the desktop app learns the relay from `config.json`: run `dine web-config` again and replace the file.

## Undo

```sh
dine relay reset
dine relay disable
```

`dine relay reset` (on any machine) moves the fleet back to n0's relays. Then `dine relay disable` on the relay's machine stops the relay.

## Related

- [Relays](concepts/relays.md)
- [Self-hosting](self-hosting.md)
- [Add a second machine](second-machine.md)
