// Actions agents asked their owner to approve with a credential granted
// with approval (`dine mail send`), as the app lists them: each machine
// keeps its sandboxes' own, so the list is every machine's answer together.
// What one shows and which buttons it has.

import type { Approval, ApprovalState } from "./types";

/** An action and the machine that keeps (and does) it. */
export interface KeptApproval {
	machine: string;
	approval: Approval;
}

const rank = (s: ApprovalState) => (s === "awaiting_approval" ? 0 : s === "approved" ? 1 : 2);

/** Every machine's actions: waiting for an answer first, then being done, then newest first. */
export function mergedApprovals(answers: [string, Approval[]][]): KeptApproval[] {
	return answers
		.flatMap(([machine, list]) => list.map((approval) => ({ machine, approval })))
		.sort((a, b) => rank(a.approval.state) - rank(b.approval.state) || b.approval.created_ms - a.approval.created_ms || (a.approval.id < b.approval.id ? 1 : -1));
}

/** Whether someone who may answer (`canAct`: not a viewer) gets Approve and Decline. */
export function answerable(a: Approval, canAct: boolean): boolean {
	return canAct && a.state === "awaiting_approval";
}

/** Something waits or is being done: read the list again soon. */
export function hasPending(list: KeptApproval[]): boolean {
	return list.some((k) => rank(k.approval.state) < 2);
}

export function stateTone(s: ApprovalState): "needs" | "run" | "bad" | "ok" | "off" {
	if (s === "awaiting_approval") return "needs";
	if (s === "approved") return "run";
	if (s === "failed") return "bad";
	if (s === "done") return "ok";
	return "off";
}

export const STATE_WORDS: Record<ApprovalState, string> = {
	awaiting_approval: "Waiting for your approval",
	declined: "Declined",
	expired: "Expired",
	approved: "Being done",
	done: "Done",
	failed: "Not done",
};

/** What it asks, in a few words: "Email to bob@example.com". */
export function title(a: Approval): string {
	const x = a.action;
	if (x.kind === "mail_send") return `Email to ${x.to.join(", ")}`;
	return x.kind === "slack_post" ? `Slack message to ${x.channel}` : `Text to ${x.to}`;
}

/** Its own name, as a list row and the page's heading show it: an email's subject, a message's channel. */
export function heading(a: Approval): string {
	const x = a.action;
	return x.kind === "mail_send" ? x.subject : title(a);
}

/** Where it goes, as one line: every recipient (To then Cc), or the channel. */
export function recipients(a: Approval): string {
	const x = a.action;
	if (x.kind === "slack_post") return x.channel;
	if (x.kind === "sms_send") return x.to;
	const cc = x.cc ?? [];
	return cc.length ? `${x.to.join(", ")}; cc ${cc.join(", ")}` : x.to.join(", ");
}

/** The text the owner approves: an email's body, a message's text. */
export function text(a: Approval): string {
	return a.action.kind === "mail_send" ? a.action.body : a.action.text;
}

/** What kind it is, in a word, as its page names it: "email". */
export function noun(a: Approval): string {
	return { mail_send: "email", slack_post: "Slack message", sms_send: "text" }[a.action.kind];
}
