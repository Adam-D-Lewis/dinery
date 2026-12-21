// The orchestrator chat in the demo: a canned orchestrator on the first
// machine that answers "status?" with a short summary linking a demo agent,
// and one proposal waiting for the owner. &chat=new starts with none, to see
// the Start screen; &chat=empty with one never asked anything.

import type { ChatItem, Orchestrator, Proposal, Request, Response } from "./types";

const MACHINE = "m-workstation";
/** Read as the page loads: the app rewrites the address to its own once it shows /chat. */
const ASKED = new URLSearchParams(globalThis.location?.search ?? "").get("chat");
const FRESH = ASKED === "new";
/** &chat=empty: an orchestrator that started and was never asked anything, to see the empty chat. */
const EMPTY = ASKED === "empty";

const SUMMARY = `Three agents on **workstation** need a look:

- [a1b2c3d4](/a/${MACHINE}/a1b2c3d4:0) (api-server): it asks to run the billing migration against staging. I put the answer up for your approval below.
- [e5f6a7b8](/a/${MACHINE}/e5f6a7b8:0) (web): the checkout tests run, 12 passed so far.
- [c9d0e1f2](/a/${MACHINE}/c9d0e1f2:0) (docs): 2 finished branches not pushed.

Nothing else is stuck.`;

/** A report as an orchestrator writes one: an agent named at the start of its first line, a bare link, a heading, code. */
const REPORT = `[k3x9p2qa](/a/m-studio/k3x9p2qa) opened a draft PR #42: https://github.com/example/app/pull/42 (26 files, +496/-33).

### What changed

- The checkout reaches the payments service through its own \`payments\` client (new setting \`checkout.paymentTools\`: hidden, deferred or direct).
- Commands like \`/mcp login\` now say what they did instead of "Ran /mcp".`;

const ANSWER: Proposal = { kind: "answer", agent: "a1b2c3d4:0", text: "yes" };

interface State {
	items: ChatItem[];
	rev: number;
	orch: Orchestrator | undefined;
	/** Bumped on every change, for a waiting `chat_get`. */
	wake: Set<() => void>;
}

let state: State | null = null;

/** The orchestrator's sandbox in the demo's list of the workstation's sandboxes. */
export const ORCHESTRATOR = "h0h1h2h3";

function seed(fresh: boolean): State {
	const now = Date.now();
	const s: State = { items: [], rev: 0, orch: undefined, wake: new Set() };
	if (fresh) return s;
	s.orch = { agent: ORCHESTRATOR, harness: { kind: "claude" }, state: "running", status: { state: "idle" }, credentials: ["claude-work"] };
	post(s, "dine", "Your orchestrator started with Claude Code.", now - 9 * 60_000);
	if (EMPTY) return s;
	post(s, "orchestrator", REPORT, now - 6 * 60_000);
	post(s, "owner", "status?", now - 3 * 60_000);
	post(s, "orchestrator", SUMMARY, now - 3 * 60_000 + 20_000);
	post(s, "orchestrator", "The migration only touches staging, and your prompt said staging is fine to change.", now - 3 * 60_000 + 25_000, ANSWER);
	return s;
}

function post(s: State, from: ChatItem["from"], text: string, at_ms = Date.now(), proposal?: Proposal): ChatItem {
	s.rev++;
	const item: ChatItem = { id: s.items.length + 1, rev: s.rev, at_ms, from, text, ...(proposal ? { proposal, decision: { state: "pending" } } : {}) };
	s.items.push(item);
	return item;
}

function changed(s: State) {
	for (const w of s.wake) w();
	s.wake.clear();
}

function update(s: State, id: number, change: Partial<ChatItem>) {
	const i = s.items.findIndex((x) => x.id === id);
	s.rev++;
	s.items[i] = { ...s.items[i], ...change, rev: s.rev };
	changed(s);
}

/** The orchestrator's turn: working for a moment, with its live line, then its answer. */
let stopped = false;

