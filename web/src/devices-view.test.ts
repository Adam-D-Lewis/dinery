import { test } from "node:test";
import assert from "node:assert/strict";
import { byLastUse, deviceKind, lastUsedLine, lastUsedParts } from "./devices-view.ts";
import type { DeviceInfo } from "./types.ts";

test("each kind of device is told by the name the app or CLI gives itself, a gateway by the fleet's mark", () => {
	const kind = (name: string, gateway = false) => deviceKind({ id: "k", name, gateway });
	assert.equal(kind("iPhone app"), "phone");
	assert.equal(kind("iPad app"), "phone");
	assert.equal(kind("iPhone Simulator (studio)"), "phone");
	assert.equal(kind("Mac browser"), "browser");
	assert.equal(kind("iPhone browser"), "browser");
	assert.equal(kind("CLI on studio"), "terminal");
	assert.equal(kind("workstation LAN gateway", true), "gateway");
	assert.equal(kind("Linux desktop app"), "desktop");
	assert.equal(kind("laptop"), "desktop");
});

const MIN = 60_000;
const NOW = Date.UTC(2026, 11, 21, 12, 0, 0);
const names = (id: string) => ({ "m-studio": "studio" })[id] ?? null;

test("the last use says when, on which machine, and how it got there", () => {
	const line = (via: "relay" | "lan" | "direct" | "local", machine = "m-studio") => lastUsedLine({ at_ms: NOW - 3 * MIN, machine, via }, names, NOW);
	assert.equal(line("relay"), "Last used 3 min ago on studio, through the relay");
	assert.equal(line("lan"), "Last used 3 min ago on studio, through the local network");
	assert.equal(line("direct"), "Last used 3 min ago on studio, directly");
	assert.equal(line("local"), "Last used 3 min ago, from studio's CLI");
	assert.equal(line("relay", "m-gone"), "Last used 3 min ago, through the relay");
	assert.equal(line("local", "m-gone"), "Last used 3 min ago, from the machine's CLI");
	assert.equal(lastUsedLine({ at_ms: NOW - 10_000, machine: "m-studio", via: "relay" }, names, NOW), "Last used just now on studio, through the relay");
	assert.equal(lastUsedLine(undefined, names, NOW), "Never used");
});

test("the most recently used come first, then those never used, by name", () => {
	const d = (name: string, at?: number): DeviceInfo => ({ id: name, name, last_used: at === undefined ? undefined : { at_ms: at, machine: "m", via: "relay" } });
	const sorted = [d("b"), d("old", 1), d("a"), d("new", 5)].sort(byLastUse).map((x) => x.name);
	assert.deepEqual(sorted, ["new", "old", "a", "b"]);
});

test("the machine's name is a part of its own, so it can be kept from breaking at a hyphen", () => {
	assert.deepEqual(lastUsedParts({ at_ms: NOW - 3 * MIN, machine: "m-cloud", via: "direct" }, () => "cloud-vm", NOW), { when: "Last used 3 min ago", before: " on ", on: "cloud-vm", after: ", directly" });
});
