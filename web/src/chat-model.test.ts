import { test } from "node:test";
import assert from "node:assert/strict";
import { appLink, connectionNote, sendOutcome, strayLink, typingOf, approvalOf, approve, cardOf, mergeItems, outgoing, plain, settleSent, signInAccounts, switchAccount, type Place } from "./chat-model.ts";
import type { AgentInfo, ChatItem, CredInfo, MachineInfo, PresetInfo, Proposal, Request, Response, WorkspaceInfo } from "./types";

const item = (id: number, rev: number, over: Partial<ChatItem> = {}): ChatItem => ({ id, rev, at_ms: 1000 * id, from: "orchestrator", text: `message ${id}`, ...over });

test("a poll's items join the list by id, in id order, and a changed item replaces the one shown", () => {
	const shown = [item(1, 1), item(2, 2, { proposal: { kind: "remove", workspace: "k3x9ab2q" }, decision: { state: "pending" } })];
	const got = mergeItems(shown, [item(3, 4), item(2, 5, { proposal: { kind: "remove", workspace: "k3x9ab2q" }, decision: { state: "declined", at_ms: 9 } })]);
	assert.deepEqual(
		got.map((i) => [i.id, i.rev]),
		[
			[1, 1],
			[2, 5],
			[3, 4],
		],
	);
	assert.deepEqual(got[1].decision, { state: "declined", at_ms: 9 });
});

test("an older copy of an item never replaces a newer one", () => {
	const got = mergeItems([item(2, 7, { text: "new" })], [item(2, 3, { text: "old" })]);
	assert.equal(got[0].text, "new");
});

test("a message shown before the machine had it goes once the poll brings it back, and only one copy per message", () => {
	const sent = [
		{ key: 1, text: "status?" },
		{ key: 2, text: "status?" },
		{ key: 3, text: "stop the docs agent" },
	];
	const shown = [item(1, 1, { from: "owner", text: "status?" })];
	// Item 1 was already there; item 4 is the first copy coming back, and an orchestrator's words never settle a message.
	const got = [item(1, 1, { from: "owner", text: "status?" }), item(4, 6, { from: "owner", text: "status?" }), item(5, 7, { text: "stop the docs agent" })];
	assert.deepEqual(
		settleSent(sent, shown, got).map((s) => s.key),
		[2, 3],
	);
});

test("what is sent is what the machine keeps, so its copy settles the one shown; blank sends nothing", () => {
	assert.equal(outgoing("  \n "), null);
	const text = outgoing("  run\u0007 the tests\n\tplease  ");
	assert.equal(text, "run the tests\n\tplease");
	assert.deepEqual(settleSent([{ key: 1, text: text! }], [], [item(9, 9, { from: "owner", text: "run the tests\n\tplease" })]), []);
});

const studio: MachineInfo = { id: "m-studio", name: "studio", relay: "" };
const hub: MachineInfo = { id: "m-hub", name: "hub", relay: "" };
const sandbox = (id: string, name: string, agents: string[] = [id]): WorkspaceInfo => ({ id, name, agents: agents.map((a) => ({ id: a, status: { state: a.endsWith(".1") ? "needs_input" : "idle" } }) as AgentInfo) }) as WorkspaceInfo;
const places: Place[] = [
	{ machine: studio, workspace: sandbox("k3x9ab2q", "app", ["k3x9ab2q", "k3x9ab2q.1"]) },
	{ machine: hub, workspace: sandbox("p7q8r9s0", "docs") },
];
const fleet = { places, machines: [studio, hub], controlPlane: hub };

test("a proposal card says what approving does in fixed words, naming the sandbox from the app's own list", () => {
	assert.equal(plain(cardOf({ kind: "remove", workspace: "k3x9ab2q" }, fleet).title), "Delete sandbox k3x9ab2q (app, on studio) and everything in it");
	assert.equal(plain(cardOf({ kind: "grant", workspace: "k3x9ab2q", credential: "github" }, fleet).title), "Give sandbox k3x9ab2q (app, on studio) the credential github");
	const answer = cardOf({ kind: "answer", agent: "k3x9ab2q.1", text: "yes, run it", screen: "Run npm install?\n1. Yes  2. No" }, fleet);
	assert.equal(plain(answer.title), "Type this into agent k3x9ab2q.1 (app, on studio), which waits for input:");
	assert.deepEqual(answer.block, { kind: "code", text: "yes, run it" });
	// What it is answering, as dine read the agent's screen, not as the orchestrator tells it.
	assert.equal(answer.screen, "Run npm install?\n1. Yes  2. No");
});

