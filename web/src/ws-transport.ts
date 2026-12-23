// dined over a WebSocket, for a deployment that puts the app and one machine
// behind the same proxy. Each WebSocket is one stream: it carries, as binary
// messages, exactly the bytes an iroh bi-stream would. `?machine=<id>` asks
// that machine to forward the stream to another machine of its fleet.

import { type At, encodeFrame, encodeTermFrame, FrameDecoder, TermDecoder, type TermFrame } from "./codec.ts";
import type { Event, MachineInfo, Request, Response } from "./types";
import type { Replies, Term, TermEvent, Transport, Tunnel, Watch } from "./transport";

/** The part of the browser's WebSocket this uses. */
export interface SocketLike {
	binaryType: string;
	readonly readyState: number;
	onopen: (() => void) | null;
	onmessage: ((e: { data: unknown }) => void) | null;
	onclose: (() => void) | null;
	onerror: (() => void) | null;
	send(b: Uint8Array): void;
	close(): void;
}

const OPEN = 1;
/** The most of an agent's output held for a terminal that draws slower than it comes. */
const HELD = 8 << 20;

/** How a plain request to the WebSocket's address was answered. */
export interface ProbeReply {
	status: number;
	type: string;
}

/**
 * The sign-in session in front of dined (an OAuth proxy) is gone: the proxy
 * refuses the WebSocket. Nothing works again until the person signs in, so
 * the app stops reconnecting and asks them to.
 */
export class SignedOutError extends Error {
	constructor() {
		super("signed out: sign in again");
		this.name = "SignedOutError";
	}
}

/**
 * A browser never sees why a WebSocket failed to open, so after a failure
 * the transport asks the same address over http(s). The proxy answers 401
 * (or, configured for pages, a redirect to its sign-in) when the session is
 * gone; dined itself answers anything else.
 */
function sessionGone(r: ProbeReply): boolean {
	return r.status === 401 || r.type === "opaqueredirect";
}

const fetchProbe = (url: string): Promise<ProbeReply> => fetch(url, { redirect: "manual", cache: "no-store", credentials: "include" });

/**
 * The WebSocket address from the app's `config.json`, or null when it names
 * none. A relative address resolves against the page, with wss for an https
 * page and ws for an http one.
 */
export function websocketUrl(config: unknown, page: URL): string | null {
	const value = (config as { websocket?: unknown } | null)?.websocket;
	if (typeof value !== "string" || value === "") return null;
	const base = new URL(page);
	base.protocol = page.protocol === "https:" ? "wss:" : "ws:";
	let url: URL;
	try {
		url = new URL(value, base);
	} catch {
		return null;
	}
	return url.protocol === "ws:" || url.protocol === "wss:" ? url.href : null;
}

/** One WebSocket read as a byte stream. */
class Stream {
	private chunks: Uint8Array[] = [];
	/** The bytes in `chunks`. */
	private held = 0;
	private wake: (() => void) | null = null;
	private ended = false;
	private ws: SocketLike;
	/** The most bytes to hold for a reader that is behind. A WebSocket cannot be told to wait, so past this there is
	 * nothing more to read. What is sent still gets through. */
	most = Infinity;

	private constructor(ws: SocketLike) {
		this.ws = ws;
	}

	static open(make: (url: string) => SocketLike, url: string): Promise<Stream> {
		const ws = make(url);
		ws.binaryType = "arraybuffer";
		const s = new Stream(ws);
		return new Promise((resolve, reject) => {
			ws.onopen = () => resolve(s);
			ws.onclose = () => {
				reject(new Error(`cannot reach dine at ${url}`));
				s.end();
			};
			ws.onmessage = (e) => {
				if (e.data instanceof ArrayBuffer) s.hold(new Uint8Array(e.data));
				else if (ArrayBuffer.isView(e.data)) s.hold(new Uint8Array(e.data.buffer, e.data.byteOffset, e.data.byteLength));
			};
			// A close always follows an error.
			ws.onerror = () => {};
		});
	}

	private hold(b: Uint8Array) {
		if (this.ended) return;
		this.chunks.push(b);
		this.held += b.length;
		if (this.held > this.most) {
			this.chunks = [];
			this.end();
		}
		this.wake?.();
	}

	private end() {
		this.ended = true;
		this.wake?.();
	}

	/** The next bytes, or undefined once the socket has closed. */
	async read(): Promise<Uint8Array | undefined> {
		while (this.chunks.length === 0 && !this.ended) await new Promise<void>((r) => (this.wake = r));
		this.wake = null;
		const b = this.chunks.shift();
		this.held -= b?.length ?? 0;
		return b;
	}

	async send(b: Uint8Array): Promise<void> {
		if (this.ws.readyState !== OPEN) throw new Error("the connection closed");
		this.ws.send(b);
	}

	close() {
		this.ws.close();
		this.end();
	}

	/** Reads until `dec` yields a frame, or undefined if the socket closes first. */
	async frame<T>(dec: { push(b: Uint8Array): void; next(): T | undefined }): Promise<T | undefined> {
		for (;;) {
			const f = dec.next();
			if (f !== undefined) return f;
			const chunk = await this.read();
			if (!chunk) return undefined;
			dec.push(chunk);
		}
	}
}

