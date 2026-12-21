---
title: Add a second machine
weight: 12
description: Join another computer to your fleet with dine invite and dine join, so agents can run on either.
---

# Add a second machine

At the end of this guide your fleet has two machines (a laptop and a home server, say), every signed-in device sees both, and you choose where each agent runs.

The first machine stays the fleet's [control plane](control-plane.md): it keeps the credentials and sends each sandbox on the new machine only what it was granted ([machines](concepts/machines.md)).

## Prerequisites

- dinery installed on both machines ([Install](install.md)). Nothing else on the new one: do not sign any device in to it first. A machine that already has signed-in devices or other machines cannot join; `dine join` says "join from a fresh dine install".
- Both machines can reach the internet. No port needs to be opened; machines connect through the relay.

## Steps

1. On a machine already in the fleet:

   ```sh
   dine invite
   ```

   It prints a `dine join <token>` line. The token works once and expires in 10 minutes.
2. On the new machine, run that line:

   ```sh
   dine join dine-invite-...
   ```

   It prints `joined the fleet; its devices will see this machine on their next connect`.
3. Check, on either machine:

   ```sh
   dine fleet
   ```

`dined` on the new machine restarts once, as a worker. If it was used on its own before and has credentials or other settings of its own, the control plane takes them in ([Importing the old state](control-plane.md#importing-the-old-state)); from then on `dine cred ls` on it lists the control plane's credentials, the same as on every other machine.

**What you should see:** `dine fleet` lists both machines. Signed-in devices show the new machine without signing in again, and **New agent** in the app lets you pick which machine it runs on.

## Name it

A machine shows under its host name (a Mac without its `.local`), or `DINE_NAME` when that is set for `dined`. To rename one everywhere:

```sh
dine machine rename box-1 "Home server"
```

## Start agents on it

- **In the app:** pick the machine in **New agent**. Schedules and workflows can name a machine too, or `any`, which picks the one with the most free memory.
- **In a terminal on the new machine:** `dine new` starts the agent there.

> [!NOTE]
> On the new machine (a worker), `dine new --cred ...` is refused: a worker's own command line cannot prove to the control plane that you asked. So are `dine cred add` and other changes to the fleet's credentials, people, schedules and workflows. Do those from the app or on the control plane, or sign that command line in with `dine device key` (the control plane admits the key: run the `dine device add` it prints there), which lets anything running as your user on that machine act as a device of the fleet.

## Check a machine's role

```sh
dine machine check
```

It lists what this machine needs as the control plane or as a worker, what is missing, and the command that fixes each item.

## When the control plane is off

Running agents keep running on every machine. Starting agents, schedules and changing settings wait until it is back. To make another machine the control plane, run this on that machine:

```sh
dine machine set --control-plane
```

## Remove a machine

On any other machine of the fleet:

```sh
dine fleet
dine revoke <id>
```

It is removed for good, on every machine within seconds.

## Related

- [Machines](concepts/machines.md)
- [Control plane](control-plane.md)
- [Self-hosting](self-hosting.md): relays, ports and backups for a fleet.
- [Mac](macos.md): a Mac joins the same way.
