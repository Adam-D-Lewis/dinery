// The connection layer: a transport (the wasm iroh node, or a WebSocket to
// one machine of the fleet when config.json names one), a watch per machine, and
// reconnects when the page returns to the foreground.

import type { At } from "./codec";
import init, { Node } from "../pkg/dine_web.js";
import type { HostOs, HostUsage, MachineInfo, PreviewPath, Request, Response, WorkspaceInfo } from "./types";
import { isPreviewLink } from "./preview-link";
import { previewOrigin } from "./preview-origin";
import { pairOrigin } from "./pairing";
import { IrohTransport, type Term, type Transport, type Tunnel } from "./transport";
import type { Replies } from "./transport";
import { SignedOutError, websocketUrl, WsTransport } from "./ws-transport";
import { filesBase } from "./artifact-files";
import { desktop, ios } from "./shell";
import { deviceKeyStore } from "./device-key";
import { deviceName } from "./device-name";
import { goToPath } from "./link";
import type { BellEntry } from "./inbox";
import { webPushBlocker } from "./push-ask";
import { configMachines, signInMachine, waitForAdmission } from "./admission";
import { fleetRelayFrom, httpsUrl } from "./fleet-relay";
import { loadPresets } from "./presets";
import { Cdp } from "./browser/cdp";
import type { ChromeLink } from "./browser/chrome";
import { pendingKey, perform, requestFor, type Op } from "./lifecycle";
import type { Row } from "./model";
import { connected, GRACE_MS, initial, lost, QUIET_MS, retryDelay, settle, type LinkState } from "./link-state";
import { clearShellCaches } from "./sw-cache";

const MACHINES = "dine.machines";
const RELAY = "dine.relay";
const DESKTOP_NOTIFY = "dine.notify.desktop";
const ADMISSION_POLL_MS = 3000;
/** The device key: the iPhone app's Keychain, or web storage. */
const deviceKeys = () => deviceKeyStore(ios?.keychain ?? desktop?.keychain ?? null, localStorage);

export type { Link } from "./link-state";

/** A machine, how its link reads (see `link-state`), and what it last reported. */
export interface MachineState extends LinkState {
	machine: MachineInfo;
	error: string | null;
	workspaces: WorkspaceInfo[];
	/** It has listed its sandboxes since the page loaded, so `workspaces` is what it has, not a blank start. */
	synced: boolean;
	/** Its latest resource use while online; absent from machines too old to send it. */
	usage?: HostUsage | null;
	/** How its previews open, as it said on connecting; absent from machines too old to say. */
	previews?: PreviewPath;
	/** Its operating system, as it said on connecting; absent from machines too old to say. */
	os?: HostOs;
}

/** Signing this device in to the first machine of config.json. */
export interface SignInState {
	/** The machine to sign in to, or null when config.json names none. */
	machine: MachineInfo | null;
	/** This device's key and name, for `dine device add` on the machine. */
	deviceKey: string;
	deviceName: string;
	/** Every machine config.json names: a code to join is taken only from one of them. */
	machines: MachineInfo[];
}

type Listener = () => void;

export class Dine {
	private transport!: Transport;
	/** Over iroh, for asking to join before this device is in the fleet. */
	private iroh: IrohTransport | null = null;
	private listeners = new Set<Listener>();
	private generation = 0;
	states = new Map<string, MachineState>();
	/** Previews open on this separate origin, so a page from a sandbox can never read the app's keys. */
	previewOrigin = "";
	/** Where "Add a device"'s QR code sends a browser (`pairOrigin`). */
	pairTo: { origin: string; phoneCanOpen: boolean } = { origin: globalThis.location?.origin ?? "", phoneCanOpen: true };
	/** The fleet's own relay, when it has one: every machine is dialed through it. */
	private fleetRelay: string | null = null;
	/** Null when the app reaches the fleet over a WebSocket, which needs no sign-in. */
	signIn: SignInState | null = null;
		/** The address every machine is reached through over a WebSocket, or null over iroh. */
	gateway: string | null = null;
	/** The id of the machine at the WebSocket's address, once it has said; null over iroh or before. */
	gatewayId: string | null = null;
	/** Over a WebSocket, where its machine serves documents' images (`artifact-files.ts`); null over iroh. */
	filesBase: string | null = null;
	/** Stops, starts and deletes the machines have not answered yet; see `lifecycle`. */
	pending = new Map<string, Op>();
	/** The fleet's machines have been listed by one of them, so a machine not in `states` is not in the fleet. */
	fleetKnown = false;
	/** The id of the machine that holds the fleet's state, once a machine has said. */
	controlPlane: string | null = null;
	/** The sign-in proxy in front of the fleet refused this page: nothing reconnects until it is reloaded to sign in. */
	sessionGone = false;

