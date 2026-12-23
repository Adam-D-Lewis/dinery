import { test } from "node:test";
import assert from "node:assert/strict";
import { lastResult, noteText, runDetail, scheduleSummary, runDuration, runPreview, runsOf, sandboxTarget, savedAccess, showTime, targetLine, whenLabel, zonedToUnix, type Run, type Schedule, type Target } from "./schedules-view.ts";

const base: Schedule = {
	id: "abcd1234",
	name: "Morning tests",
	machine: "m1",
	target: { kind: "new_sandbox", repos: ["https://github.com/example/app"], harness: { kind: "claude" }, prompt: "run the tests", credentials: null, machine: null, size: null, keep: { kind: "delete" } },
	when: { kind: "cron", expr: "0 9 * * 1-5" },
	tz: "Europe/Lisbon",
	paused: false,
	idle_wait_secs: 3600,
	created_ms: 0,
	updated_ms: 0,
	deleted: false,
	owner: null,
};
const run = (o: Partial<Run>): Run => ({ id: "r", schedule: "abcd1234", due: 0, manual: false, created_ms: 0, started_ms: null, finished_ms: null, status: "succeeded", agent: null, message: null, updated_ms: 0, ...o });

test("a wall-clock time in a zone becomes the right moment, across a clock change", () => {
	assert.equal(zonedToUnix("2026-11-24T09:00", "Europe/Lisbon"), Date.UTC(2026, 10, 24, 9) / 1000);
	assert.equal(zonedToUnix("2026-07-01T09:00", "Europe/Lisbon"), Date.UTC(2026, 6, 1, 8) / 1000);
	assert.equal(zonedToUnix("2026-11-24T09:00", "Asia/Kolkata"), Date.UTC(2026, 10, 24, 3, 30) / 1000);
});

test("times show in the owner's zone, with today and tomorrow named", () => {
	const now = Date.UTC(2026, 10, 23, 12) / 1000;
	assert.equal(showTime(Date.UTC(2026, 10, 23, 15, 30) / 1000, "Europe/Lisbon", now), "Today 15:30");
	assert.equal(showTime(Date.UTC(2026, 10, 24, 9) / 1000, "Europe/Lisbon", now), "Tomorrow 09:00");
	assert.equal(showTime(Date.UTC(2026, 10, 27, 9) / 1000, "Europe/Lisbon", now), "Fri 27 Nov 09:00");
	assert.equal(showTime(Date.UTC(2026, 10, 24, 3, 30) / 1000, "Asia/Kolkata", now), "Tomorrow 09:00");
});

test("a schedule says when in plain words, and its last run says how it went", () => {
	assert.equal(whenLabel(base), "Every weekday at 9:00");
	assert.equal(whenLabel({ ...base, when: { kind: "at", at: Date.UTC(2026, 10, 24, 9) / 1000 } }), "Once, Tue 24 Nov 2026 09:00");
	const runs = [run({ id: "a", schedule: "abcd1234", created_ms: 1, status: "failed", message: "no such agent" }), run({ id: "b", schedule: "zzzzzzzz", created_ms: 9 }), run({ id: "c", schedule: "abcd1234", created_ms: 5, status: "timed_out" })];
	assert.deepEqual(runsOf("abcd1234", runs).map((r) => r.id), ["c", "a"]);
	assert.deepEqual(lastResult(runsOf("abcd1234", runs)), { text: "Timed out", tone: "bad" });
	assert.deepEqual(lastResult([]), { text: "Not run yet", tone: "quiet" });
	assert.deepEqual(lastResult([run({ status: "running" })]), { text: "Running", tone: "live" });
	assert.deepEqual(lastResult([run({ status: "queued" })]), { text: "Waiting to start", tone: "live" });
	assert.deepEqual(lastResult([run({ status: "failed", message: "no such agent" })]), { text: "Failed: no such agent", tone: "bad" });
});

test("a finished run shows what it produced, and why it failed or timed out", () => {
	const done = runDetail(run({ status: "succeeded", output: "All 12 tests pass." }));
	assert.deepEqual(done, { text: "Done", tone: "good", error: null, output: "All 12 tests pass.", note: null });
	const failed = runDetail(run({ status: "failed", message: "the agent exited with code 2", output: "panic: boom" }));
	assert.equal(failed.error, "the agent exited with code 2");
	assert.equal(failed.output, "panic: boom");
	const late = runDetail(run({ status: "timed_out", message: "the agent was never idle" }));
	assert.equal(late.error, "the agent was never idle");
	assert.equal(late.output, null);
});

test("a run recorded before output was kept, or with a blank output, shows none", () => {
	assert.equal(runDetail(run({ status: "succeeded", message: "the agent finished" })).output, null);
	assert.equal(runDetail(run({ status: "succeeded", output: "  \n" })).output, null);
	assert.equal(runDetail(run({ status: "succeeded" })).text, "Done, no output saved");
	// The note of a run that did not fail is not an error.
	assert.equal(runDetail(run({ status: "succeeded", message: "the agent finished" })).error, null);
});

