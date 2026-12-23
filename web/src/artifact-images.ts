// A document's images as they arrive (issue: every image broken until the
// last had loaded, and for good if one failed). Each is read on its own, a
// few at a time in the document's order, so each shows as soon as it is
// here; one that fails is tried again, then says so and can be retried,
// and never takes the others with it. `settled` lets Download .html wait
// for the ones still on their way.

export type ImageState = { state: "loading" } | { state: "ready"; url: string } | { state: "failed"; error: string };

export interface LoaderOptions {
	/** Reads at once. */
	concurrency: number;
	/** Tries after the first before an image is failed. */
	retries: number;
	/** The pause before try `attempt` (1, 2, ...). */
	wait: (attempt: number) => Promise<void>;
}

export const LOADER: LoaderOptions = { concurrency: 2, retries: 2, wait: (n) => new Promise((r) => setTimeout(r, 1000 * n)) };

const LOADING: ImageState = { state: "loading" };

export class ImageLoader {
	private states = new Map<string, ImageState>();
	private queue: string[] = [];
	private running = 0;
	private stopped = false;
	private listeners = new Set<() => void>();
	private waiters: (() => void)[] = [];
	private reads = new Map<string, number>();
	private paths: string[];
	private read: (path: string) => Promise<string>;
	private opts: LoaderOptions;

	constructor(paths: string[], read: (path: string) => Promise<string>, opts: LoaderOptions = LOADER) {
		this.paths = paths;
		this.read = read;
		this.opts = opts;
		for (const p of paths) this.states.set(p, LOADING);
		this.queue = [...paths];
	}

	/** Calls `on` whenever an image arrives or fails; returns the unsubscribe. */
	subscribe(on: () => void): () => void {
		this.listeners.add(on);
		return () => this.listeners.delete(on);
	}

	/** Reads what is waiting, up to `concurrency` at once. */
	start() {
		while (!this.stopped && this.running < this.opts.concurrency && this.queue.length) void this.load(this.queue.shift()!);
	}

	/** Reads and reports nothing more. */
	stop() {
		this.stopped = true;
		this.queue = [];
		this.listeners.clear();
	}

	get(path: string): ImageState {
		return this.states.get(path) ?? LOADING;
	}

	/** Every image's state, in the document's order. */
	all(): Map<string, ImageState> {
		return new Map(this.paths.map((p) => [p, this.get(p)]));
	}

	/** The images that failed. */
	missing(): string[] {
		return this.paths.filter((p) => this.get(p).state === "failed");
	}

	/** How many times `path` has been read to the end: a new count is a new address for the page to show. */
	tries(path: string): number {
		return this.reads.get(path) ?? 0;
	}

	/** The page could not show an image it was given (its machine's address answered with an error). */
	fail(path: string, error: string) {
		if (this.get(path).state !== "ready" || this.stopped) return;
		this.states.set(path, { state: "failed", error });
		this.changed();
	}

	/** Reads a failed image again. */
	retry(path: string) {
		if (this.get(path).state !== "failed" || this.stopped) return;
		this.states.set(path, LOADING);
		this.queue.push(path);
		this.changed();
		this.start();
	}

	/** Every image's state once none is loading. */
	settled(): Promise<Map<string, ImageState>> {
		return new Promise((done) => {
			const check = () => (this.paths.some((p) => this.get(p).state === "loading") ? this.waiters.push(check) : done(this.all()));
			check();
		});
	}

	private async load(path: string) {
		this.running++;
		let state: ImageState = LOADING;
		for (let attempt = 0; !this.stopped; attempt++) {
			try {
				state = { state: "ready", url: await this.read(path) };
				break;
			} catch (e) {
				if (attempt >= this.opts.retries) {
					state = { state: "failed", error: e instanceof Error ? e.message : String(e) };
					break;
				}
				await this.opts.wait(attempt + 1);
			}
		}
		this.running--;
		if (this.stopped) return;
		if (state.state === "ready") this.reads.set(path, this.tries(path) + 1);
		this.states.set(path, state);
		this.changed();
		this.start();
	}

	private changed() {
		for (const on of this.listeners) on();
		const waiting = this.waiters;
		this.waiters = [];
		for (const w of waiting) w();
	}
}
