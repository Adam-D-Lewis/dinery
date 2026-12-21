---
title: Self-hosting
weight: 14
description: Run dinery on your own machines, reach it on your network, and back it up.
---

# Self-hosting

dinery runs entirely on machines you own: there is no account and no hosted service. This page is the map: one machine, a fleet of several, how they reach each other, reaching the app on your network, the ports involved, and backups. At the end you know what runs where and what to keep safe.

Install first: [Install](install.md).

## One machine

After the installer finishes, that machine is a complete fleet of one:

- `dined` runs as a systemd user service and owns everything: sandboxes, agents, credentials, settings.
- It is the fleet's **control plane**: it keeps the fleet's credentials, profile, schedules and workflows in `~/.local/share/dine/state.db`, every secret sealed under a key in `~/.config/dine/db.key` ([control plane](control-plane.md)).
- Use it from the same computer with the CLI (`dine new`, `dine ls`, `dine attach`) and the web app (`dine app`, then http://127.0.0.1:7433/).
- Use it from a phone or another computer by signing that device in: open the app there, and approve the code it shows from a signed-in device or with `dine device approve <code>` on the machine ([phone app](ios.md), [desktop app](desktop.md)). The device connects through a relay (below), end to end encrypted, with no port opened.
- A phone with nothing else (no domain, no proxy, no second machine, no iPhone app build) opens the web app from the machine itself, on the same Wi-Fi: see [A phone on the same Wi-Fi](#a-phone-on-the-same-wi-fi).

### A phone on the same Wi-Fi

1. On the machine: `dine lan-app on`. `dined` serves the web app on the machine's private network address and prints it, for example `http://10.0.0.20:7433/`. It keeps serving it after restarts, until `dine lan-app off`; `dine lan-app` shows whether it is on.
2. On the machine, open the web app: `dine app`, then http://127.0.0.1:7433/. Go to Profile, Devices, **Add a device**, choose **Browser**. The QR code now points at `http://10.0.0.20:7433/pair#...`, not at 127.0.0.1.
3. Scan it with the phone's camera, on the same Wi-Fi (or the same tailnet). The phone opens the app and shows a code such as `BCDF-GHJK`; the machine's Add a device shows the phone and the same code. Check they match, then **Approve** ([pairing](pairing.md)). The phone is signed in; bookmark the page or add it to the Home Screen.

The phone talks to the machine through a relay like any device, end to end encrypted; only the page itself comes from the machine over the network. `dined` serves nothing on that address but the app's files and `config.json` (the fleet's machines and relay), and listens only on a private (10/8, 172.16/12, 192.168/16) or tailnet (100.64/10) address, never a public one. `DINE_LAN_ADDR` picks the address when the detected one is wrong; with `DINE_LAN_ADDR=off` there is none and `dine lan-app on` refuses.

**The risk.** The page comes over plain HTTP. Anyone who can change traffic on that network (a shared or open Wi-Fi, a compromised router, someone spoofing the machine's address) can serve the phone a different page under the same address. That page runs with the phone's device key: it can read the key from the browser's storage and control every agent of your fleet, from anywhere, until you sign the phone out (`dine revoke`, or Profile, Devices). Use it only on a network you trust, or over a tailnet, which encrypts the traffic. It is off by default; turn it off with `dine lan-app off` once the phone has an HTTPS address or the iPhone app.

**What does not work on that page.** Browsers keep some features for HTTPS pages, and the app says so where you meet them:

- Sending files (drop, paste or attach): refused, naming the file, since the browser gives the page no SHA-256 (`crypto.subtle`).
- Notifications (Web Push) and working offline: no service worker. Settings, Notifications says notifications need HTTPS; email still works.
- Voice and dictation: no microphone.
- Copy buttons fall back to the older copy command; when the browser refuses that too, the app says to select the text and copy it.
- Previews open through the machine's LAN address, as they do without a preview domain ([previews](previews.md)).

`dine machine check` lists what the machine has and lacks, with the command that fixes each item.

## A fleet of machines

Add a machine (a home server, a cloud VM) with `dine invite` on a machine of the fleet and `dine join <token>` on the new one: [Add a second machine](second-machine.md) has the steps. `dine fleet` lists machines and devices; `dine revoke <id>` removes one for good; `dine machine rename <id|name> <new name>` renames a machine. Machines keep each other's membership list in sync every 30 seconds and on every change.

What each machine does in a fleet:

- The **control plane** (the first machine, unless you hand it on with `dine machine set --control-plane --to MACHINE` there) holds the fleet's state. It needs no port, certificate or DNS name of its own.
- **Workers** run sandboxes and ask the control plane for exactly the credentials each sandbox is granted. They keep no fleet state on disk beyond a sealed copy of their own sandboxes' credentials.
- When the control plane is down, running agents keep running everywhere; starting agents, schedules and changing settings wait for it ([control plane](control-plane.md#when-the-control-plane-is-down)).
- New agents and schedules can run on any machine; the app and `dine new` let you choose, and schedules pick the machine with the most free memory.

Credentials you grant from a worker's own command line are refused: a worker's local socket proves nothing to the control plane. Grant credentials from the app, or start the agent on the control plane ([control plane](control-plane.md#the-grant-ledger)).

## Relays: how machines and devices reach each other

Every connection is iroh (QUIC). Machines and devices try to connect directly; when they cannot (NAT, a browser, which cannot send UDP), traffic goes through a relay. A relay forwards encrypted packets and sees only ciphertext and public keys.

### Default: n0's public relays

With no setting, dinery uses the public iroh relays run by n0, the company behind iroh. Nothing to set up. dinery never uses n0's discovery (DNS) service: devices learn each machine's relay from the fleet list and `dine web-config`.

### Your own relay

Run the fleet's own relay on any member machine with a public IP address; it admits only current fleet members. [Self-host a relay](relay.md) has the steps (`dine relay enable`, then `dine relay set`).

`DINE_RELAY=<url>` in one `dined`'s environment points that machine at a relay before it joins a fleet; once the fleet has a relay set, the fleet setting wins.

## Reaching dinery on your network

There are three ways to open the web app, and two ways to open previews of ports your agents serve.

**The web app:**

1. **`dine app`** on a computer with dinery installed: http://127.0.0.1:7433/. Loopback only. **`dine lan-app on`** also serves it on the machine's private address, for phones on the same Wi-Fi, over plain HTTP ([A phone on the same Wi-Fi](#a-phone-on-the-same-wi-fi)).
2. **Any static host over HTTPS**, signing devices in as above. Serve the files of a release's `dine-web-<version>.tar.gz` (or `web/dist` from a build), and put the output of `dine web-config` next to `index.html` as `config.json`, so the app knows which machine to sign in to. Phones need HTTPS. `scripts/web-pull.sh` keeps a static host on the newest signed build ([deploy](deploy.md#a-separately-hosted-web-app)).
3. **LAN-open mode, behind your own sign-in proxy** (optional; one machine needs none of it). Install with `DINE_LAN_OPEN=1 DINE_APP_URL=https://dine.example.com/`; `dined` then also accepts the app's requests as WebSockets on TCP 7435, with no device key. Whoever reaches that port with the right `Origin` and the proxy's secret controls every agent in the fleet, so it must sit behind an authenticating proxy (for example oauth2-proxy with Traefik). Every connection without the secret is refused, and only private, link-local and loopback sources are answered. `dine lan-proxy --address <proxy ip>` sets up the shared secret, pins the proxy's address and prints a Traefik config. The proxy can also tell dinery who is signed in, and each person gets a role. [users](users.md) is the full setup.

### Moving work from a terminal

The [moving work](work-handoff.md) one-line commands (`curl -fsSL https://dine.example.com/handoff | sh`) reach `dined` over plain HTTPS from a terminal that has no sign-in cookie, so in LAN-open mode the proxy needs one more route: exactly these paths, to the same port 7435, without sign-in. `dined` answers them only with a one-time code or device token it handed out, and never reads who the request says it is; the route must still drop the sign-in headers a client could send, and set `X-Dine-Public`, on which `dined` refuses anything but these requests ([API](api.md#8-moving-work-over-plain-http)). With Traefik, beside the `dine-ws` route of [users](users.md):

```yaml
http:
  routers:
    dine-handoff:
      rule: 'Host(`dine.example.com`) && (Path(`/handoff`) || PathRegexp(`^/handoff/(device|token|upload|finish|[a-z2-7]{52}(/pack)?)$`))'
      priority: 200
      middlewares:
        - dine-public
        - dine-public-rate
        - dine-proxy-secret
      service: dine-ws
  middlewares:
    dine-public:
      headers:
        customRequestHeaders:
          X-Auth-Request-Email: ""
          X-Auth-Request-Picture: ""
          X-Dine-Public: "1"
    dine-public-rate:
      rateLimit:
        average: 2
        period: 1s
        burst: 60
```

The script sends work in requests of at most 8 MiB, so the proxy's request timeouts (Traefik's default `readTimeout` is 60 s) need no change.

**Previews** ([previews](previews.md)):

- **Their own HTTPS address** (recommended behind your own proxy): `https://<port>-<sandbox>.<preview domain>/`, one origin per port, through your HTTPS proxy with a wildcard certificate. Set `DINE_PREVIEW_DOMAIN`, `DINE_PREVIEW_LISTEN` and `DINE_PREVIEW_PROXY` on the machine the proxy reaches and `DINE_PREVIEW_DOMAIN` on the others; [previews](previews.md#at-their-own-https-address) has the proxy route.
- **A preview origin:** a second HTTPS origin on a different registrable domain from the app (`https://example-preview.net` for an app at `https://dine.example.com`), serving the same files, named as `previewOrigin` in `config.json`. Works from anywhere, nothing listens on your network.
- **Home network:** without a preview domain, `dined` opens a one-time listener on the machine's private (or tailnet) address. Works when your phone is on the same network. `DINE_LAN_ADDR` picks the address, or `off` turns it off.

## Ports

No TCP port listens on a public interface by default; iroh's UDP socket accepts only key-authenticated QUIC.

| Port | Where | When | What |
| --- | --- | --- | --- |
| UDP, picked by the system | every machine | always | iroh. Connects out to relays and peers, and takes direct QUIC connections from fleet members; nothing to open or forward. |
| Unix socket `$XDG_RUNTIME_DIR/dine/dined.sock` | every machine | always | The CLI and `dine app`. Mode 0600, owner only. |
| TCP 7433 and 7434 on 127.0.0.1 | your computer | while `dine app` runs | The web app, and its preview origin on the next port. |
| TCP 7433 on the private or tailnet address | one machine | `dine lan-app on` only | The web app's files and `config.json` for a phone on the same network, plain HTTP ([above](#a-phone-on-the-same-wi-fi)). |
| TCP 7435 on 0.0.0.0 | one machine | LAN-open mode only | The web app's requests through your sign-in proxy. Firewall it so only the proxy reaches it. |
| `DINE_PREVIEW_LISTEN` (for example TCP 7437) | the machine the HTTPS proxy reaches | preview domain only | Previews at their own address, plain HTTP from the proxy. `dined` closes connections from addresses `DINE_PREVIEW_PROXY` does not name. Other machines' previews arrive over the fleet, with no port of their own. |
| TCP, picked per preview | the machine running the sandbox | home-network previews only | One listener per previewed port, on the private or tailnet address only. |
| TCP 443, TCP 80, UDP 7842 | the relay host | self-hosted relay only | The relay (and its TLS-ALPN certificate challenge), iroh's captive-portal probe, and address discovery. |
| TCP 7843 | the relay host | `dine relay enable --aws-callback` only | AWS's CloudFormation callback ([cloud accounts](cloud.md)). |
| TCP 7436 on 127.0.0.1 | the relay host | self-hosted relay only | `dined` answering the relay's membership checks. Never open it. |

## Configuration

Most settings are made with commands and kept by `dined`; you never edit a file by hand.

| Where | What | How to change |
| --- | --- | --- |
| The control plane's database | Credentials, connectors, profile, people and roles, notifications and mail, default networks, schedules, workflows | The app's Settings, `dine cred`, `dine profile`, `dine mail`, `dine net default`, `dine schedule`, `dine workflows` |
| `~/.local/share/dine/machine.json` | This machine's hosts on its own network that sandboxes may reach, private networks, memory ceiling, stall window | `dine machine set --lan-hosts` and `--network` (`dine machine show` lists them); everything, the memory ceiling and stall window included, in Settings > Machines |
| The fleet log | Machine names, members, the control plane, the fleet relay | `dine machine rename`, `dine revoke`, `dine machine set --control-plane`, `dine relay set` |
| `~/.local/share/dine/lan-app` | Present while the web app is served on the private address for phones on the same Wi-Fi | `dine lan-app on`, `dine lan-app off` |
| `~/.local/share/dine/update.json` | Self-update: on or off, channel, interval, release repository | `dine update ...` ([deploy](deploy.md#dine-update)) |
| `dined.service` environment | `DINE_APP_URL`, `DINE_LAN_ADDR`, `DINE_PREVIEW_*`, LAN-open | Rerun the installer with the variable set ([install.md](install.md#what-the-installer-does)) |

Other environment variables `dined` reads, set in a systemd drop-in (`systemctl --user edit dined`) when you need them:

| Variable | What it does |
| --- | --- |
| `DINE_RELAY=<url>` | The relay for a machine not yet in a fleet with a fleet relay. |
| `DINE_BACKEND=msb\|gvisor` | Force the sandbox backend instead of detecting KVM. |
| `DINE_LAN_ORIGINS=<origins>` | Extra origins LAN-open mode accepts besides `DINE_APP_URL`'s (comma separated). |
| `DINE_PREVIEW_DOMAIN=<domain>`, `DINE_PREVIEW_LISTEN=<ip:port>`, `DINE_PREVIEW_PROXY=<ip>[,<ip>]` | Previews at `https://<port>-<sandbox>.<domain>/` through your HTTPS proxy, which sends `*.<domain>` to `<ip:port>` on one machine; only the proxy's addresses may connect. Other machines set the domain alone. The installer takes and keeps them ([previews](previews.md#at-their-own-https-address)). |
| `DINE_DB_KEY_FILE=<path>` | Where the database key file is, instead of `~/.config/dine/db.key`. |
| `DINE_IDLE_PAUSE=<duration>` | When idle sandboxes give their memory back ([pause.md](pause.md)). |

## Backups

What to keep, per machine:

| What | Where | Why |
| --- | --- | --- |
| The data directory | `~/.local/share/dine` | The machine's identity, fleet log, sandbox records and, on the control plane, `state.db` with every credential and setting. |
| The database key | `~/.config/dine/db.key` (or the file systemd's `LoadCredential=` names) | Every secret in the data directory, the machine's own identity included, is sealed under it. |
| The LAN-open proxy secret | `~/.config/dine/lan-proxy-secret` | Only in LAN-open mode. Without it `dined` makes a new one, and your proxy's header must be set again. |

**Keep the key apart from the data.** A copy of the data directory alone opens nothing and cannot connect as the machine. A backup that holds both is as good as the machine's keys. Put the key in a password manager or another place your home directory backup does not reach.

- **Restore:** put the data directory back, put the key file back at the same path, and start `dined`. It starts as the same machine, with its sandboxes and (on the control plane) its credentials.
- **Lost key, worker:** move `~/.local/share/dine/identity` aside, start `dined` (it makes a new identity), and add the machine to the fleet again with `dine invite` and `dine join`. Its sandboxes' credentials come from the control plane again.
- **Lost key, control plane:** the machine cannot be itself again, and the sealed credentials are gone. Move `identity` aside as for a worker, rejoin the fleet, make it the control plane again (`dine machine set --control-plane`), and add the credentials again.
- **Your agents' work** lives in the repositories inside each sandbox. Push it to its git remote; sandbox disks are not part of this backup.

To keep the key off the disk in the clear, systemd can hand `dined` an encrypted credential (`LoadCredentialEncrypted=dine-db-key:<file made by systemd-creds encrypt>`); dinery does not set this up for you, and it has not been tried widely ([deploy](deploy.md#backing-up-and-restoring-a-machine)).
