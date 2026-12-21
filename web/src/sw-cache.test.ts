import { test } from "node:test";
import assert from "node:assert/strict";
import { shellKey } from "./sw-cache.ts";

const at = (path: string) => new URL(path, "https://dine.example.com");
const ORIGIN = "https://dine.example.com";

test("document_images_are_not_kept_by_the_service_worker", () => {
	// What a person views goes over /ws/ (a document's images, files) or names machines (config.json): never kept.
	for (const p of ["/ws/artifacts/0123456789abcdef/secret-screenshot.png?machine=m1", "/ws/files/x", "/config.json", "/api/anything", "/__dine/lan?t=1"]) {
		assert.equal(shellKey(at(p), "no-cors", "image/png", ORIGIN), null, p);
		assert.equal(shellKey(at(p), "cors", "application/json", ORIGIN), null, p);
	}
	// Nor an image opened in a tab of its own, which is a navigation.
	assert.equal(shellKey(at("/ws/artifacts/0123456789abcdef/s.png"), "navigate", "image/png", ORIGIN), null);
	assert.equal(shellKey(at("/a/m1/abc"), "navigate", "image/png", ORIGIN), null);
});

test("the app shell is kept: its page once, its hashed files and its icons", () => {
	assert.equal(shellKey(at("/a/m1/abc?x=1"), "navigate", "text/html; charset=utf-8", ORIGIN), "/");
	assert.equal(shellKey(at("/"), "navigate", "text/html", ORIGIN), "/");
	assert.equal(shellKey(at("/assets/app-ABC123.js"), "cors", "text/javascript", ORIGIN), "/assets/app-ABC123.js");
	assert.equal(shellKey(at("/brand/icon-192.png"), "no-cors", "image/png", ORIGIN), "/brand/icon-192.png");
	assert.equal(shellKey(at("/manifest.webmanifest"), "cors", "application/manifest+json", ORIGIN), "/manifest.webmanifest");
	// Another origin, or a query on a hashed file, is not the shell.
	assert.equal(shellKey(new URL("https://elsewhere.example/assets/app.js"), "cors", "text/javascript", ORIGIN), null);
	assert.equal(shellKey(at("/assets/app-ABC123.js?u=1"), "cors", "text/javascript", ORIGIN), null);
});
