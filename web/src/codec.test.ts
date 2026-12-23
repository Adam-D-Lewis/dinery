import { test } from "node:test";
import assert from "node:assert/strict";
import { encodeFrame, encodeTermFrame, FrameDecoder, TermDecoder } from "./codec.ts";

const enc = new TextEncoder();

test("a request frame is a big-endian length, then the JSON", () => {
	const f = encodeFrame({ op: "list" });
	const body = enc.encode('{"op":"list"}');
	assert.deepEqual([...f.slice(0, 4)], [0, 0, 0, body.length]);
	assert.deepEqual(f.slice(4), body);
});

test("frames decode however the bytes are split, and leave the rest for raw mode", () => {
	const bytes = new Uint8Array([...encodeFrame({ result: "ok" }), ...encodeFrame({ result: "error", message: "no" }), 9, 8, 7]);
	const d = new FrameDecoder();
	const got: unknown[] = [];
	for (const b of bytes) {
		d.push(new Uint8Array([b]));
		for (let f; (f = d.next()) !== undefined; ) got.push(f);
	}
	assert.deepEqual(got, [{ result: "ok" }, { result: "error", message: "no" }]);
	assert.deepEqual([...d.remainder()], [9, 8, 7]);
});

test("a frame over the 4 MiB limit is refused", () => {
	const d = new FrameDecoder();
	d.push(new Uint8Array([0, 0x40, 0, 1]));
	assert.throws(() => d.next(), /limit/);
});

test("terminal frames are a kind byte, a big-endian length, then the payload", () => {
	assert.deepEqual([...encodeTermFrame({ kind: "data", data: new Uint8Array([104, 105]) })], [1, 0, 0, 0, 2, 104, 105]);
	assert.deepEqual([...encodeTermFrame({ kind: "resize", cols: 300, rows: 40 })], [2, 0, 0, 0, 4, 1, 44, 0, 40]);
	assert.deepEqual([...encodeTermFrame({ kind: "exit", code: -1 })], [4, 0, 0, 0, 4, 255, 255, 255, 255]);
	const hello = encodeTermFrame({ kind: "hello", hello: { interactive: true, cols: 80, rows: 24 } });
	assert.equal(hello[0], 0);
	assert.deepEqual(JSON.parse(new TextDecoder().decode(hello.slice(5))), { interactive: true, cols: 80, rows: 24 });
});

test("every terminal frame decodes back, split at any byte", () => {
	const frames = [
		{ kind: "hello", hello: { interactive: false, cols: 1, rows: 2 } },
		{ kind: "data", data: new Uint8Array([1, 2, 3]) },
		{ kind: "resize", cols: 65535, rows: 1 },
		{ kind: "status", status: { state: "exited", code: 3 } },
		{ kind: "at", at: { run: 1_798_000_000_000, bytes: 3 * 2 ** 40, modes: "\x1b[?1049h" } },
		{ kind: "exit", code: -42 },
	] as const;
	const bytes = new Uint8Array(frames.flatMap((f) => [...encodeTermFrame(f)]));
	const d = new TermDecoder();
	const got: unknown[] = [];
	for (const b of bytes) {
		d.push(new Uint8Array([b]));
		for (let f; (f = d.next()) !== undefined; ) got.push(f);
	}
	assert.deepEqual(got, frames);
});

test("an unknown or malformed terminal frame is an error", () => {
	const unknown = new TermDecoder();
	unknown.push(new Uint8Array([9, 0, 0, 0, 0]));
	assert.throws(() => unknown.next(), /unknown terminal frame type 9/);
	const resize = new TermDecoder();
	resize.push(new Uint8Array([2, 0, 0, 0, 2, 0, 80]));
	assert.throws(() => resize.next(), /malformed resize/);
	const exit = new TermDecoder();
	exit.push(new Uint8Array([4, 0, 0, 0, 1, 0]));
	assert.throws(() => exit.next(), /malformed exit/);
});