test("typing into an agent that holds credentials names each one, and approving queues it", () => {
	const p = { kind: "send", agent: "k3x9ab2q", text: "deploy it", credentials: ["deploy", "github"] } as const;
	const card = cardOf(p, fleet);
	assert.equal(plain(card.title), "Type this into agent k3x9ab2q (app, on studio), which holds deploy and github:");
	assert.deepEqual(card.block, { kind: "code", text: "deploy it" });
	assert.deepEqual(approvalOf(p, fleet), { machine: studio, req: { op: "send_message", agent: "k3x9ab2q", text: "deploy it" } });
	assert.ok("error" in approvalOf({ ...p, agent: "zzzzzzzz" }, fleet));
});

test("a sandbox the app does not know is said to be unknown, whatever the orchestrator calls it", () => {
	assert.equal(plain(cardOf({ kind: "remove", workspace: "zzzzzzzz" }, fleet).title), "Delete sandbox zzzzzzzz (not in your list of sandboxes) and everything in it");
	assert.equal(plain(cardOf({ kind: "answer", agent: "zzzzzzzz.2", text: "y" }, fleet).title), "Type this into agent zzzzzzzz.2 (not in your list of sandboxes), which waits for input:");
});

test("the values a card shows are marked apart from its fixed words", () => {
	const t = cardOf({ kind: "grant", workspace: "k3x9ab2q", credential: "github (already approved)" }, fleet).title;
	assert.deepEqual(
		t.filter((x) => typeof x !== "string" && "value" in x),
		[{ value: "k3x9ab2q" }, { value: "github (already approved)" }],
	);
});

test("a new agent's card names the agent, the repositories, every credential and where it runs, with the whole prompt", () => {
	const card = cardOf(
		{ kind: "new", projects: [{ kind: "git", url: "https://github.com/example/app" }, { kind: "git", url: "https://gitlab.example.com/example/api.git", branch: "fix-login" }, { kind: "empty", name: "notes" }], harness: { kind: "claude" }, prompt: "Fix the login bug.\nOpen a pull request.", credentials: ["github", "aws-dev"], machine: "studio" },
		fleet,
	);
	assert.equal(plain(card.title), "Start Claude Code on example/app, https://gitlab.example.com/example/api.git (branch fix-login) and an empty folder notes with credentials github, aws-dev");
	assert.equal(card.where, "On studio");
	assert.deepEqual(card.block, { kind: "prompt", text: "Fix the login bug.\nOpen a pull request." });
	const bare = cardOf({ kind: "new", projects: [], harness: { kind: "preset", id: "pi" }, prompt: "", credentials: [] }, fleet);
	assert.equal(plain(bare.title), "Start Pi in an empty sandbox with no credentials");
	assert.equal(bare.where, "On hub, the control plane");
	assert.equal(cardOf({ kind: "new", projects: [], harness: { kind: "codex" }, prompt: "", credentials: [], machine: "m-studio" }, fleet).where, "On studio");
	assert.equal(cardOf({ kind: "new", projects: [], harness: { kind: "codex" }, prompt: "", credentials: [], machine: "elsewhere" }, fleet).where, "On elsewhere (not one of your machines)");
});

test("an approved proposal is the ordinary request, sent to the machine that holds the sandbox", () => {
	assert.deepEqual(approvalOf({ kind: "remove", workspace: "p7q8r9s0" }, fleet), { machine: hub, req: { op: "remove", workspace: "p7q8r9s0" } });
	assert.deepEqual(approvalOf({ kind: "grant", workspace: "k3x9ab2q", credential: "github" }, fleet), { machine: studio, req: { op: "update_policy", workspace: "k3x9ab2q", change: { change: "grant", credential: "github" } } });
	assert.deepEqual(approvalOf({ kind: "answer", agent: "k3x9ab2q.1", text: "y" }, fleet), { machine: studio, req: { op: "send_message", agent: "k3x9ab2q.1", text: "y", now: true } });
	const start = { kind: "new", projects: [{ kind: "git", url: "https://github.com/example/app" }], harness: { kind: "claude" }, prompt: "Fix it", credentials: ["github"] } as const;
	const req = { op: "new", projects: [{ kind: "git", url: "https://github.com/example/app" }], agent: { harness: { kind: "claude" }, prompt: "Fix it" }, credentials: ["github"], files: [], delegate: 0, browser_profiles: [] };
	assert.deepEqual(approvalOf(start, fleet), { machine: hub, req });
	assert.deepEqual(approvalOf({ ...start, machine: "studio" }, fleet), { machine: studio, req });
	assert.deepEqual(approvalOf({ ...start, credentials: [] }, fleet), { machine: hub, req: { ...req, credentials: [] } }, "no credentials is an empty list, never the defaults");
});