test("a skipped run says why, without counting as a failure", () => {
	assert.deepEqual(lastResult([run({ status: "skipped", message: "skipped: the last run was still going" })]), { text: "Skipped: the last run was still going", tone: "quiet" });
	assert.equal(runDetail(run({ status: "skipped", message: "skipped: the last run was still going" })).error, null);
});

test("a run of an old workspace schedule that went to a new sandbox still says so, however it went", () => {
	const note = "its workspace was removed: ran in a new sandbox of its repos";
	assert.equal(runDetail(run({ status: "succeeded", note, output: "ok" })).note, note);
	assert.equal(runDetail(run({ status: "failed", note, message: "the agent exited with code 1" })).note, note);
	assert.equal(runDetail(run({ status: "succeeded" })).note, null);
	assert.equal(noteText("started without GitHub"), "Started without GitHub.");
	assert.equal(noteText("Started without GitHub: no token. Name one."), "Started without GitHub: no token. Name one.");
});

test("a schedule's row says which agent starts on which code, and what happens to the sandbox", () => {
	const t = base.target;
	assert.equal(targetLine(t), "Claude Code on example/app · new sandbox, deleted after");
	const pi: Target = { ...t, repos: [], harness: { kind: "preset", id: "pi" }, keep: { kind: "last", n: 3 } };
	assert.equal(targetLine(pi), "Pi on an empty project · new sandbox, last 3 kept");
	const two: Target = { ...t, repos: ["https://github.com/example/a.git", "https://github.com/example/b"], harness: { kind: "command", line: "aider --yes" }, machine: "m1", keep: { kind: "all" } };
	assert.equal(targetLine(two, "studio"), "aider --yes on example/a, example/b · new sandbox on studio, all kept");
	assert.equal(targetLine({ ...t, repos: ["a", "b", "c"].map((n) => `https://github.com/example/${n}`) }), "Claude Code on 3 repositories · new sandbox, deleted after");
});

test("the schedule form makes a new-sandbox target from New agent's fields", () => {
	const fields = { preset: { id: "claude", prompt: true }, command: "", chosen: ["https://github.com/example/app"], draft: " https://github.com/example/lib ", credentials: ["github", "claude"], machine: "any", memory: null, keep: "delete", network: null };
	assert.deepEqual(sandboxTarget(fields, " run the tests "), {
		kind: "new_sandbox",
		repos: ["https://github.com/example/app", "https://github.com/example/lib"],
		harness: { kind: "claude" },
		prompt: "run the tests",
		credentials: ["github", "claude"],
		machine: null,
		size: null,
		keep: { kind: "delete" },
	});
	// A chosen machine, memory, kept sandboxes, a command agent, no repos, credentials as the machine's defaults.
	const t = sandboxTarget({ ...fields, preset: { id: "command", prompt: false }, command: " aider ", chosen: [], draft: "", credentials: null, machine: "m1", memory: 4096, keep: "3" }, "fix it");
	assert.deepEqual(t, { kind: "new_sandbox", repos: [], harness: { kind: "command", line: "aider" }, prompt: "fix it", credentials: null, machine: "m1", size: { cpus: null, memory_mib: 4096 }, keep: { kind: "last", n: 3 } });
	assert.deepEqual((sandboxTarget({ ...fields, keep: "all" }, "p") as Target).keep, { kind: "all" });
	// A network chosen goes with every run; none chosen, each run gets the owner's default then.
	const only = { allowlist: true, allow: ["example.com"], deny: [] };
	assert.deepEqual((sandboxTarget({ ...fields, network: only }, "p") as Target).network, only);
	assert.equal((sandboxTarget(fields, "p") as Target).network, undefined);
	// A run's agents may start agents only when the schedule turned it on.
	assert.equal((sandboxTarget(fields, "p") as Target).delegate, undefined);
	assert.equal((sandboxTarget({ ...fields, delegate: 0 }, "p") as Target).delegate, undefined);
	// Each run's Chrome is signed in only with a profile chosen.
	assert.equal((sandboxTarget(fields, "p") as Target).browser_profiles, undefined);
	assert.equal((sandboxTarget({ ...fields, browser: [] }, "p") as Target).browser_profiles, undefined);
	assert.deepEqual((sandboxTarget({ ...fields, browser: ["Work", "Personal"] }, "p") as Target).browser_profiles, ["Work", "Personal"]);
	assert.equal((sandboxTarget({ ...fields, delegate: 1 }, "p") as Target).delegate, 1);
	// A bare schedule's runs start no other agents and reach nothing unless a network was chosen.
	const bare = sandboxTarget({ ...fields, delegate: 1, bare: { notify: true } }, "p") as Target;
	assert.deepEqual([bare.bare, bare.delegate, bare.network], [{ notify: true }, undefined, { allowlist: true, allow: [], deny: [] }]);
	assert.deepEqual((sandboxTarget({ ...fields, network: only, bare: {} }, "p") as Target).network, only);
	assert.equal((sandboxTarget({ ...fields, delegate: 2 }, "p") as Target).delegate, 2);
	// What is missing, it says.
	assert.equal(sandboxTarget({ ...fields, preset: undefined }, "p"), "Pick an agent.");
	assert.equal(sandboxTarget({ ...fields, preset: { id: "command", prompt: false } }, "p"), "Write the command to run.");
	assert.equal(sandboxTarget(fields, "  "), "Write what the agent should do.");
});

