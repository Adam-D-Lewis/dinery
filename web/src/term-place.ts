// How much of its session's output a terminal shows. A phone drops a page's sockets in the background and tells no one,
// so a terminal attaches again each time its page comes back to view. It says how much it has, and an agent's session
// sends only what is new: the screen stays as it was left, wherever its person had scrolled to.

import type { At } from "./codec";
import type { TermEvent } from "./transport";

export class Place {
	/** What the screen shows ends here. Not known from a session that never tells (an older dine-guest). */
	at: At = { run: 0, bytes: 0 };
	private fresh = true;

	/** A new stream is open. */
	opened(): void {
		this.fresh = true;
	}

	/** Counts an event of the stream. True when the screen has to be cleared for it: what the session sends from here on
	 * does not start where the screen ends, so it is the whole scrollback. */
	heard(ev: TermEvent): boolean {
		if (ev.kind !== "at" && ev.kind !== "data" && ev.kind !== "resize") return false;
		const was = this.at;
		const first = this.fresh;
		this.fresh = false;
		if (ev.kind === "at") {
			this.at = { run: ev.run ?? 0, bytes: ev.bytes ?? 0 };
			return this.at.run !== was.run || this.at.bytes !== was.bytes;
		}
		if (first) this.at = { run: 0, bytes: 0 };
		if (ev.kind === "data") this.at.bytes += ev.data.length;
		return first;
	}
}