/** Every machine of the fleet, through the one at the other end of the WebSocket. */
export class WsTransport implements Transport {
	private url: string;
	private make: (url: string) => SocketLike;
	private probe: (url: string) => Promise<ProbeReply>;
	private watches = new Set<Stream>();
	/** Set once the proxy said the session is gone; no socket opens after. */
	private signedOut = false;

	constructor(url: string, make: (url: string) => SocketLike = (u) => new WebSocket(u) as unknown as SocketLike, probe = fetchProbe) {
		this.url = url;
		this.make = make;
		this.probe = probe;
	}

	/** Opens a stream; when it cannot, finds out whether the session is gone. */
	private async open(url: string): Promise<Stream> {
		if (this.signedOut) throw new SignedOutError();
		try {
			return await Stream.open(this.make, url);
		} catch (e) {
			const plain = new URL(url);
			plain.protocol = plain.protocol === "wss:" ? "https:" : "http:";
			const reply = await this.probe(plain.href).catch(() => null);
			if (reply && sessionGone(reply)) {
				this.signedOut = true;
				throw new SignedOutError();
			}
			throw e;
		}
	}

	/** A machine not known by id yet (id "") is the one at the address. */
	private urlFor(m: MachineInfo): string {
		if (!m.id) return this.url;
		const u = new URL(this.url);
		u.searchParams.set("machine", m.id);
		return u.href;
	}

	private async send(m: MachineInfo, req: Request): Promise<Stream> {
		const s = await this.open(this.urlFor(m));
		await s.send(encodeFrame(req));
		return s;
	}

	async request(m: MachineInfo, req: Request): Promise<Response> {
		const s = await this.send(m, req);
		try {
			const r = await s.frame<Response>(new FrameDecoder());
			if (!r) throw new Error("closed before reply");
			return r;
		} finally {
			s.close();
		}
	}

	async requestStream(m: MachineInfo, req: Request): Promise<Replies> {
		const s = await this.send(m, req);
		const dec = new FrameDecoder();
		let open = true;
		return {
			next: async () => (open ? s.frame<Response>(dec) : undefined),
			close: () => {
				open = false;
				s.close();
			},
		};
	}

	/**
	 * Sends a request whose stream continues after an Ok reply (watch, attach,
	 * tunnel). Returns the stream and any bytes that arrived after the reply.
	 */
	private async switching(m: MachineInfo, req: Request): Promise<{ s: Stream; dec: FrameDecoder }> {
		const s = await this.send(m, req);
		const dec = new FrameDecoder();
		try {
			const r = await s.frame<Response>(dec);
			if (!r) throw new Error("closed before reply");
			if (r.result === "error") throw new Error(r.message);
			if (r.result !== "ok") throw new Error(`unexpected reply ${r.result}`);
		} catch (e) {
			s.close();
			throw e;
		}
		return { s, dec };
	}

	async watch(m: MachineInfo): Promise<Watch> {
		const { s, dec } = await this.switching(m, { op: "watch", usage: true });
		this.watches.add(s);
		return {
			next: async () => {
				const e = await s.frame<Event>(dec);
				if (!e) this.watches.delete(s);
				return e;
			},
		};
	}

	async attach(m: MachineInfo, agent: string, cols: number, rows: number, from: At): Promise<Term> {
		const { s, dec } = await this.switching(m, { op: "attach", agent });
		s.most = HELD;
		const term = new TermDecoder();
		term.push(dec.remainder());
		const send = (f: TermFrame) => s.send(encodeTermFrame(f));
		await send({ kind: "hello", hello: { interactive: true, cols, rows, from } });
		return {
			async next() {
				for (;;) {
					const f = await s.frame(term);
					if (!f) return undefined;
					const ev: TermEvent = { kind: f.kind, data: new Uint8Array(0), code: 0, status: "" };
					if (f.kind === "data") return { ...ev, data: f.data };
					if (f.kind === "status") return { ...ev, status: JSON.stringify(f.status) };
					if (f.kind === "exit") return { ...ev, code: f.code };
					if (f.kind === "at") return { ...ev, run: f.at.run, bytes: f.at.bytes, data: new TextEncoder().encode(f.at.modes) };
					if (f.kind === "resize") return { ...ev, cols: f.cols, rows: f.rows };
				}
			},
			write: (data) => send({ kind: "data", data }),
			resize: (cols, rows) => send({ kind: "resize", cols, rows }),
			close: async () => s.close(),
		};
	}

	tunnel(m: MachineInfo, workspace: string, port: number): Promise<Tunnel> {
		return this.raw(m, { op: "tunnel", workspace, port });
	}

	voice(m: MachineInfo, dictate: boolean): Promise<Tunnel> {
		return this.raw(m, dictate ? { op: "voice_stream", dictate } : { op: "voice_stream" });
	}

	/** A stream that switches to raw bytes after its reply. */
	private async raw(m: MachineInfo, req: Request): Promise<Tunnel> {
		const { s, dec } = await this.switching(m, req);
		let early: Uint8Array | null = dec.remainder();
		return {
			read: async () => {
				const first = early;
				early = null;
				return first?.length ? first : s.read();
			},
			write: (b) => s.send(b),
			close: async () => s.close(),
			free() {},
		};
	}

	/** Ends every watch; the caller watches again on fresh sockets. */
	reset() {
		for (const s of this.watches) s.close();
		this.watches.clear();
	}
}