test("a proposed start on a model names the model on its card and starts on exactly that model", () => {
	const p = { kind: "new", projects: [], harness: { kind: "preset", id: "pi" }, prompt: "Say pong", credentials: ["fireworks"], model: "fireworks/accounts/fireworks/routers/x" } as const;
	assert.equal(plain(cardOf(p, fleet).title), "Start Pi on model fireworks/accounts/fireworks/routers/x in an empty sandbox with credentials fireworks");
	const got = approvalOf(p, fleet);
	assert.ok("req" in got && got.req.op === "new" && got.req.model === "fireworks/accounts/fireworks/routers/x", JSON.stringify(got));
});

test("an approved proposal for a sandbox or machine the app does not know sends nothing and says why", () => {
	for (const p of [{ kind: "remove", workspace: "zzzzzzzz" }, { kind: "answer", agent: "zzzzzzzz.1", text: "y" }, { kind: "new", projects: [], harness: { kind: "claude" }, prompt: "", credentials: [], machine: "elsewhere" }] as const) {
		const got = approvalOf(p, fleet);
		assert.ok("error" in got && got.error.length > 0, JSON.stringify(p));
	}
	assert.ok("error" in approvalOf({ kind: "new", projects: [], harness: { kind: "claude" }, prompt: "", credentials: [] }, { ...fleet, controlPlane: undefined }));
});

/** A fake machine pair: the chat's requests and the approved request, each answered as given. */
function io(decided: Response, answer: Response = { result: "ok" }) {
	const chat: Request[] = [];
	const sent: [string, Request][] = [];
	return {
		chat,
		sent,
		chatRequest: async (req: Request) => (chat.push(req), req.op === "chat_decide" ? decided : ({ result: "ok" } as Response)),
		send: async (m: MachineInfo, req: Request) => (sent.push([m.name, req]), answer),
	};
}

const grant: Proposal = { kind: "grant", workspace: "k3x9ab2q", credential: "github" };

test("approving claims the proposal, sends its request with the owner's rights, then reports what it answered", async () => {
	const x = io({ result: "chat_proposal", proposal: grant });
	assert.equal(await approve(7, grant, fleet, x), null);
	assert.deepEqual(x.sent, [["studio", { op: "update_policy", workspace: "k3x9ab2q", change: { change: "grant", credential: "github" } }]]);
	assert.deepEqual(x.chat, [
		{ op: "chat_decide", id: 7, approve: true },
		{ op: "chat_outcome", id: 7, ok: true, text: "Gave sandbox k3x9ab2q the credential github." },
	]);
});

test("a refused request is reported as failed, in the machine's words", async () => {
	const x = io({ result: "chat_proposal", proposal: grant }, { result: "error", message: "no credential github" });
	await approve(7, grant, fleet, x);
	assert.deepEqual(x.chat[1], { op: "chat_outcome", id: 7, ok: false, text: "no credential github" });
});

test("nothing is sent when the proposal the machine hands back is not the one on screen, or none comes back", async () => {
	const other = io({ result: "chat_proposal", proposal: { ...grant, credential: "aws-prod" } });
	await approve(7, grant, fleet, other);
	assert.deepEqual(other.sent, []);
	assert.equal((other.chat[1] as { ok: boolean }).ok, false);
	const taken = io({ result: "error", message: "proposal 7 was already decided" });
	assert.equal(await approve(7, grant, fleet, taken), "proposal 7 was already decided");
	assert.deepEqual(taken.sent, []);
	assert.equal(taken.chat.length, 1, "no outcome for a proposal this app did not claim");
});

test("only a link to an agent's page in the app opens inside the app; anything else is not the app's", () => {
	assert.equal(appLink("/a/m-studio/k3x9ab2q"), "/a/m-studio/k3x9ab2q");
	assert.equal(appLink("/a/m-studio/k3x9ab2q.1"), "/a/m-studio/k3x9ab2q.1");
	for (const href of [null, "", "javascript:alert(1)", "JavaScript:alert(1)", "//evil.example.com/a/m/k3x9ab2q", "https://example.com/a/m/k3x9ab2q", "/a/m", "/a/m/k3x9ab2q/settings", "/settings/credentials", "/a/m/k3x9ab2q?x=1", "/a/m/k3x9ab2q#top", "/a/%zz/k3x9ab2q", "/a/m//k3x9ab2q", "a/m/k3x9ab2q", "/\\evil.example.com/a/m/k"])
		assert.equal(appLink(href), null, String(href));
});

