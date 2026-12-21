---
title: Share with other people
weight: 26
description: Let several people use one fleet through your own sign-in proxy, each with a role and their own agents, credentials and profile.
---

# Share with other people

At the end of this guide several people sign in to your fleet's web app with their Google account (or whatever your sign-in proxy uses), each sees only their own agents, credentials and profile, and you decide who is an owner, a member or a viewer.

One person needs none of this: `dine app` and signed-in devices reach `dined` directly ([self-hosting](self-hosting.md#reaching-dinery-on-your-network)). This guide uses oauth2-proxy and Traefik as the example proxy.

## How it works

`dined` runs in LAN-open mode: besides its usual connections, it accepts the app's requests over a WebSocket on TCP 7435, with no device key. That port must sit behind an authenticating proxy, which tells `dined` who is signed in with one header, and proves it is the proxy with a shared secret ([internals](internals.md#lan-open-mode-temporary-off-by-default)).

> [!WARNING]
> Anyone who reaches port 7435 without going through the proxy could claim to be anyone, before the secret is in place. Firewall the port so only the proxy reaches it.

## Prerequisites

- The web app at an HTTPS address of yours, such as `https://dine.example.com/` ([self-hosting](self-hosting.md#reaching-dinery-on-your-network)).
- An authenticating proxy in front of it, such as Traefik with `forwardAuth` to oauth2-proxy, that sets `X-Auth-Request-Email` to the signed-in person's verified email on every request, replacing anything the client sent. With oauth2-proxy, `set_xauthrequest = true`, and list `X-Auth-Request-Email` in Traefik's `authResponseHeaders`.

## Steps

1. On the machine the proxy reaches, rerun the installer in LAN-open mode with the app's address:

   ```sh
   curl -fsSL https://dinery.aktech.app/install.sh | DINE_LAN_OPEN=1 DINE_APP_URL=https://dine.example.com/ sh
   ```

2. Make the shared secret, pin the proxy's address (`dined` then refuses any other address), and print the Traefik config:

   ```sh
   dine lan-proxy --address 192.0.2.1
   ```

   The config it prints looks like this. It never holds the secret: Traefik fills it in from its own environment.

   ```yaml
   http:
     routers:
       dine-ws:
         rule: 'Host(`dine.example.com`) && PathPrefix(`/ws`)'
         middlewares:
           - authentication   # your sign-in middleware (forwardAuth), first
           - dine-proxy-secret
         service: dine-ws
     middlewares:
       dine-proxy-secret:
         headers:
           customRequestHeaders:
             X-Dine-Proxy-Secret: '{{ env "DINE_PROXY_SECRET" }}'
     services:
       dine-ws:
         loadBalancer:
           servers:
             - url: http://10.0.0.10:7435/
   ```

3. Give Traefik's container `DINE_PROXY_SECRET` with the contents of `~/.config/dine/lan-proxy-secret` from `dined`'s machine, from your secret store, never from git. Templating works only in Traefik's dynamic configuration files.
4. Restart `dined` so it reads the pinned address:

   ```sh
   systemctl --user restart dined
   ```

5. List yourself as the owner, on the control plane: `dine user add you@example.com --role owner`. Nobody signs in until someone is listed; no header names an owner.
6. Add people in **Settings**, **Users**: their email and a role.

**What you should see:** each person signs in and sees only their own agents. Someone not on the list sees "You are not on the list: ask the owner to add you".

Every connection without the right secret is refused, from the first one, and so is every connection from an address on the internet.

## Roles

| Role | May |
| --- | --- |
| Owner | Everything a member may, plus edit the list of people and change what everyone shares: machine settings, the mail server, the fleet's GitHub App. |
| Member | Start agents, and see and control only the agents they started. Keep their own credentials and profile. |
| Viewer | Read only what is theirs or shared with them. Cannot open a terminal, start, stop or change anything. Their agents cannot either: a sandbox or orchestrator a person started before they became a viewer starts, stops, messages and changes no agent from its next request on, and their saved schedules start nothing (each run fails, saying why). |

Two people with the owner role are still two people: each sees only their own agents. The owner at the machine (`dine` on its command line) and the fleet's devices see and can stop every sandbox, so a runaway agent can always be stopped.

## What each person keeps to themselves

- **Credentials.** Each person stores their own in **Settings**, **Credentials**; two people can both have a `github`. An agent gets only the credentials of the person who started it. The fleet's devices, including the CLI on another computer (`dine ... --on <machine>`), act for the owner when exactly one person has the owner role: `dine new --cred <id> --on <machine>` can give an agent the owner's own sign-ins (`dine cred ls --on <machine>` shows their ids), never a member's. The machine itself, and the schedules and agents started by agents that run as it, use only the machine's own credentials.
- **Git identity.** **Settings**, **Agent defaults**, **Git identity**: their commits carry their own name and email.
- **Agent profile.** Instructions, skills, agents, commands and memory. A member's starts empty.
- **Workflows and schedules.** Only their owner sees and runs them, until shared.
- **Sandboxes, terminals, changes, published documents, notifications, Chrome profiles.**

`dined` enforces this, not only the app.

## Share something

Nothing is shared unless its owner shares it, item by item, with people by email or with everyone, read-only unless **Can edit** is chosen:

- In **Settings**, **Agent defaults**, each skill, file or the whole profile has a **Share** button. A shared skill whose name you already use arrives as `<name>-from-<sharer>`.
- In a workflow's or schedule's editor, **Share**. A shared workflow runs as the person who starts it, with their own credentials, unless its owner turns on **Runs use this workflow's credentials**.

**Shared with you** lists what others shared with you. Stopping a share reaches running sandboxes at their next profile update.

## Pictures

Each person shows as their sign-in picture when the proxy passes it in `X-Auth-Request-Picture` (Google and GitHub image hosts only), else their GitHub picture, else their initials. `dined` fetches pictures itself, so the browser never contacts a third party.

## Rotate the secret

Delete `~/.config/dine/lan-proxy-secret` on `dined`'s machine and restart `dined` (it makes a new one), put the new contents in `DINE_PROXY_SECRET`, and recreate Traefik's container. Connections are refused in between.

## Limits

- Roles apply only to the LAN-open port. A device signed in with `dine device add` and the machine's own command line keep full rights, as the fleet's owner; a device never speaks for another person.
- LAN-open on a worker: its gateway key passes people's requests to the other machines and the control plane, so the control plane must admit it as a sign-in gateway first. `dined` logs the command at start (`dine device add KEY --name '... LAN gateway' --gateway`, run on the control plane). That machine can then act for everyone signed in through it; on the control plane itself nothing more is needed.
- A device a person let in leaves the fleet when that person is removed or is no longer an owner.
- After a worker restarts, it refuses signed-in people until the control plane's list of people reaches it again.

## Related

- [Self-hosting](self-hosting.md)
- [Devices](concepts/devices.md)
