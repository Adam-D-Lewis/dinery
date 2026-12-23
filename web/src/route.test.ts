import { test } from "node:test";
import assert from "node:assert/strict";
import { appBase, atBase, canonicalUrl, formatRoute, parseRoute, underBase, type Route, frontDoor } from "./route.ts";

const home: Route = { view: { name: "list" }, nav: { kind: "all" }, filter: "all" };

const cases: [string, Route][] = [
	["/", home],
	["/?filter=needs", { ...home, filter: "needs" }],
	["/needs", { ...home, nav: { kind: "needs" } }],
	["/r/my%20repo?filter=idle", { ...home, nav: { kind: "repo", name: "my repo" }, filter: "idle" }],
	["/h/m-1", { ...home, nav: { kind: "host", id: "m-1" } }],
	["/a/m1/a1%3A0", { ...home, view: { name: "agent", machine: "m1", agent: "a1:0" } }],
	["/a/m1/a1%3A0/settings", { ...home, view: { name: "settings", machine: "m1", agent: "a1:0" } }],
	["/a/m1/a1%3A0/changes", { ...home, view: { name: "changes", machine: "m1", agent: "a1:0" } }],
	["/a/m1/a1%3A0/browser?url=http%3A%2F%2Fx%3A3000", { ...home, view: { name: "browser", machine: "m1", agent: "a1:0", url: "http://x:3000" } }],
	["/new", { ...home, view: { name: "new" } }],
	["/new?profile=bare", { ...home, view: { name: "new", profile: "bare" } }],
	["/new?repo=https%3A%2F%2Fgithub.com%2Foctocat%2Fwidget&branch=fix%2Fflaky&prompt=Fix%20it", { ...home, view: { name: "new", repo: "https://github.com/octocat/widget", branch: "fix/flaky", prompt: "Fix it" } }],
	["/github/needs-you", { ...home, view: { name: "github", list: "needs" } }],
	["/github/prs", { ...home, view: { name: "github", list: "mine" } }],
	["/github/agents", { ...home, view: { name: "github", list: "agents" } }],
	["/workflows", { ...home, view: { name: "workflows" } }],
	["/workflows/new", { ...home, view: { name: "workflow-new" } }],
	["/workflows/inbox-triage", { ...home, view: { name: "workflow", id: "inbox-triage" } }],
	["/workflows/inbox-triage/edit", { ...home, view: { name: "workflow-edit", id: "inbox-triage" } }],
	["/workflows/inbox-triage/runs", { ...home, view: { name: "workflow-runs", id: "inbox-triage" } }],
	["/workflows/inbox-triage/runs/r1", { ...home, view: { name: "workflow-run", id: "inbox-triage", run: "r1" } }],
	["/github/pr/acme/widget/12", { ...home, view: { name: "github-pr", repo: "acme/widget", number: 12 } }],
	["/profile", { ...home, view: { name: "profile" } }],
	["/artifacts", { ...home, view: { name: "artifacts" } }],
	["/artifacts/0123456789abcdef", { ...home, view: { name: "artifact", id: "0123456789abcdef" } }],
	["/transcripts", { ...home, view: { name: "transcripts" } }],
	["/transcripts/k3x9ab2q", { ...home, view: { name: "transcript", workspace: "k3x9ab2q" } }],
	["/chat", { ...home, view: { name: "chat" } }],
	["/calls", { ...home, view: { name: "calls" } }],
	["/calls/0123456789abcdef", { ...home, view: { name: "call", id: "0123456789abcdef" } }],
	["/approvals", { ...home, view: { name: "approvals" } }],
	["/approvals/0123456789abcdef", { ...home, view: { name: "approval", id: "0123456789abcdef" } }],
	["/network", { ...home, view: { name: "network" } }],
	["/hosts", { ...home, view: { name: "hosts" } }],
	["/device", { ...home, view: { name: "device" } }],
	["/device?code=WXYZ-2345", { ...home, view: { name: "device", code: "WXYZ-2345" } }],
	["/settings/agent-defaults", { ...home, view: { name: "config", section: "agent-defaults" } }],
	["/settings/credentials", { ...home, view: { name: "config", section: "credentials" } }],
	["/settings/sandboxes?machine=m%201", { ...home, view: { name: "config", section: "sandboxes", machine: "m 1" } }],
	["/settings/sandboxes?machine=m1", { ...home, view: { name: "config", section: "sandboxes", machine: "m1" } }],
	["/schedules", { ...home, view: { name: "schedules" } }],
	["/schedules/new", { ...home, view: { name: "schedule-new" } }],
	["/schedules/s%201", { ...home, view: { name: "schedule", id: "s 1" } }],
	["/schedules/s%201/edit", { ...home, view: { name: "schedule-edit", id: "s 1" } }],
	["/schedules/s%201/runs/r%201", { ...home, view: { name: "schedule-run", id: "s 1", run: "r 1" } }],
	["/a/m1/a1%3A0/changes?project=web&file=src%2Fa.ts", { ...home, view: { name: "changes", machine: "m1", agent: "a1:0", project: "web", file: "src/a.ts" } }],
	["/settings/agent-defaults?file=.claude%2FCLAUDE.md", { ...home, view: { name: "config", section: "agent-defaults", file: ".claude/CLAUDE.md" } }],
	["/settings/notifications", { ...home, view: { name: "config", section: "notifications" } }],
	["/settings/appearance", { ...home, view: { name: "config", section: "appearance" } }],
	["/settings/notifications?off=needs_input", { ...home, view: { name: "config", section: "notifications", off: "needs_input" } }],
	["/settings/notifications?off=run_failed&channel=push", { ...home, view: { name: "config", section: "notifications", off: "run_failed", channel: "push" } }],
];

