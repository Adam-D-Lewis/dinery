import { test } from "node:test";
import assert from "node:assert/strict";
import { collapse, pageTitle, parentOf, trail, type Names } from "./trail.ts";
import { formatRoute, type Route } from "./route.ts";
import { SECTIONS } from "./settings-sections.ts";
import type { View } from "./view.ts";

const at = (view: View, nav: Route["nav"] = { kind: "all" }): Route => ({ view, nav, filter: "all" });
const home = at({ name: "list" });
const names: Names = {
	machine: (id) => ({ m1: "machine-c" })[id],
	agent: (m, a) => (m === "m1" && a === "a1" ? { title: "Fix the login bug", repo: "dine" } : undefined),
	schedule: (id) => ({ s1: "Morning test run" })[id],
	run: (id) => ({ r1: "Today 09:00" })[id],
	workflow: (id) => ({ w1: "Inbox triage" })[id],
	artifact: (id) => ({ d1: "Q3 report" })[id],
	call: (id) => ({ c1: "Example Bistro" })[id],
};
/** The breadcrumb as the person reads it, each segment with where it leads (the last leads nowhere). */
const read = (r: Route) => trail(r, names).map((c, i, all) => (i === all.length - 1 ? c.label : `${c.label} -> ${JSON.stringify(c.to.view)}${c.to.nav.kind === "all" ? "" : ` ${JSON.stringify(c.to.nav)}`}`));

/** One route of every kind the app has, so a new screen without a header fails here. */
const EVERY: Route[] = [
	home,
	at({ name: "list" }, { kind: "needs" }),
	at({ name: "list" }, { kind: "host", id: "m1" }),
	at({ name: "list" }, { kind: "repo", name: "dine" }),
	at({ name: "agent", machine: "m1", agent: "a1" }),
	at({ name: "settings", machine: "m1", agent: "a1" }),
	at({ name: "browser", machine: "m1", agent: "a1" }),
	at({ name: "changes", machine: "m1", agent: "a1" }),
	at({ name: "changes", machine: "m1", agent: "a1", project: "p", file: "f" }),
	at({ name: "new" }),
	at({ name: "schedules" }),
	at({ name: "schedule", id: "s1" }),
	at({ name: "schedule-edit", id: "s1" }),
	at({ name: "schedule-run", id: "s1", run: "r1" }),
	at({ name: "schedule-new" }),
	at({ name: "profile" }),
	at({ name: "workflows" }),
	at({ name: "workflow-new" }),
	at({ name: "workflow", id: "w1" }),
	at({ name: "workflow-edit", id: "w1" }),
	at({ name: "workflow-run", id: "w1", run: "r1" }),
	at({ name: "github", list: "needs" }),
	at({ name: "github", list: "mine" }),
	at({ name: "github", list: "agents" }),
	at({ name: "github-pr", repo: "acme/widget", number: 12 }),
	at({ name: "artifacts" }),
	at({ name: "artifact", id: "d1" }),
	at({ name: "calls" }),
	at({ name: "call", id: "c1" }),
	at({ name: "chat" }),
	at({ name: "network" }),
	at({ name: "hosts" }),
	at({ name: "device" }),
	...SECTIONS.map((x) => at({ name: "config", section: x.id })),
	at({ name: "config", section: "agent-defaults", machine: "m1", file: ".claude/CLAUDE.md" }),
];

test("every page has a breadcrumb ending in itself, and Back leads somewhere else from all but the home list", () => {
	for (const r of EVERY) {
		const t = trail(r, names);
		const key = formatRoute(r);
		assert.ok(t.length > 0, key);
		assert.equal(formatRoute(t[t.length - 1].to), key, key);
		const up = parentOf(r, names);
		if (r === home) assert.equal(up, null);
		else assert.notEqual(up && formatRoute(up), key, key);
	}
	assert.ok(new Set(EVERY.map((r) => r.view.name)).size >= 12);
});

test("the top-level pages read as one segment, or All agents and the list", () => {
	assert.deepEqual(read(home), ["All agents"]);
	assert.deepEqual(read(at({ name: "list" }, { kind: "needs" })), ['All agents -> {"name":"list"}', "Needs you"]);
	assert.deepEqual(read(at({ name: "schedules" })), ["Schedules"]);
	assert.deepEqual(read(at({ name: "profile" })), ["Profile"]);
	for (const r of [at({ name: "schedules" }), at({ name: "profile" }), at({ name: "list" }, { kind: "needs" })]) assert.deepEqual(parentOf(r, names), home);
});

test("a GitHub list reads GitHub / the list, and GitHub leads to Needs you", () => {
	const gh = 'GitHub -> {"name":"github","list":"needs"}';
	assert.deepEqual(read(at({ name: "github", list: "mine" })), [gh, "Your PRs"]);
	assert.deepEqual(read(at({ name: "github", list: "agents" })), [gh, "Agents' PRs"]);
	assert.deepEqual(read(at({ name: "github", list: "needs" })), [gh, "Needs you"]);
	assert.deepEqual(parentOf(at({ name: "github", list: "mine" }), names), at({ name: "github", list: "needs" }));
	assert.deepEqual(parentOf(at({ name: "github", list: "needs" }), names), home);
});

