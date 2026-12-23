// How the app reaches dined: over iroh (the wasm node), or over a WebSocket
// to one machine that forwards to the rest of its fleet (ws-transport.ts).
// Dine picks one at startup; screens only see these shapes.

import type { At } from "./codec";
import type { Node } from "../pkg/dine_web.js";
import type { Event, MachineInfo, Request, Response } from "./types";
import { dialed } from "./fleet-relay";

export interface Watch {
	/** The next event, or undefined when the stream ends. */
	next(): Promise<Event | undefined>;
}

/** The replies to one request that answers in several frames (a streamed `propose`). */
export interface Replies {
	/** The next reply, or undefined once the stream has ended. */
	next(): Promise<Response | undefined>;
	/** Hangs up: the machine stops the work. */
	close(): void;
}

export interface TermEvent {
	/** `data`, `status`, `exit`, `resize` (the terminal's size, from here in the output on) or `at` (where the output from
	 * here on starts; its data sets the terminal's modes there). */
	kind: string;
	data: Uint8Array;
	code: number;
	/** The size, for `resize` events. */
	cols?: number;
	rows?: number;
	/** The status as JSON, for `status` events. */
	status: string;
	/** The place, for `at` events. */
	run?: number;
	bytes?: number;
}

export interface Term {
	/** The next terminal event, or undefined when the stream ends. */
	next(): Promise<TermEvent | undefined>;
	write(bytes: Uint8Array): Promise<void>;
	resize(cols: number, rows: number): Promise<void>;
	close(): Promise<void>;
}

/** A raw byte stream to a port in a sandbox. */
export interface Tunnel {
	/** The next bytes from the port, or undefined at the end. */
	read(): Promise<Uint8Array | undefined>;
	write(bytes: Uint8Array): Promise<void>;
	/** Abandons the tunnel: dined closes its end and frees the slot. */
	close(): Promise<void>;
	/** Releases the tunnel once nothing reads from it any more. */
	free(): void;
}

export interface Transport {
	request(m: MachineInfo, req: Request): Promise<Response>;
	/** A request whose replies come in several frames on its stream. */
	requestStream(m: MachineInfo, req: Request): Promise<Replies>;
	watch(m: MachineInfo): Promise<Watch>;
	/** An agent's terminal: its output after `from` when its session still has all of that, else its whole scrollback. */
	attach(m: MachineInfo, agent: string, cols: number, rows: number, from: At): Promise<Term>;
	tunnel(m: MachineInfo, workspace: string, port: number): Promise<Tunnel>;
	/** A voice stream (docs/voice.md) to the machine holding the speech provider's key: voice frames both ways. */
	/** `dictate`: a stream for dictation, whose words show while the owner speaks. */
	voice(m: MachineInfo, dictate: boolean): Promise<Tunnel>;
	/** Drops connections iOS may have killed while the page was in the background. */
	reset(): void;
}

/** Every machine of the fleet, through its relay, with this browser's key. */
export class IrohTransport implements Transport {
	private node: Node;
	private fleetRelay: () => string | null;

	/** `fleetRelay` is the fleet's own relay when it has one (`fleet-relay`). */
	constructor(node: Node, fleetRelay: () => string | null) {
		this.node = node;
		this.fleetRelay = fleetRelay;
	}

	private to(m: MachineInfo): string {
		return JSON.stringify(dialed(m, this.fleetRelay()));
	}

	async request(m: MachineInfo, req: Request): Promise<Response> {
		return JSON.parse(await this.node.request(this.to(m), JSON.stringify(req)));
	}

	/** One request on the pair ALPN, as a device not in the fleet yet (docs/pairing.md). */
	async pair(m: MachineInfo, req: Request): Promise<Response> {
		return JSON.parse(await this.node.pair(this.to(m), JSON.stringify(req)));
	}

	async requestStream(m: MachineInfo, req: Request): Promise<Replies> {
		const r = await this.node.request_stream(this.to(m), JSON.stringify(req));
		return {
			async next() {
				const f = await r.next();
				return f === undefined ? undefined : JSON.parse(f);
			},
			// Safe while a next() waits: it resolves to undefined, and the machine stops the ask.
			close: () => r.close(),
		};
	}

	async watch(m: MachineInfo): Promise<Watch> {
		const w = await this.node.watch(this.to(m));
		return {
			async next() {
				const e = await w.next();
				return e === undefined ? undefined : JSON.parse(e);
			},
		};
	}

	attach(m: MachineInfo, agent: string, cols: number, rows: number, from: At): Promise<Term> {
		return this.node.attach(this.to(m), agent, cols, rows, from.run, from.bytes);
	}

	tunnel(m: MachineInfo, workspace: string, port: number): Promise<Tunnel> {
		return this.node.tunnel(this.to(m), workspace, port, false);
	}

	voice(m: MachineInfo, dictate: boolean): Promise<Tunnel> {
		return this.node.voice(this.to(m), dictate);
	}

	reset() {
		this.node.reset();
	}
}