test("every address parses to its view and formats back to itself", () => {
	for (const [url, route] of cases) {
		const [path, search = ""] = url.split("?");
		assert.deepEqual(parseRoute(path, search ? `?${search}` : ""), route, url);
		assert.equal(formatRoute(route), url);
	}
});

test("addresses the app does not know open the home page", () => {
	for (const [p, s] of [["/nope", ""], ["/settings/nope", ""], ["/settings/agent/x", ""], ["/profile/x", ""], ["/schedules/a/b", ""], ["/schedules/a/delete", ""], ["/schedules/a/runs", ""], ["/schedules/new/runs/r1", ""], ["/schedules/a/runs/r1/x", ""], ["/a/only-one", ""], ["/a/m/a/whatever", ""], ["/github/pr/acme/widget", ""], ["/github/nope", ""], ["/github/prs/x", ""], ["/github/pr/acme/widget/x", ""], ["/github/pr/acme/widget/0", ""], ["/github/pr/a/b/1/2", ""], ["/workflows/a/b", ""], ["/workflows/new/edit", ""], ["/workflows/new/runs/r1", ""], ["/agents/a/runs", ""], ["/artifacts/a/b", ""], ["/transcripts/a/b", ""], ["/calls/a/b", ""], ["/approvals/a/b", ""], ["/chat/x", ""], ["/network/x", ""], ["/hosts/x", ""], ["/device/x", ""], ["/", "?filter=bogus"]] as const) assert.deepEqual(parseRoute(p, s), home, p + s);
});

test("the person's Profile and the Settings sections are different screens", () => {
	assert.notDeepEqual(parseRoute("/profile", "").view, parseRoute("/settings", "").view);
	for (const id of ["profile", "device"]) assert.deepEqual(parseRoute(`/settings/${id}`, ""), { ...home, view: { name: "profile" } }, id);
});

test("the old agent profile addresses open Agent defaults", () => {
	assert.deepEqual(parseRoute("/settings/files", ""), { ...home, view: { name: "config", section: "agent-defaults" } });
});

test("a machine only rides along on a section that is per machine", () => {
	assert.deepEqual(parseRoute("/settings/users", "?machine=m1"), { ...home, view: { name: "config", section: "users" } });
	assert.equal(formatRoute({ ...home, view: { name: "config", section: "users", machine: "m1" } }), "/settings/users");
	// Fleet sections are read from the control plane: no machine to pick.
	for (const section of ["credentials", "connectors", "agent-defaults"] as const) {
		assert.deepEqual(parseRoute(`/settings/${section}`, "?machine=m1"), { ...home, view: { name: "config", section } });
		assert.equal(formatRoute({ ...home, view: { name: "config", section, machine: "m1" } }), `/settings/${section}`);
	}
});

test("the old address of a new schedule for an agent opens the new schedule form, which names no agent", () => {
	assert.deepEqual(parseRoute("/schedules", "?agent=w1%3A0"), { ...home, view: { name: "schedule-new" } });
	assert.deepEqual(parseRoute("/schedules/new", "?agent=w1%3A0"), { ...home, view: { name: "schedule-new" } });
});

test("a file rides along only on Agent defaults, and changes need a project for a file", () => {
	assert.deepEqual(parseRoute("/settings/credentials", "?file=x"), { ...home, view: { name: "config", section: "credentials" } });
	// The editor's address from before Agent defaults held the files.
	assert.deepEqual(parseRoute("/settings/files", "?file=x"), { ...home, view: { name: "config", section: "agent-defaults", file: "x" } });
	assert.deepEqual(parseRoute("/a/m/a/changes", "?file=x"), { ...home, view: { name: "changes", machine: "m", agent: "a" } });
});