	/**
	 * The one place that picks the transport. With `websocket` in config.json
	 * the app reaches every machine of the fleet through the machine at that
	 * address, with no sign-in and no iroh; without it, over iroh.
	 */
	static async start(): Promise<Dine> {
		const config = await loadConfig();
		const page = new URL(location.href);
		const ws = websocketUrl(config, page);
		const d = new Dine();
		if (ws) {
			d.transport = new WsTransport(ws);
			// Until its fleet answers, the machine is known by the address.
						d.gateway = new URL(ws).host;
			d.filesBase = filesBase(ws);
			const m: MachineInfo = { id: "", name: d.gateway, relay: "" };
			d.states.set(m.id, fresh(m));
		} else {
			await init({ module_or_path: new URL(__DINE_WASM__, document.baseURI) });
			d.previewOrigin = previewOrigin(config, page);
			d.pairTo = pairOrigin(config, page);
			const keys = deviceKeys();
			const secret = await keys.get();
			const node = new Node(secret ?? undefined);
			if (!secret) await keys.set(node.secret());
			d.setFleetRelay(fleetRelayFrom(config, localStorage.getItem(RELAY)));
			d.iroh = new IrohTransport(node, () => d.fleetRelay);
			d.transport = d.iroh;
			for (const m of d.savedMachines()) d.states.set(m.id, fresh(m));
			d.signIn = { machine: signInMachine(config), deviceKey: node.id(), deviceName: deviceName(navigator.userAgent, desktop ? "desktop" : ios ? "ios" : null), machines: configMachines(config) };
		}
		d.watchAll();
		document.addEventListener("visibilitychange", () => {
			// iOS drops sockets in the background without telling the page.
			if (document.visibilityState === "visible") d.reconnect();
		});
		window.addEventListener("online", () => d.reconnect());
		// The desktop webview forgets the permission on restart; the app asks
		// again silently, since the user already said yes.
		if (desktop && localStorage.getItem(DESKTOP_NOTIFY) === "1") void Notification.requestPermission().then(() => d.emit());
		return d;
	}

	subscribe(l: Listener): () => void {
		this.listeners.add(l);
		return () => this.listeners.delete(l);
	}

	emit() {
		for (const l of this.listeners) l();
	}

	get signedIn(): boolean {
		return this.states.size > 0;
	}

	private savedMachines(): MachineInfo[] {
		try {
			return JSON.parse(localStorage.getItem(MACHINES) ?? "[]");
		} catch {
			return [];
		}
	}

	private setFleetRelay(relay: string | null) {
		if (relay === this.fleetRelay) return;
		this.fleetRelay = relay;
		if (relay) localStorage.setItem(RELAY, relay);
		else localStorage.removeItem(RELAY);
	}

	private saveMachines() {
		localStorage.setItem(MACHINES, JSON.stringify([...this.states.values()].map((s) => s.machine)));
	}

	/**
	 * For a device added on the machine with `dine device add`: asks the
	 * machine every few seconds until it answers, then joins its fleet.
	 */
	async waitUntilAdded(stop: AbortSignal): Promise<void> {
		const m = this.signIn?.machine;
		if (!m) return;
		const admitted = async () => (await this.request(m, { op: "list" })).result !== "error";
		if (await waitForAdmission(admitted, ADMISSION_POLL_MS, stop)) await this.join(m);
	}

