# Adding a device without a terminal

A new phone, laptop or browser joins the fleet the way a TV signs in to a streaming account (OAuth 2.0 Device Authorization Grant, RFC 8628): it shows a code, and someone already signed in enters that code and approves. No terminal, no key to copy. `dine device add <key> --name <name>` on a machine still works, folded under "Use a terminal instead".

## Two ways in

Both start on a device that is already signed in, in Profile, Devices, **Add a device**:

1. **Type the code.** The new device's sign-in screen shows a code such as `BCDF-GHJK`. Type it in Add a device: it shows the device's name and key; **Approve** lets it in.
2. **Scan the QR code.** Add a device also shows a QR code. The new device's camera opens it (`dinery://pair#t=<code>&m=<machine>` for the iPhone app, this app's `/pair#t=<code>&m=<machine>` page in a browser), and the device shows a code. Add a device then shows that device and its code: check it is the code on your new device, and **Approve**.

On the machine's own page (`dine app`, http://127.0.0.1:7433/) a browser's QR code would point at 127.0.0.1, which a phone cannot open. With `dine lan-app on` it points at the app the machine serves on its private address instead, for example `http://10.0.0.20:7433/pair#t=<code>&m=<machine>`, so a phone on the same Wi-Fi opens it; without it, Add a device says to run `dine lan-app on`. The steps, the risk of a plain HTTP page, and what does not work there: [self-hosting.md](self-hosting.md#a-phone-on-the-same-wi-fi).

Nothing ever asks you unprompted: a device asking to join shows up only in Add a device, after you typed its code or showed the QR code it scanned.

Once in, the device is added like `dine device add` adds it, under the name it gave, and every owner gets a **Device added** notification (email, push and the bell, unless they turned it off), saying which device or person let it in.

## How it works

The codes are those of the terminal sign-in ([work-handoff.md](work-handoff.md)) in `crates/dine/src/handoff_auth.rs`, kept apart: a terminal's code never lets a device in, nor the other way round.

- A device not in the fleet dials the machine named in its `config.json` on ALPN `dine/pair/1`. iroh proves which key it holds; that key, never one it names, is the one let in. It may send only `pair_start`, `pair_poll` and `pair_redeem` (a scanned code, which it uses up and which starts the same request).
- The user code is 8 letters from 20 (34 bits). `pair_lookup` and `pair_decide` with a code that fits no device count against the person or device asking: 10 a minute.
- An invite is 256 random bits, kept only as its SHA-256, for 5 minutes, used by the first device that scans it. Its maker sees that device and its code (`pair_invite_status`) and approves it with `pair_decide`, so a copy of the QR code someone else scanned first shows up as a different device and code, and is not let in unless approved.
- The device learns it is in by polling (`pair_poll`), after dined has added its key: a device dined could not add is told it was refused.
- A `dinery://` link reaches the iPhone app only if no other app claimed the scheme; a code that reached another app still needs your approval of that device and its code.

## The first device

A fleet with nothing signed in yet has nobody to type the code in. On the machine, `dine device approve BCDF-GHJK` (the code the new device shows) lets it in as Add a device would, naming the device it let in. A wrong or used code changes nothing.

## Who may let a device in

The owner at the machine, a device already in the fleet, and a person signed in through the sign-in proxy with the owner role. Never the LAN-open app without a person, a member, or a viewer: a new device gets a device's rights over the whole fleet.

A device that let others in takes them with it when it leaves: signing out a stolen phone (`dine revoke`, or Profile, Devices) also signs out every device it approved, and those they approved. That holds when the device passed on a signed-in person's request too (`AsUser`): the device that passed it on is the approver. So a device a person let in through the website (the LAN gateway's key passes their requests on, on its own machine too) leaves if the gateway is ever revoked. The person who approved is recorded as well, and their devices leave once they are no longer listed as an owner: removing a person removes what they let in. Only the control plane lets a device in: a new device's sign-in page asks it (`config.json` lists it first), and Add a device asks it, so no worker stands between the approver and the key. It records who approved each device in its database (so the record moves with the role), before the key is added, and revokes those devices when the approver leaves, as soon as it learns of it. A sign-in gateway's own key, with nobody signed in, lets nobody in. Signing out an old phone therefore also signs out what was added from it: add new devices from the device you keep.

## Limits

- At most 16 devices wait per machine, one per key (asking again replaces its request), each for 10 minutes; 30 new requests a minute per machine; 16 pair connections at once, each closed after 20 seconds without a request. Terminals waiting have their own room, and so does a device that scanned a QR code.
- At most 16 invite codes open per machine; 20 unknown device or invite codes a minute per machine.
- Anyone who knows a machine's id can ask, so these limits can be filled to keep others from asking for a while, and a client that keeps polling holds a connection for up to 11 minutes at a time: the relay hides where a connection comes from, so there is no limit per address. `dine device add` still works then. A request never reaches a person unless they type its code or show the QR code it scanned.
- A scanned QR code is checked by eye: Add a device shows the device and code that scanned it, and you compare that code with your new device before approving. A copied code shows up as a different device and code; approve only a code your own device shows.
- The record of who approved a device lives on the machine that added it, not in the fleet log (an older dined could not verify a log entry that carried it). If that machine is removed, or loses the file, its devices no longer follow their approver out.
- A fleet on its own relay ([relay.md](relay.md)) admits only its members, so a new device cannot reach a machine there to ask for a code until the owner admits its key on the relay's host (`dine relay admit KEY`). `dine device add KEY` needs no relay change.
- A cascade happens on the machine that added the device: when that machine is off, the devices stay until it is back.