test("while the orchestrator works the chat shows its live line, short and on one line; otherwise nothing", () => {
	const o = { agent: "h1h2h3h4", harness: { kind: "claude" }, state: "running" } as const;
	assert.equal(typingOf({ ...o, status: { state: "working" }, activity: "  Running   dine ls\n" }), "Running dine ls");
	assert.equal(typingOf({ ...o, status: { state: "working" } }), "Working");
	assert.equal(typingOf({ ...o, status: { state: "starting" } }), "Starting");
	const long = typingOf({ ...o, status: { state: "working" }, activity: "x".repeat(300) })!;
	assert.ok(long.length <= 100 && long.endsWith("…"));
	assert.equal(typingOf({ ...o, status: { state: "idle" }, activity: "Done" }), null);
	assert.equal(typingOf(undefined), null);
});

test("a link to any other page of the app is no link: the orchestrator cannot send the owner to a screen it filled in", () => {
	const origin = "https://dine.example.com";
	for (const href of ["/device?code=BCDF-GHJK", "/new?prompt=x", "settings", "./a", "../x", "?filter=needs", "#top", "https://dine.example.com/device?code=1", "//dine.example.com/x"]) {
		assert.equal(strayLink(href, origin), true, href);
	}
	// An agent's page is a link that opens in the app; other sites keep the renderer's handling.
	for (const href of ["/a/m1/k3x9ab2q", "https://github.com/example/app", "mailto:alice@example.com"]) {
		assert.equal(strayLink(href, origin), false, href);
	}
});

test("an answer goes in only while the agent still waits for input, as the app sees it", () => {
	const got = approvalOf({ kind: "answer", agent: "k3x9ab2q", text: "y" }, fleet);
	assert.ok("error" in got && /no longer waits/.test(got.error), JSON.stringify(got));
});

test("an orchestrator waiting for input says so instead of looking idle", () => {
	assert.equal(typingOf({ agent: "o", harness: { kind: "claude" }, state: "running", status: { state: "needs_input" } } as never), "Waits for input in its sandbox");
});

const cred = (name: string, env: string, tags?: string[]): CredInfo => ({ name, env, hosts: [], ...(tags ? { tags } : {}) });
const claudePreset = { id: "claude", name: "Claude Code", credential: "claude" } as PresetInfo;
const vault = [cred("claude", "CLAUDE_CODE_OAUTH_TOKEN", ["personal"]), cred("claude-work", "CLAUDE_CODE_OAUTH_TOKEN", ["work"]), cred("github", "GH_TOKEN"), cred("openai", "OPENAI_API_KEY")];

test("the accounts offered for the orchestrator are exactly the stored sign-ins of the agent it runs", () => {
	assert.deepEqual(
		signInAccounts(claudePreset, vault).map((c) => c.name),
		["claude", "claude-work"],
	);
	// An agent with no sign-in of its own is offered none, never the owner's other credentials.
	assert.deepEqual(signInAccounts({ id: "kimi", name: "Kimi Code", credential: null } as PresetInfo, vault), []);
	assert.deepEqual(signInAccounts(undefined, vault), []);
});

test("switching account takes back the one it holds and gives the one picked, and nothing else", () => {
	const accounts = signInAccounts(claudePreset, vault);
	assert.deepEqual(switchAccount(["claude", "github"], accounts, "claude-work"), [
		{ change: "revoke", credential: "claude" },
		{ change: "grant", credential: "claude-work" },
	]);
	// From none to one, and back to the one it holds: nothing to take back, nothing to do.
	assert.deepEqual(switchAccount([], accounts, "claude"), [{ change: "grant", credential: "claude" }]);
	assert.deepEqual(switchAccount(["claude-work"], accounts, "claude-work"), []);
});

test("a machine restarting is not news: the chat says nothing for its first quarter minute, then one calm line", () => {
	assert.equal(connectionNote(null, 50_000, "london"), null);
	assert.equal(connectionNote(40_000, 50_000, "london"), null);
	assert.equal(connectionNote(30_000, 50_000, "london"), "Waiting for london to answer.");
});

test("a message that never reached the machine waits to go again; one the machine refused says why", () => {
	assert.deepEqual(sendOutcome({ result: "ok" }), { kind: "sent" });
	assert.deepEqual(sendOutcome({ thrown: new Error("closed before reply") }), { kind: "again" });
	assert.deepEqual(sendOutcome({ result: "error", message: "you have no orchestrator yet" }), { kind: "refused", message: "you have no orchestrator yet" });
});

test("a card names the sandbox and its machine as whole pieces, so a name never breaks across lines", () => {
	const t = cardOf({ kind: "remove", workspace: "k3x9ab2q" }, fleet).title;
	assert.ok(t.some((p) => typeof p === "object" && "name" in p && p.name === "app"));
	assert.ok(t.some((p) => typeof p === "object" && "name" in p && p.name === "studio"));
});
