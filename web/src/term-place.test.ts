import { test } from "node:test";
import assert from "node:assert/strict";
import { Place } from "./term-place.ts";
import type { TermEvent } from "./transport.ts";

const ev = (kind: string, more: Partial<TermEvent> = {}): TermEvent => ({ kind, data: new Uint8Array(0), code: 0, status: "", ...more });
const data = (text: string) => ev("data", { data: new TextEncoder().encode(text) });
const at = (run: number, bytes: number, modes = "") => ev("at", { run, bytes, data: new TextEncoder().encode(modes) });

/** The screen after each stream in `streams`: what `Place` keeps of it, plus what the stream brings. */
function screen(place: Place, ...streams: TermEvent[][]): string {
	let shown = "";
	for (const stream of streams) {
		place.opened();
		for (const e of stream) {
			if (place.heard(e)) shown = "";
			shown += new TextDecoder().decode(e.data);
		}
	}
	return shown;
}

test("a stream that starts where the screen ends adds to it", () => {
	const place = new Place();
	const first = [at(7, 0), ev("resize"), data("one "), ev("status"), data("two ")];
	assert.equal(screen(place, first), "one two ");
	assert.deepEqual(place.at, { run: 7, bytes: 8 });
	assert.equal(screen(place, [at(7, 8), ev("resize"), ev("status")], [at(7, 8), ev("resize"), data("three")]), "three");
	assert.deepEqual(place.at, { run: 7, bytes: 13 });
});

test("a stream that starts elsewhere brings the whole scrollback, so the screen is cleared once", () => {
	const place = new Place();
	const had = [at(7, 0), ev("resize"), data("old old old ")];
	assert.equal(screen(place, had, [at(7, 100, "(modes)"), ev("resize"), data("kept "), ev("resize"), data("new")]), "(modes)kept new");
	assert.deepEqual(place.at, { run: 7, bytes: 108 }, "the modes are no output");
	assert.equal(screen(place, had, [at(8, 12), ev("resize"), data("another run")]), "another run");
	assert.deepEqual(place.at, { run: 8, bytes: 23 });
});

test("a stream too far behind to bring everything starts elsewhere halfway: the screen is cleared there", () => {
	const place = new Place();
	const stream = [at(7, 0), ev("resize"), data("old "), ev("status"), at(7, 50, "(modes)"), ev("resize"), data("kept "), data("new")];
	assert.equal(screen(place, stream), "(modes)kept new");
	assert.deepEqual(place.at, { run: 7, bytes: 58 });
});

test("an older session never says where it is: each of its streams brings everything", () => {
	const place = new Place();
	const all = [ev("resize"), data("one "), data("two"), ev("status")];
	assert.equal(screen(place, all, all), "one two");
	assert.equal(place.at.run, 0, "no session server started then, so none has it");
});

test("a stream that ends before it brings anything leaves the screen as it is", () => {
	const place = new Place();
	assert.equal(screen(place, [at(7, 0), data("one")], [ev("status")], [], [at(7, 3), data(" two")]), "one two");
});
