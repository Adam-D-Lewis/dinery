// Actions agents asked to do with approval, in the demo: the first machine
// keeps an email waiting for an answer, one sent and one declined. Approving
// sends it at once (a Gmail message id comes back); declining keeps it.

import type { Approval, Request, Response } from "./types";

const now = Date.now();
const mail = (subject: string, to: string[], body: string, cc?: string[]) => ({ kind: "mail_send" as const, to, ...(cc ? { cc } : {}), subject, body });
const base = { credential: "google-alice-gmail-send", account: "alice@example.com", workspace: "k3x9ab2q", agent: "k3x9ab2q", owner: null };

let kept: Approval[] = [
	{
		...base,
		id: "5c1e9a7b20d4f6e3",
		action: mail("Dinner on Friday", ["bob@example.com"], "Hi Bob,\n\nFriday at 7 works for us. I booked Example Bistro for four under Alice.\n\nSee you there,\nAlice", ["carol@example.com"]),
		state: "awaiting_approval",
		created_ms: now - 4 * 60_000,
		agent_title: "Triage my inbox",
	},
	{
		...base,
		id: "9f20b3c4d5e6a718",
		action: mail("Re: Invoice 1042", ["billing@example.com"], "Hello,\n\nThanks, the invoice is paid; the reference is PAY-1042.\n\nAlice"),
		state: "done",
		created_ms: now - 3 * 3_600_000,
		agent_title: "Triage my inbox",
		decided_by: "owner",
		decided_ms: now - 3 * 3_600_000 + 90_000,
		done_ms: now - 3 * 3_600_000 + 91_000,
		result: "18c2f0a9e4b7d311",
	},
	{
		...base,
		id: "6d7e8f9a0b1c2d3e",
		credential: "slack-example-dine-bot-token",
		account: "Example · dine-bot",
		action: { kind: "slack_post", channel: "#releases", text: "Deploy of v2.4.1 is done.\nAll checks are green; the release notes are in the PR." },
		state: "awaiting_approval",
		created_ms: now - 60_000,
		agent_title: "Ship the release",
	},
	{
		...base,
		id: "7a8b9c0d1e2f3a4b",
		credential: "twilio-example-ltd-send",
		account: "+15005550006 (Example Ltd)",
		action: { kind: "sms_send", to: "+447700900123", text: "Running 10 minutes late. Alice" },
		state: "done",
		created_ms: now - 2 * 3_600_000,
		agent_title: "Dinner plans",
		decided_by: "owner",
		decided_ms: now - 2 * 3_600_000 + 40_000,
		done_ms: now - 2 * 3_600_000 + 41_000,
		result: "SM0123456789abcdef0123456789abcdef",
	},
	{
		...base,
		id: "0a1b2c3d4e5f6a7b",
		action: mail("Unsubscribe", ["news@example.com"], "Please remove me from this list."),
		state: "declined",
		created_ms: now - 26 * 3_600_000,
		agent_title: "Clean up newsletters",
		decided_by: "owner",
		decided_ms: now - 26 * 3_600_000 + 300_000,
	},
];

/** The demo's answer to an approvals request, or null for any other. */
export function demoApprovals(req: Request, first: boolean): Response | null {
	if (req.op !== "approval_list" && req.op !== "approval_decide") return null;
	if (!first) return req.op === "approval_list" ? { result: "approvals", approvals: [] } : { result: "error", message: "no such action" };
	if (req.op === "approval_list") return { result: "approvals", approvals: kept };
	const a = kept.find((x) => x.id === req.id);
	if (!a) return { result: "error", message: "no such action" };
	if (a.state !== "awaiting_approval") return { result: "error", message: `it was already answered: it is ${a.state}` };
	const t = Date.now();
	const done: Approval = req.approve
		? { ...a, state: "done", decided_by: "owner", decided_ms: t, done_ms: t, result: "18c2f0a9e4b7d3aa" }
		: { ...a, state: "declined", decided_by: "owner", decided_ms: t };
	kept = kept.map((x) => (x.id === a.id ? done : x));
	return { result: "approval", approval: done };
}