	/** One request on the pair ALPN to `m`, as a device not in the fleet yet (docs/pairing.md). */
	async pair(m: MachineInfo, req: Request): Promise<Response> {
		if (!this.iroh) throw new Error("this app signs in through its website");
		return this.iroh.pair(m, req);
	}

	/** The machine a scanned code from "Add a device" is for, when config.json names it. */
	pairMachine(target: { machine: string }): MachineInfo {
		const m = this.signIn?.machines.find((x) => x.id === target.machine);
		if (!m) throw new Error("This code is for machines this app does not know. Open Add a device on a device of your own fleet.");
		return m;
	}

	/** This device is in the fleet: show the machine and learn the rest. */
	private async join(m: MachineInfo) {
		this.addMachines([m]);
		await this.refreshFleet(this.states.get(m.id)!).catch(() => {});
	}

	/** Adds machines learned from the fleet and starts watching only the new ones. */
	private addMachines(ms: MachineInfo[]) {
		let changed = false;
		for (const m of ms) {
			const s = this.states.get(m.id);
			if (s) {
				if (s.machine.relay !== m.relay || s.machine.name !== m.name) {
					s.machine = m;
					changed = true;
				}
				continue;
			}
			const added = fresh(m);
			this.states.set(m.id, added);
			void this.watchLoop(added, this.generation);
			changed = true;
		}
		if (changed) {
			this.saveMachines();
			this.emit();
		}
	}

	/**
	 * Every machine of the fleet, so new machines appear without signing in
	 * again. Over a WebSocket the machine at the address is known only by
	 * that until it answers: dined lists the machine answering first.
	 */
	private async refreshFleet(via: MachineState) {
		const r = await this.request(via.machine, { op: "fleet" });
		if (r.result !== "fleet") return;
		// Over a WebSocket the gateway machine does the dialing.
		if (!this.gateway) this.setFleetRelay(httpsUrl(r.relay));
		const self = r.machines[0];
		if (via.machine.id === "" && self) {
			this.states.delete("");
			this.gatewayId = self.id;
			via.machine = self;
			this.states.set(self.id, via);
		}
		this.addMachines(r.machines);
		this.controlPlane = r.control_plane ?? null;
		this.fleetKnown = true;
		this.emit();
	}

	/**
	 * Signs this device out: every machine forgets its key, and this browser
	 * forgets the key and the machines, then shows the sign-in screen. The
	 * machine closes this device's links as the revoke lands, so a dropped
	 * reply is expected; only a refusal stops it.
	 */
	async signOut(via: MachineInfo): Promise<void> {
		const key = this.signIn?.deviceKey;
		if (!key) return;
		const r = await this.request(via, { op: "revoke", id: key }).catch(() => null);
		if (r?.result === "error") throw new Error(r.message);
		await deviceKeys().remove();
		localStorage.removeItem(MACHINES);
		localStorage.removeItem(RELAY);
		await clearShellCaches().catch(() => {});
		location.reload();
	}

	/**
	 * Where fleet settings (credentials, connectors, agent defaults) are read
	 * and changed: the control plane. Any machine passes such requests on to
	 * it, so before the fleet is known the first machine stands in.
	 */
	fleetMachine(): MachineState | undefined {
		const all = [...this.states.values()];
		if (this.controlPlane) return this.states.get(this.controlPlane);
		return all.find((s) => s.link === "online") ?? all[0];
	}

	request(m: MachineInfo, req: Request): Promise<Response> {
		return this.transport.request(m, req);
	}

	/** A request answered in several frames (a streamed `propose`). */
	requestStream(m: MachineInfo, req: Request): Promise<Replies> {
		return this.transport.requestStream(m, req);
	}

	/** A voice stream to the machine holding the speech provider's key (docs/voice.md). */
	voice(m: MachineInfo, dictate = false) {
		return this.transport.voice(m, dictate);
	}

	/** Stops the row's agent, or stops, starts or deletes its sandbox. */
	act(row: Row, op: Op) {
		return perform(this.pending, () => this.emit(), pendingKey(row.machine.id, row, op), op, () => this.request(row.machine, requestFor(row, op)));
	}

	/** A raw byte tunnel to a port in a sandbox, with this device's key. */
	tunnel(m: MachineInfo, workspace: string, port: number): Promise<Tunnel> {
		return this.transport.tunnel(m, workspace, port);
	}