test("Settings leads to its first section, and Back from that section goes home, not to itself", () => {
	assert.deepEqual(read(at({ name: "config", section: "credentials" })), ['Settings -> {"name":"config","section":"agent-defaults"}', "Credentials"]);
	assert.deepEqual(parentOf(at({ name: "config", section: "credentials" }), names), at({ name: "config", section: "agent-defaults" }));
	assert.deepEqual(read(at({ name: "config", section: "agent-defaults" })), ['Settings -> {"name":"config","section":"agent-defaults"}', "Agent defaults"]);
	assert.deepEqual(parentOf(at({ name: "config", section: "agent-defaults" }), names), home);
});

test("a schedule's edit page reads Schedules / its name / Edit, and each step leads to its page", () => {
	assert.deepEqual(read(at({ name: "schedule-edit", id: "s1" })), ['Schedules -> {"name":"schedules"}', 'Morning test run -> {"name":"schedule","id":"s1"}', "Edit"]);
	assert.deepEqual(read(at({ name: "schedule-new" })), ['Schedules -> {"name":"schedules"}', "New schedule"]);
});

test("a run's page reads Schedules / its schedule / when it ran, and Back goes to the schedule", () => {
	const run = at({ name: "schedule-run", id: "s1", run: "r1" });
	assert.deepEqual(read(run), ['Schedules -> {"name":"schedules"}', 'Morning test run -> {"name":"schedule","id":"s1"}', "Run, Today 09:00"]);
	assert.deepEqual(parentOf(run, names), at({ name: "schedule", id: "s1" }));
	assert.deepEqual(trail(at({ name: "schedule-run", id: "s1", run: "gone" }), names).at(-1)?.label, "Run");
});

test("an agent's pages read machine / repository / agent, then the page", () => {
	const agent = { machine: "m1", agent: "a1" };
	assert.deepEqual(read(at({ name: "agent", ...agent })), ['machine-c -> {"name":"list"} {"kind":"host","id":"m1"}', 'dine -> {"name":"list"} {"kind":"repo","name":"dine"}', "Fix the login bug"]);
	assert.deepEqual(read(at({ name: "changes", ...agent, project: "web", file: "src/a.ts" })).slice(2), ['Fix the login bug -> {"name":"agent","machine":"m1","agent":"a1"}', 'Changes -> {"name":"changes","machine":"m1","agent":"a1"}', "a.ts"]);
	assert.deepEqual(read(at({ name: "settings", ...agent })).at(-1), "Sandbox settings");
	assert.deepEqual(read(at({ name: "browser", ...agent, url: "http://x" })).at(-1), "Browser");
});

test("settings sections and the files editor sit under Settings", () => {
	assert.deepEqual(read(at({ name: "config", section: "credentials", machine: "m1" })), ['Settings -> {"name":"config","section":"agent-defaults"}', "Credentials"]);
	assert.deepEqual(read(at({ name: "config", section: "agent-defaults", machine: "m1", file: ".claude/CLAUDE.md" })), ['Settings -> {"name":"config","section":"agent-defaults"}', 'Agent defaults -> {"name":"config","section":"agent-defaults","machine":"m1"}', "CLAUDE.md"]);
});

test("a host's and a repository's lists sit under the kind of list they are", () => {
	assert.deepEqual(read(at({ name: "list" }, { kind: "host", id: "m1" })), ['Hosts -> {"name":"hosts"}', "machine-c"]);
	assert.deepEqual(read(at({ name: "list" }, { kind: "repo", name: "dine" })), ['Repositories -> {"name":"list"}', "dine"]);
	assert.deepEqual(read(at({ name: "new" })), ["New agent"]);
});

test("a workflow's pages sit under Workflows and the workflow", () => {
	const top = 'Workflows -> {"name":"workflows"}';
	const one = 'Inbox triage -> {"name":"workflow","id":"w1"}';
	assert.deepEqual(read(at({ name: "workflows" })), ["Workflows"]);
	assert.deepEqual(read(at({ name: "workflow-new" })), [top, "New workflow"]);
	assert.deepEqual(read(at({ name: "workflow", id: "w1" })), [top, "Inbox triage"]);
	assert.deepEqual(read(at({ name: "workflow-edit", id: "w1" })), [top, one, "Edit"]);
	assert.deepEqual(read(at({ name: "workflow-run", id: "w1", run: "r1" })), [top, one, "Run, Today 09:00"]);
	assert.deepEqual(trail(at({ name: "workflow", id: "gone" }), names).map((c) => c.label), ["Workflows", "gone"]);
});

test("names not known yet fall back to the ids in the address", () => {
	assert.deepEqual(trail(at({ name: "agent", machine: "m9", agent: "w2.0" }), names).map((c) => c.label), ["m9", "w2.0"]);
	assert.deepEqual(trail(at({ name: "schedule-edit", id: "gone" }), names).map((c) => c.label), ["Schedules", "Schedule", "Edit"]);
});