test("Settings has no page of its own: its address is replaced by its first section's", () => {
	assert.deepEqual(parseRoute("/settings", ""), { ...home, view: { name: "config", section: "agent-defaults" } });
	assert.equal(canonicalUrl("/settings", ""), "/settings/agent-defaults");
	// The section's address before it was named for its label.
	assert.equal(canonicalUrl("/settings/agent", "?machine=m1"), "/settings/agent-defaults");
});

test("custom agents' old addresses lead to Workflows", () => {
	assert.deepEqual(parseRoute("/settings/agents", ""), { ...home, view: { name: "workflows" } });
	assert.equal(canonicalUrl("/settings/agents", ""), "/workflows");
	assert.equal(canonicalUrl("/settings/agents", "?machine=m1"), "/workflows");
	assert.equal(canonicalUrl("/agents/inbox-triage/runs/r1", ""), "/workflows/inbox-triage/runs/r1");
});

test("an address already in its own words is left as it is", () => {
	for (const [url] of cases) {
		const [path, search = ""] = url.split("?");
		assert.equal(canonicalUrl(path, search ? `?${search}` : ""), null, url);
	}
});

test("a turn-off link names a real kind and channel, or is ignored", () => {
	assert.deepEqual(parseRoute("/settings/notifications", "?off=bogus&channel=email"), { ...home, view: { name: "config", section: "notifications" } });
	assert.deepEqual(parseRoute("/settings/notifications", "?off=finished&channel=fax"), { ...home, view: { name: "config", section: "notifications", off: "finished" } });
	assert.deepEqual(parseRoute("/settings/users", "?off=finished"), { ...home, view: { name: "config", section: "users" } });
});

test("GitHub has no page of its own: its address is replaced by Needs you's", () => {
	assert.deepEqual(parseRoute("/github", ""), { ...home, view: { name: "github", list: "needs" } });
	assert.equal(canonicalUrl("/github", ""), "/github/needs-you");
});

test("the OAuth callback is the app's own page, and its address drops the provider's one-time code", () => {
	assert.deepEqual(parseRoute("/connectors/callback", "?state=s&code=c").view, { name: "connect-callback" });
	assert.equal(canonicalUrl("/connectors/callback", "?state=s&code=c"), "/connectors/callback");
	assert.deepEqual(parseRoute("/settings/connectors", "?machine=m1").view, { name: "config", section: "connectors" });
	assert.equal(formatRoute({ view: { name: "config", section: "connectors", machine: "m1" }, nav: { kind: "all" }, filter: "all" }), "/settings/connectors");
});

test("New agent opens on Full for any profile but bare", () => {
	assert.deepEqual(parseRoute("/new", "?profile=full"), { ...home, view: { name: "new" } });
	assert.deepEqual(parseRoute("/new", "?profile=nope"), { ...home, view: { name: "new" } });
});

test("the app finds the folder it is served from by where its script is, and reads and writes addresses inside it", () => {
	assert.equal(appBase("https://example.org/assets/app-1.js"), "/");
	assert.equal(appBase("https://example.org/dine/app/assets/app-1.js"), "/dine/app/");
	assert.equal(underBase("/dine/app/network", "/dine/app/"), "/network");
	assert.equal(underBase("/dine/app/", "/dine/app/"), "/");
	assert.equal(underBase("/dine/app", "/dine/app/"), "/");
	assert.equal(underBase("/network", "/"), "/network");
	assert.equal(atBase("/network?filter=needs", "/dine/app/"), "/dine/app/network?filter=needs");
	assert.equal(atBase("/", "/dine/app/"), "/dine/app/");
	assert.equal(atBase("/network", "/"), "/network");
	// An address outside the folder is the app's home, not someone else's screen.
	assert.equal(underBase("/elsewhere/x", "/dine/app/"), "/");
});

test("a preview's plain address signs in here and keeps its host and path through sign-in", () => {
	const search = "?host=3000-k3x9ab2q.preview.example.net&path=%2Fdocs%3Fx%3D1";
	assert.deepEqual(parseRoute("/preview-auth", search).view, { name: "preview-auth", host: "3000-k3x9ab2q.preview.example.net", path: "/docs?x=1" });
	assert.equal(canonicalUrl("/preview-auth", search), null);
	assert.deepEqual(parseRoute("/preview-auth", "").view, { name: "preview-auth", host: "", path: "/" });
});

test("the app opens on the chat: only a plain visit to the home address goes there", () => {
	assert.equal(frontDoor("/", "", ""), "/chat");
	for (const [path, search, hash] of [
		["/", "?filter=needs", ""],
		["/", "?demo=agents", ""],
		["/", "", "#agent=m1:k3x9ab2q"],
		["/needs", "", ""],
		["/a/m1/k3x9ab2q", "", ""],
		["/chat", "", ""],
	]) {
		assert.equal(frontDoor(path, search, hash), null, `${path}${search}${hash}`);
	}
});