function reply(s: State, activity: string, text: string) {
	setTimeout(() => {
		if (!s.orch) return;
		stopped = false;
		s.orch = { ...s.orch, status: { state: "working" }, activity };
		changed(s);
		setTimeout(() => {
			if (!s.orch || stopped) return;
			s.orch = { ...s.orch, status: { state: "idle" }, activity: undefined };
			post(s, "orchestrator", text);
			changed(s);
		}, 1800);
	}, 400);
}

/** The reply to a chat request, or null for other requests. */
export async function demoChat(req: Request): Promise<Response | null> {
	if (req.op === "interrupt" && state?.orch && req.agent === state.orch.agent) {
		// Stop its turn: the answer it was writing never comes.
		const s = state;
		s.orch = { ...s.orch!, status: { state: "idle" }, activity: undefined };
		stopped = true;
		changed(s);
		return { result: "ok" };
	}
	if (!req.op.startsWith("chat_")) return null;
	// window.dineDemoChatDown: the control plane is restarting (a self-update), as a closed stream says it.
	if ((globalThis as { dineDemoChatDown?: boolean }).dineDemoChatDown) {
		await new Promise((ok) => setTimeout(ok, 50));
		throw new Error("closed before reply");
	}
	const s = (state ??= seed(FRESH));
	switch (req.op) {
		case "chat_get": {
			const fresh = () => s.items.some((i) => i.rev > req.after);
			// A wait ends early when the stand-in control plane goes down, as a closed stream ends it.
			if (!fresh() && req.wait_ms)
				await new Promise<void>((ok) => {
					s.wake.add(ok);
					setTimeout(ok, req.wait_ms!);
					const down = setInterval(() => (globalThis as { dineDemoChatDown?: boolean }).dineDemoChatDown && (clearInterval(down), ok()), 200);
					setTimeout(() => clearInterval(down), req.wait_ms!);
				});
			if ((globalThis as { dineDemoChatDown?: boolean }).dineDemoChatDown) throw new Error("closed before reply");
			return { result: "chat", items: s.items.filter((i) => i.rev > req.after), rev: s.rev, ...(s.orch ? { orchestrator: s.orch } : {}) };
		}
		case "chat_start":
			if (s.orch) return { result: "error", message: "you already have an orchestrator" };
			s.orch = { agent: ORCHESTRATOR, harness: req.harness, state: "running", status: { state: "idle" }, ...(req.credential ? { credentials: [req.credential] } : {}) };
			post(s, "dine", "Your orchestrator started.");
			changed(s);
			return { result: "created", agent: ORCHESTRATOR };
		case "chat_send":
			if (!s.orch) return { result: "error", message: "you have no orchestrator yet: start one first" };
			post(s, "owner", req.text);
			changed(s);
			if (/status/i.test(req.text)) reply(s, "Running dine ls", SUMMARY);
			else reply(s, "Reading the request", "On it. I will tell you here when there is something to look at.");
			return { result: "ok" };
		case "chat_decide": {
			const i = s.items.find((x) => x.id === req.id);
			if (!i?.proposal || i.decision?.state !== "pending") return { result: "error", message: `proposal ${req.id} was already decided` };
			update(s, i.id, { decision: req.approve ? { state: "approved", at_ms: Date.now() } : { state: "declined", at_ms: Date.now() } });
			return { result: "chat_proposal", ...(req.approve ? { proposal: i.proposal } : {}) };
		}
		case "chat_outcome": {
			const i = s.items.find((x) => x.id === req.id);
			if (i?.decision?.state !== "approved") return { result: "error", message: `proposal ${req.id} is not waiting for an outcome` };
			update(s, i.id, { decision: { state: "done", at_ms: Date.now(), ok: req.ok, text: req.text } });
			if (req.ok) reply(s, "Running dine show a1b2c3d4", "Thanks. The migration is running on staging; I will tell you when it finishes.");
			return { result: "ok" };
		}
	}
	return null;
}
