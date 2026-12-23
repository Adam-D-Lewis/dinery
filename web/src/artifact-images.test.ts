import { test } from "node:test";
import assert from "node:assert/strict";
import { ImageLoader, type ImageState } from "./artifact-images.ts";

/** A read the test answers by hand: `answer(path)` or `fail(path)` settles the oldest pending read of it. */
function hand() {
	const pending: { path: string; ok: (u: string) => void; no: (e: Error) => void }[] = [];
	const reads: string[] = [];
	const read = (path: string) =>
		new Promise<string>((ok, no) => {
			reads.push(path);
			pending.push({ path, ok, no });
		});
	const take = (path: string) => {
		const i = pending.findIndex((p) => p.path === path);
		assert.ok(i >= 0, `${path} is being read`);
		return pending.splice(i, 1)[0];
	};
	return {
		read,
		reads,
		answer: async (path: string) => (take(path).ok(`data:image/png;base64,${path}`), await tick()),
		fail: async (path: string) => (take(path).no(new Error(`lost ${path}`)), await tick()),
	};
}
const tick = () => new Promise((r) => setTimeout(r, 0));
const states = (l: ImageLoader, paths: string[]) => Object.fromEntries(paths.map((p) => [p, l.get(p).state]));
const noWait = async () => {};

test("each image shows as soon as it arrives, the rest still loading", async () => {
	const h = hand();
	const changes: string[] = [];
	const l = new ImageLoader(["a.png", "b.png", "c.png"], h.read, { concurrency: 2, retries: 0, wait: noWait });
	l.subscribe(() => changes.push(JSON.stringify(states(l, ["a.png", "b.png", "c.png"]))));
	l.start();
	assert.deepEqual(h.reads, ["a.png", "b.png"], "two at a time, in the document's order");
	await h.answer("a.png");
	assert.deepEqual(states(l, ["a.png", "b.png", "c.png"]), { "a.png": "ready", "b.png": "loading", "c.png": "loading" });
	assert.deepEqual(l.get("a.png"), { state: "ready", url: "data:image/png;base64,a.png" });
	assert.deepEqual(h.reads, ["a.png", "b.png", "c.png"], "the next starts when one is done");
	await h.answer("c.png");
	await h.answer("b.png");
	assert.deepEqual(states(l, ["a.png", "b.png", "c.png"]), { "a.png": "ready", "b.png": "ready", "c.png": "ready" });
	assert.ok(changes.length >= 3, "a change for each image that arrives");
});

test("an image that fails is tried again, and one that keeps failing says so without taking the others with it", async () => {
	const h = hand();
	const l = new ImageLoader(["a.png", "b.png", "c.png"], h.read, { concurrency: 3, retries: 1, wait: noWait });
	l.start();
	await h.fail("b.png");
	assert.equal(l.get("b.png").state, "loading", "tried again first");
	await h.answer("a.png");
	await h.fail("b.png");
	await h.answer("c.png");
	assert.deepEqual(states(l, ["a.png", "b.png", "c.png"]), { "a.png": "ready", "b.png": "failed", "c.png": "ready" });
	assert.deepEqual(l.get("b.png"), { state: "failed", error: "lost b.png" } satisfies ImageState);
	assert.deepEqual(l.missing(), ["b.png"]);
	l.retry("b.png");
	assert.equal(l.get("b.png").state, "loading");
	await h.answer("b.png");
	assert.equal(l.get("b.png").state, "ready");
	assert.deepEqual(l.missing(), []);
});

test("settled waits for every image still on its way", async () => {
	const h = hand();
	const l = new ImageLoader(["a.png", "b.png"], h.read, { concurrency: 1, retries: 0, wait: noWait });
	l.start();
	let done: Map<string, ImageState> | null = null;
	void l.settled().then((m) => (done = m));
	await h.answer("a.png");
	assert.equal(done, null, "b.png is still loading");
	await h.fail("b.png");
	await tick();
	assert.ok(done);
	assert.deepEqual([...(done as Map<string, ImageState>).entries()].map(([p, s]) => [p, s.state]), [
		["a.png", "ready"],
		["b.png", "failed"],
	]);
});

test("a retry while it is already loading reads it once", async () => {
	const h = hand();
	const l = new ImageLoader(["a.png"], h.read, { concurrency: 2, retries: 0, wait: noWait });
	l.start();
	l.retry("a.png");
	l.start();
	assert.deepEqual(h.reads, ["a.png"]);
});

test("nothing more is read or reported once it is stopped", async () => {
	const h = hand();
	let changes = 0;
	const l = new ImageLoader(["a.png", "b.png"], h.read, { concurrency: 1, retries: 0, wait: noWait });
	l.subscribe(() => changes++);
	l.start();
	l.stop();
	await h.answer("a.png");
	assert.equal(changes, 0);
	assert.deepEqual(h.reads, ["a.png"]);
});

test("an image the browser could not show fails, and a retry reads it again, counted", async () => {
	const h = hand();
	const l = new ImageLoader(["a.png"], h.read, { concurrency: 1, retries: 0, wait: noWait });
	l.start();
	await h.answer("a.png");
	assert.equal(l.tries("a.png"), 1);
	l.fail("a.png", "The image did not load");
	assert.deepEqual(l.get("a.png"), { state: "failed", error: "The image did not load" });
	l.retry("a.png");
	await h.answer("a.png");
	assert.equal(l.get("a.png").state, "ready");
	assert.equal(l.tries("a.png"), 2, "a new address to give the page, even when it is the same one");
});
