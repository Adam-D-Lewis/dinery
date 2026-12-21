---
title: Previews
weight: 4
description: Open a web page an agent serves in its sandbox, on this computer, your phone, or from anywhere.
---

# Previews

At the end of this guide you can open a page an agent serves inside its sandbox (a dev server on port 3000, a docs site on 8000) in your browser, with hot reload working.

When an agent starts a server, the app lists the port under the agent, with the page's title. You need no `--host 0.0.0.0` and no `allowedHosts` setting. How the page reaches you depends on where you open it ([previews](concepts/previews.md)).

| Where you open it | What you need |
| --- | --- |
| [This computer](#on-this-computer) | Nothing |
| [A phone or laptop on the same network](#on-the-home-network) | A machine with a private address (home network or tailnet) |
| [Anywhere, over HTTPS](#at-their-own-https-address) | A domain for previews and an HTTPS proxy |

## On this computer

1. Ask the agent to serve something, for example: "serve the site on port 8000".
2. Open it, in either of these ways:
   - In the app: the agent's **Ports** panel, then **Open**.
   - In the terminal, with the agent's workspace id from `dine ls`:

     ```sh
     dine open <workspace> 8000
     ```

     Leave out the port when the sandbox serves only one.

**What you should see:** the page opens in a new browser tab, on a `127.0.0.1` address of its own, different from the app's, so the page cannot read the app's data. From the app it is `http://127.0.0.1:7434/`, served while `dine app` runs. `dine open` prints a one-time link to it and serves it until you press Ctrl-C. The link opens once and leaves a cookie in that browser: another user of this computer who finds the port reaches nothing, and a request naming any host but `127.0.0.1:<port>` is refused. The browser gets the link from a page in a folder only you can read, never on a command line other users can see. To open it in another browser, run `dine open` again.

## On the home network

From the desktop app, the iPhone app or a phone browser, tapping a port opens it in the browser at the machine's home network address, for example `http://10.0.0.20:41237/`. No setup is needed when:

- the machine has a private address (`10.x`, `172.16.x` to `172.31.x`, `192.168.x`) or a tailnet address (`100.x`),
- the phone or laptop is on the same network or tailnet, and
- the machine's firewall lets it in.

Each tap makes a one-time link that works once, within 2 minutes. The page then stays open for 12 hours.

Every preview of one machine shares its address, and browsers share cookies across its ports, so dined reads each request before it reaches the sandbox: every request must carry this preview's cookie (not only a connection's first), no dine cookie of any preview reaches a sandbox or can be set by one, a request naming another host is refused, and a page of another port may only link to this one (anything else it sends, a WebSocket included, is refused). The pages' own cookies are still shared between the ports of one address; previews at their own HTTPS address (below) keep them apart.

To use another address, such as a tailnet address, rerun the installer with it (it keeps the setting on upgrade):

```sh
curl -fsSL https://dinery.aktech.app/install.sh | DINE_LAN_ADDR=100.64.0.5 sh
```

`DINE_LAN_ADDR=off` turns home network previews off. A machine with only a public address, like most cloud servers, needs the next section.

> [!WARNING]
> This is plain HTTP. Anyone who can watch your network can see the page. Use it on a network you trust, or over a tailnet, which encrypts it.

## At their own HTTPS address

Each port gets an address of its own, such as `https://3000-k3x9ab2q.example-preview.net/` for port 3000 of sandbox `k3x9ab2q`. It works from anywhere, on any device, in a normal browser tab.

### You need

- A domain used only for previews, on a **different registered domain** from the app: `example-preview.net` for an app at `dine.example.com`, never `preview.example.com`. Pages from a sandbox are code you did not write; on a sibling subdomain they could read cookies shared across `example.com`.
- A wildcard DNS record `*.example-preview.net` pointing at an HTTPS proxy you run (Traefik, Caddy, nginx), with a wildcard certificate for it.
- No sign-in proxy in front of the preview domain: dinery's one-time link is the sign-in.
- The web app at an HTTPS address of yours (`DINE_APP_URL`, [self-hosting](self-hosting.md#reaching-dinery-on-your-network)).

### Steps

1. On the machine the proxy reaches, rerun the installer with the preview settings. Use your own domain and addresses: `DINE_PREVIEW_LISTEN` is where `dined` serves previews (plain HTTP, for the proxy only), and `DINE_PREVIEW_PROXY` is the proxy's address (`dined` closes connections from any other):

   ```sh
   curl -fsSL https://dinery.aktech.app/install.sh | DINE_APP_URL=https://dine.example.com/ DINE_PREVIEW_DOMAIN=example-preview.net DINE_PREVIEW_LISTEN=10.0.0.10:7437 DINE_PREVIEW_PROXY=10.0.0.1 sh
   ```

2. On every other machine of the fleet, set the domain alone. These machines open no port; their previews reach the proxy's machine over the fleet's encrypted connection.

   ```sh
   curl -fsSL https://dinery.aktech.app/install.sh | DINE_PREVIEW_DOMAIN=example-preview.net sh
   ```

3. Route every `*.example-preview.net` to `DINE_PREVIEW_LISTEN`. With Traefik:

   ```yaml
   http:
     routers:
       dine-previews:
         rule: 'HostRegexp(`^[0-9]+-[a-z0-9]{8}\.example-preview\.net$`)'
         service: dine-previews
         tls:
           certResolver: letsencrypt
           domains:
             - main: "*.example-preview.net"
     services:
       dine-previews:
         loadBalancer:
           servers:
             - url: http://10.0.0.10:7437/
   ```

4. Tap a port in the app.

**What you should see:** the page opens at `https://<port>-<sandbox>.example-preview.net/`. Pasting that plain address into a browser where you are signed in to the web app works too: it asks you to tap **Open preview** once, then loads. It opens the previews of exactly the sandboxes your agents list shows you, on any machine of the fleet. When it cannot, it names each machine it asked and why that machine does not have the sandbox.

`DINE_PREVIEW_DOMAIN=off` removes all three settings.

### What keeps previews safe

- Each port is its own address, so one preview cannot read another's pages, cookies or storage.
- Only someone signed in to the app can open a preview. The cookie that lets a browser in is kept for that one address, and the sandbox never sees it.
- A page of one sandbox cannot make your browser send requests to another sandbox's preview.
- Every opened preview is written to the sandbox's audit log, with who opened it.
- A session lasts 12 hours. Signing the device out, or deleting the sandbox, ends it.

A page can still set a cookie for the whole preview domain from script. To stop that, list the preview domain in the [Public Suffix List](https://publicsuffix.org/submit/) (private section); until then, open previews of sandboxes you do not trust in a separate browser profile. Also keep the proxy's access log off for this route: the one-time link carries its token in the URL.

### Sandboxes on other machines

Previews of a sandbox on another machine go through the machine the proxy reaches, over the fleet's encrypted connection. That machine only passes bytes on; the sandbox's own machine checks the link and cookie and writes the audit log. The proxy's machine must run in LAN-open mode ([users](users.md)).

## A preview origin instead of a domain

If you host the web app yourself, a second HTTPS origin serving the same files also works, with no wildcard DNS. Add it to the app's `config.json` next to `index.html`:

```json
{ "previewOrigin": "https://example-preview.net" }
```

It must be HTTPS and on a different registered domain from the app. A service worker there carries each request to the sandbox over dinery's encrypted connection, from anywhere. `dine app` does this for you on `127.0.0.1:7434`.

## What agents are told

Every agent gets a `dine-preview` skill. It tells the agent that servers it starts show up under Ports and to tell you the port, never a `localhost` address. With a preview domain set, it gives the agent the real `https://<port>-<sandbox>.<domain>/` address to hand you. An agent cannot make a link that lets anyone in: only your signed-in app can.

## Related

- [Previews](concepts/previews.md): how previews work.
- [Self-hosting](self-hosting.md#ports): the ports involved.
- [Desktop app](desktop.md#previews-open-in-your-browser)