test("saving a schedule keeps it to the defaults, and to its GitHub limits, unless its access was changed", () => {
	const read = { access: { level: "read" } } as const;
	const was = sandboxTarget({ preset: { id: "claude", prompt: true }, command: "", chosen: ["https://github.com/example/app"], draft: "", credentials: null, machine: "any", memory: null, keep: "delete", network: null, github: read }, "p") as Target;
	assert.deepEqual(was.github, read);
	const left = { was, listed: true, touched: false, bare: false, picked: ["github-example-app", "claude"], conns: true, github: read };
	// Only its time changed: it still names nothing.
	assert.deepEqual(savedAccess(left), { credentials: null, github: read });
	assert.deepEqual(savedAccess({ ...left, was: { ...was, github: undefined }, github: undefined }), { credentials: null });
	// Its GitHub access changed: only the connections shown get that.
	assert.deepEqual(savedAccess({ ...left, github: undefined }), { credentials: ["github-example-app", "claude"] });
	const all = { access: { level: "full" }, all_repos: true } as const;
	assert.deepEqual(savedAccess({ ...left, github: all }), { credentials: ["github-example-app", "claude"], github: all });
	// Its GitHub connection is not among the defaults shown: what it asks for stays.
	assert.deepEqual(savedAccess({ ...left, conns: false, github: undefined }), { credentials: null, github: read });
	// Something was switched, or it became bare, which has no defaults.
	assert.deepEqual(savedAccess({ ...left, touched: true }), { credentials: ["github-example-app", "claude"], github: read });
	assert.deepEqual(savedAccess({ ...left, bare: true, picked: ["claude"], conns: false, github: undefined }), { credentials: ["claude"] });
	// A new one, and one that named some, name what is switched on.
	assert.deepEqual(savedAccess({ ...left, was: undefined, github: undefined }), { credentials: ["github-example-app", "claude"] });
	assert.deepEqual(savedAccess({ ...left, was: { ...was, credentials: ["claude"] }, picked: ["claude"], conns: false, github: undefined }), { credentials: ["claude"] });
	// The machine has not said which there are: nothing is lost or added.
	assert.deepEqual(savedAccess({ ...left, was: { ...was, credentials: ["claude"] }, listed: false, picked: [], conns: false, github: undefined }), { credentials: ["claude"], github: read });
	assert.deepEqual(savedAccess({ ...left, was: undefined, listed: false, picked: [], conns: false, github: undefined }), { credentials: null });
});

test("a run's preview is the first lines of the agent's answer, or of its terminal when it kept no answer", () => {
	assert.equal(runPreview(run({ answer: "## Tests\n\nAll **12** passed.\n\n- more" })), "Tests · All 12 passed.");
	assert.equal(runPreview(run({ output: "\n  $ cargo test\n  test result: ok\n  more\n" })), "$ cargo test test result: ok");
	assert.equal(runPreview(run({ answer: "Answer", output: "terminal" })), "Answer");
	assert.equal(runPreview(run({ output: " \n" })), null);
	assert.equal(runPreview(run({})), null);
	assert.equal(runDetail(run({ status: "succeeded", answer: "Done." })).text, "Done");
});

test("a run's duration reads in the largest units that matter, and only once it started and ended", () => {
	assert.equal(runDuration(run({ started_ms: 1_000, finished_ms: 43_000 })), "42 s");
	assert.equal(runDuration(run({ started_ms: 0, finished_ms: 252_000 })), "4 min 12 s");
	assert.equal(runDuration(run({ started_ms: 0, finished_ms: 2 * 3_600_000 + 60_000 })), "2 h 1 min");
	assert.equal(runDuration(run({ started_ms: 0, finished_ms: 400 })), "under a second");
	assert.equal(runDuration(run({ started_ms: 5, finished_ms: null })), null);
});

test("a schedule of a custom agent reads as the agent's name, which brings its own code and machine", () => {
	const t = { kind: "new_sandbox", repos: [], harness: { kind: "preset", id: "pi" }, prompt: "", credentials: null, machine: null, size: null, keep: { kind: "delete" }, agent_def: "inbox-triage" } as const;
	assert.equal(targetLine(t, undefined, "Inbox triage"), "Inbox triage · new sandbox, deleted after");
	assert.equal(targetLine({ ...t, keep: { kind: "last", n: 3 } }), "inbox-triage · new sandbox, last 3 kept");
});

test("the schedules page sums up how many are active and the soonest next run among them", () => {
	const a = { ...base, id: "a" };
	const b = { ...base, id: "b" };
	const c = { ...base, id: "c", paused: true };
	assert.deepEqual(scheduleSummary([a, b, c], { a: 500, b: 300, c: 100 }), { active: 2, total: 3, next: 300 });
	assert.deepEqual(scheduleSummary([c], { c: 100 }), { active: 0, total: 1, next: null });
	assert.deepEqual(scheduleSummary([a], { a: null }), { active: 1, total: 1, next: null });
});