	/** The DevTools protocol of the sandbox's Chrome on `port`. */
	chrome(m: MachineInfo, workspace: string, port: number): Promise<ChromeLink> {
		return Cdp.open(this, m, workspace, port);
	}

	attach(m: MachineInfo, agent: string, cols: number, rows: number, from: At): Promise<Term> {
		return this.transport.attach(m, agent, cols, rows, from);
	}

	/**
	 * A link that opens one port as a page. With a preview origin: a fresh
	 * key granted that port, handed to the preview origin in the URL
	 * fragment, which never reaches a server. Without one, the machine's own
	 * one-time link: the port's address under its preview domain, or its
	 * home network address.
	 */
	async previewLink(m: MachineInfo, workspace: string, port: number): Promise<string> {
		if (!this.previewOrigin) {
			const r = await this.request(m, { op: "lan_preview", workspace, port });
			if (r.result !== "lan_preview") throw new Error(r.result === "error" ? r.message : `unexpected reply ${r.result}`);
			if (!isPreviewLink(r.url, workspace, port)) throw new Error("the machine sent an unexpected preview link");
			return r.url;
		}
		const key = new Node(undefined);
		try {
			const r = await this.request(m, { op: "grant_preview", workspace, port, key: key.id(), ttl_secs: null });
			if (r.result !== "granted") throw new Error(r.result === "error" ? r.message : `unexpected reply ${r.result}`);
			const grant = { secret: key.secret(), machine: m, workspace, port };
			const b64 = btoa(JSON.stringify(grant)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
			return `${this.previewOrigin}/__dine/open.html#${b64}`;
		} finally {
			key.free();
		}
	}

	/** Opens one port as a page. `go` opens the link: a window the caller
	 * opened during the tap (so popup blockers allow it), or the system browser. */
	async openPreview(m: MachineInfo, workspace: string, port: number, go: (url: string) => void) {
		go(await this.previewLink(m, workspace, port));
	}

	/** Asks for permission, subscribes this browser, and tells every machine. */
	async enableNotifications(): Promise<void> {
		if (desktop) {
			// No Web Push in WebKitGTK: the app notifies from its own connection.
			if ((await Notification.requestPermission()) !== "granted") throw new Error("This desktop cannot show notifications.");
			localStorage.setItem(DESKTOP_NOTIFY, "1");
			this.emit();
			return;
		}
		if (ios) {
			// The token stops here until dined can send through APNs (docs/ios.md).
			await ios.enablePush();
			throw new Error("This iPhone is registered for notifications, but your machines cannot send to the iPhone app yet. Use email for now.");
		}
		const blocked = webPushBlocker({ secure: globalThis.isSecureContext !== false, pushManager: "PushManager" in window && "serviceWorker" in navigator, iphone: isIos() });
		if (blocked) throw new Error(blocked);
		if ((await Notification.requestPermission()) !== "granted") throw new Error("Notifications are blocked for this site.");
		const online = [...this.states.values()].find((s) => s.link === "online");
		if (!online) throw new Error("No machine is online.");
		const r = await this.request(online.machine, { op: "push_key" });
		if (r.result !== "push_key") throw new Error("The machine did not return a push key.");
		const reg = await navigator.serviceWorker.ready;
		const sub = (await reg.pushManager.getSubscription()) ?? (await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: r.key }));
		for (const s of this.states.values()) await this.registerPush(s.machine, sub).catch(() => {});
		this.emit();
	}

	/** Machines learned later get this browser's subscription too. */
	private async registerPush(m: MachineInfo, sub?: PushSubscription | null) {
		sub ??= "serviceWorker" in navigator ? await (await navigator.serviceWorker.ready).pushManager?.getSubscription() : null;
		const keys = sub?.toJSON().keys;
		if (!sub || !keys?.p256dh || !keys.auth) return;
		await this.request(m, { op: "push_subscribe", endpoint: sub.endpoint, p256dh: keys.p256dh, auth: keys.auth });
	}

	get notificationsOn(): boolean {
		const granted = typeof Notification !== "undefined" && Notification.permission === "granted";
		return desktop ? granted && localStorage.getItem(DESKTOP_NOTIFY) === "1" : granted;
	}

	/** On the desktop (no Web Push), the bell's new agent messages pop up, only while the app runs. */
	announce(entries: BellEntry[]) {
		if (!desktop || !this.notificationsOn) return;
		for (const e of entries) {
			const n = new Notification(e.notice.title, { body: e.notice.text.split("\n")[0] ?? "", tag: e.notice.id, icon: "/brand/icon-192.png" });
			n.onclick = () => {
				void desktop?.focus();
				goToPath(e.notice.link);
			};
		}
	}

	reconnect() {
		if (this.sessionGone) return;
		this.transport.reset();
		this.watchAll();
	}

	private watchAll() {
		const gen = ++this.generation;
		for (const s of this.states.values()) void this.watchLoop(s, gen);
	}

	/**
	 * Watches one machine for as long as this generation lasts. A dropped
	 * watch is retried with backoff (`retryDelay`), and the machine stays on
	 * screen, reconnecting, for `GRACE_MS` before it reads as offline, so a
	 * restart of dined (every deploy) passes without a word.
	 */
	private async watchLoop(s: MachineState, gen: number) {
		let attempt = 0;
		this.down(s, gen);
		while (gen === this.generation) {
			try {
				const w = await this.transport.watch(s.machine);
				if (gen !== this.generation) return;
				Object.assign(s, connected());
				s.error = null;
				this.emit();
				void this.refreshFleet(s).catch(() => {});
				// Its agents' names and what the New agent screen offers.
				void loadPresets(s.machine.id, (req) => this.request(s.machine, req)).then(() => this.emit());
				if (this.notificationsOn && !desktop) void this.registerPush(s.machine).catch(() => {});
				for (;;) {
					const e = await w.next();
					if (e === undefined || gen !== this.generation) break;
					// The backoff starts over only once the machine has really answered.
					attempt = 0;
					if (e.event === "workspaces") {
						// Each connect and reconnect: the page checks it runs the bundle this machine carries.
						if (e.build) dispatchEvent(new CustomEvent("dine:build", { detail: e.build }));
						if (e.previews) s.previews = e.previews;
						if (e.os) s.os = e.os;
						s.workspaces = e.workspaces;
						s.synced = true;
					} else if (e.event === "usage") s.usage = e.usage;
					this.emit();
				}
			} catch (e) {
				if (e instanceof SignedOutError) return this.endSession();
				s.error = String(e instanceof Error ? e.message : e);
			}
			if (gen !== this.generation) return;
			this.down(s, gen);
			await new Promise((r) => setTimeout(r, retryDelay(attempt++)));
		}
	}

	/** Stops every watch loop for good and shows the signed-out screen. */
	private endSession() {
		this.sessionGone = true;
		this.generation++;
		this.emit();
	}

	/** The machine's watch is down: reconnecting now, offline once the grace runs out unless it is back by then. */
	private down(s: MachineState, gen: number) {
		Object.assign(s, lost(s, Date.now()));
		this.emit();
		const since = s.downSince;
		if (s.link === "offline" || since === null) return;
		// Redraw once the drop has lasted long enough to show (`showsReconnecting`).
		setTimeout(() => {
			if (gen === this.generation && s.downSince === since) this.emit();
		}, since + QUIET_MS - Date.now());
		setTimeout(() => {
			if (gen !== this.generation || s.downSince !== since) return;
			Object.assign(s, settle(s, Date.now()));
			if (s.link === "offline") s.usage = null;
			this.emit();
		}, since + GRACE_MS - Date.now());
	}
}

function fresh(m: MachineInfo): MachineState {
	return { machine: m, ...initial(Date.now()), error: null, workspaces: [], synced: false };
}

async function loadConfig(): Promise<unknown> {
	try {
		return desktop ? await desktop.config() : await (await fetch("/config.json", { cache: "no-store" })).json();
	} catch {
		return null;
	}
}

function isIos(): boolean {
	return /iPhone|iPad/.test(navigator.userAgent);
}

