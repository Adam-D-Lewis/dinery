---
title: Relays
weight: 6
description: "How your devices reach your machines with no open port, and why the relay in between cannot read anything."
---

# Relays

Your machines do not accept connections from the internet: nothing listens on an open port. Instead every machine and device connects out, using [iroh](https://www.iroh.computer/), and a **relay** passes traffic between them.

```mermaid
flowchart LR
  phone[Phone or browser] -- encrypted --> relay[Relay]
  relay -- encrypted --> m1[Machine A]
  m1 <-. direct when possible .-> m2[Machine B]
```

- **End to end encrypted.** Every connection is QUIC with TLS 1.3 between the two ends, and both ends prove their key. The relay forwards bytes it cannot decrypt; it sees only which keys talk to each other.
- **Direct when possible.** Two machines that find a direct path to each other use it; the relay is the fallback. A browser cannot send the kind of traffic a direct path needs, so the web app, and the desktop and iPhone apps built on it, always go through the relay.
- **No discovery service.** The app learns each machine's key and relay from the machine itself, so dinery never asks a lookup service where your machines are.

## Which relay

By default dinery uses the free public relays run by n0, the company behind iroh. A fleet can run its own instead, on any machine with a public address and a DNS name:

```sh
dine relay enable --host relay.example.com --contact admin@example.com
dine relay set https://relay.example.com
```

The first runs the relay on that machine; the second moves every machine and device of the fleet onto it, with no public relay left as a fallback. A fleet's own relay admits only current members of the fleet, and drops a key the moment it leaves the fleet; a newcomer gets on only when the owner admits its key by name (`dine relay admit`).

## Read more

- [Self-hosted relay](../relay.md): setting one up, ports and checks.
- [Security](../security.md#an-attacker-on-the-internet): what an attacker on the internet can reach.