test("back goes to the breadcrumb's parent, and to all agents from a page with one segment", () => {
	assert.deepEqual(parentOf(at({ name: "schedule-edit", id: "s1" }), names), at({ name: "schedule", id: "s1" }));
	assert.deepEqual(parentOf(at({ name: "changes", machine: "m1", agent: "a1", project: "p", file: "f" }), names), at({ name: "changes", machine: "m1", agent: "a1" }));
	assert.deepEqual(parentOf(at({ name: "agent", machine: "m1", agent: "a1" }), names), at({ name: "list" }, { kind: "repo", name: "dine" }));
	assert.deepEqual(parentOf(at({ name: "new" }), names), home);
	assert.deepEqual(parentOf(at({ name: "list" }, { kind: "host", id: "m1" }), names), at({ name: "hosts" }));
});

test("the tab's title follows the breadcrumb", () => {
	assert.equal(pageTitle(at({ name: "schedule-edit", id: "s1" }), names), "Schedules / Morning test run / Edit · dine");
	assert.equal(pageTitle(home, names), "All agents · dine");
	assert.equal(pageTitle(at({ name: "list" }, { kind: "needs" }), names), "All agents / Needs you · dine");
	assert.equal(pageTitle(at({ name: "schedules" }), names), "Schedules · dine");
	assert.equal(pageTitle(at({ name: "config", section: "credentials" }), names), "Settings / Credentials · dine");
	assert.equal(pageTitle(at({ name: "profile" }), names), "Profile · dine");
	assert.equal(pageTitle(at({ name: "chat" }), names), "Chat · dine");
});

test("a narrow breadcrumb keeps its first and last segments and folds the middle", () => {
	const c = ["a", "b", "c", "d"];
	assert.deepEqual(collapse(c, 2), { head: ["a"], folded: ["b", "c"], tail: ["d"] });
	assert.deepEqual(collapse(c, 4), { head: c, folded: [], tail: [] });
	assert.deepEqual(collapse(["a", "b", "c"], 2), { head: ["a"], folded: ["b"], tail: ["c"] });
	assert.deepEqual(collapse(["a", "b"], 2), { head: ["a", "b"], folded: [], tail: [] });
});

test("with room for one segment, every segment but the page's own folds", () => {
	assert.deepEqual(collapse(["a", "b", "c"], 1), { head: [], folded: ["a", "b"], tail: ["c"] });
	assert.deepEqual(collapse(["a"], 1), { head: ["a"], folded: [], tail: [] });
});

test("an agent's tab reads its short title, then its machine, then dine; its pages lead with the page", () => {
	assert.equal(pageTitle(at({ name: "agent", machine: "m1", agent: "a1" }), names), "Fix the login bug · machine-c · dine");
	assert.equal(pageTitle(at({ name: "changes", machine: "m1", agent: "a1" }), names), "Changes · Fix the login bug · machine-c · dine");
	assert.equal(pageTitle(at({ name: "settings", machine: "m1", agent: "a1" }), names), "Sandbox settings · Fix the login bug · machine-c · dine");
	assert.equal(pageTitle(at({ name: "agent", machine: "m9", agent: "w2.0" }), names), "w2.0 · m9 · dine");
});

test("a pull request's page sits under GitHub", () => {
	assert.deepEqual(read(at({ name: "github-pr", repo: "acme/widget", number: 12 })), ['GitHub -> {"name":"github","list":"needs"}', "acme/widget#12"]);
	assert.equal(pageTitle(at({ name: "github-pr", repo: "acme/widget", number: 12 }), names), "GitHub / acme/widget#12 · dine");
});

test("a published document sits under Artifacts, by its title once known", () => {
	assert.deepEqual(read(at({ name: "artifacts" })), ["Artifacts"]);
	assert.deepEqual(read(at({ name: "artifact", id: "d1" })), ['Artifacts -> {"name":"artifacts"}', "Q3 report"]);
	assert.deepEqual(read(at({ name: "calls" })), ["Calls"]);
	assert.deepEqual(read(at({ name: "call", id: "c1" })), ['Calls -> {"name":"calls"}', "Call to Example Bistro"]);
	assert.deepEqual(read(at({ name: "network" })), ["Network"]);
	assert.deepEqual(read(at({ name: "hosts" })), ["Hosts"]);
	// Approving a terminal is where bringing work from a computer leads, from New agent.
	assert.deepEqual(read(at({ name: "device", code: "WXYZ-2345" })), ['New agent -> {"name":"new"}', "Approve a terminal"]);
	assert.deepEqual(trail(at({ name: "artifact", id: "gone" }), names).map((c) => c.label), ["Artifacts", "Document"]);
});

test("an agent's repo segment reads as owner/name where it is known, still leading to the repo's agents", () => {
	const owned: Names = { ...names, agent: () => ({ title: "Fix the login bug", repo: "https://github.com/acme/dine", label: "acme/dine" }) };
	const [, repo] = trail(at({ name: "agent", machine: "m1", agent: "a1" }), owned);
	assert.equal(repo.label, "acme/dine");
	assert.deepEqual(repo.to.nav, { kind: "repo", name: "https://github.com/acme/dine" });
});
