// Actions agents asked to do with a credential granted with approval
// (`dine mail send`): /approvals lists them, waiting ones first;
// /approvals/<id> is one, shown in full (from, to, cc, subject, body), where
// the owner approves or declines it. Nothing is sent before; what is sent is
// exactly what this page shows.

import { useState } from "preact/hooks";
import type { Dine } from "./dine";
import { Button, Icon, toast } from "./ui";
import { Link } from "./link";
import { useMe } from "./use-me";
import { ownerZone, showTime } from "./schedules-view";
import { useApprovals, type ApprovalStore } from "./approvals-store";
import { answerable, recipients, STATE_WORDS, stateTone, title, type KeptApproval } from "./approvals-view";
import "./run-page.css";
import "./run-strip.css";
import "./calls.css";

const when = (ms: number) => showTime(Math.floor(ms / 1000), ownerZone(), Math.floor(Date.now() / 1000));
const say = (e: unknown) => toast(e instanceof Error ? e.message : String(e), "bad");

function StateBadge({ k }: { k: KeptApproval }) {
	return <span class={`call-state tone-${stateTone(k.approval.state)}`}>{STATE_WORDS[k.approval.state]}</span>;
}

/** Approve and send, and Decline, for whoever may answer it. */
function Answer({ dine, store, k }: { dine: Dine; store: ApprovalStore; k: KeptApproval }) {
	const me = useMe(dine, dine.states.get(k.machine)?.machine);
	const [busy, setBusy] = useState(false);
	if (!answerable(k.approval, !!me && me.role !== "viewer")) return null;
	const run = (approve: boolean, done: string) => {
		setBusy(true);
		store.decide(k, approve).then(
			() => (toast(done), setBusy(false)),
			(e) => (say(e), setBusy(false)),
		);
	};
	return (
		<div class="call-actions">
			<Button class="btn-primary" icon={Icon.mail} busy={busy} onClick={() => run(true, "Sending")}>
				Approve and send
			</Button>
			<Button class="btn-quiet" icon={Icon.close} busy={busy} onClick={() => run(false, "Declined")}>
				Decline
			</Button>
		</div>
	);
}

/** /approvals/<id>: one, in full. */
export function ApprovalPage({ dine, id }: { dine: Dine; id: string }) {
	const { data, store } = useApprovals(dine);
	const k = data.list.find((x) => x.approval.id === id);
	if (!k)
		return (
			<main class="content settings-page">
				{data.loaded ? (
					<div class="panel empty-panel">
						<Icon.mail size={20} />
						<p class="hint">{data.error ?? "No such request, or its machine is not online."}</p>
					</div>
				) : (
					<span class="skeleton" style="height: 320px" />
				)}
			</main>
		);
	const a = k.approval;
	const m = a.action;
	const facts: [string, string][] = [
		["From", a.account],
		["Asked by", a.agent_title],
		["Asked", when(a.created_ms)],
		["Machine", dine.states.get(k.machine)?.machine.name ?? k.machine],
	];
	if (a.decided_by) facts.push([a.state === "declined" ? "Declined by" : "Approved by", a.decided_by === "owner" ? "the owner" : a.decided_by]);
	if (a.done_ms) facts.push([a.state === "done" ? "Sent" : "Ended", when(a.done_ms)]);
	return (
		<main class="content run-page call-page">
			<header class="run-head">
				<h1>{m.subject}</h1>
				<StateBadge k={k} />
				<dl class="run-facts">
					{facts.map(([key, v]) => (
						<div key={key}>
							<dt>{key}</dt>
							<dd>{v}</dd>
						</div>
					))}
				</dl>
			</header>
			<section class={`panel${a.state === "awaiting_approval" ? " call-approve" : ""}`} aria-labelledby="approval-mail-h">
				<h2 class="panel-title" id="approval-mail-h">
					{a.state === "awaiting_approval" && <Icon.alert size={16} />}
					{a.state === "awaiting_approval" ? "Send this email?" : "The email"}
				</h2>
				<dl class="run-facts">
					<div>
						<dt>To</dt>
						<dd>{m.to.join(", ")}</dd>
					</div>
					{!!m.cc?.length && (
						<div>
							<dt>Cc</dt>
							<dd>{m.cc.join(", ")}</dd>
						</div>
					)}
				</dl>
				<blockquote class="call-goal">{m.body}</blockquote>
				{a.state === "awaiting_approval" && (
					<p class="hint">
						Sent from {a.account} exactly as shown: plain text, these recipients and no others. Unanswered, this request expires 30 minutes after it was asked.
					</p>
				)}
				<Answer dine={dine} store={store} k={k} />
			</section>
			{(a.result || a.error) && (
				<section class={`panel call-outcome tone-${a.state === "done" ? "ok" : "bad"}`} aria-labelledby="approval-outcome-h">
					<h2 class="panel-title" id="approval-outcome-h">
						{a.state === "done" ? "Gmail receipt" : "Why it was not sent"}
					</h2>
					<p>
						{a.state === "done" ? (
							<>
								Gmail took it as message <code>{a.result}</code>.
							</>
						) : (
							a.error
						)}
					</p>
				</section>
			)}
		</main>
	);
}

function Row({ k }: { k: KeptApproval }) {
	const a = k.approval;
	return (
		<li class="run-history-row">
			<Link to={{ name: "approval", id: a.id }} class="run-history-main" label={`${title(a)}, ${STATE_WORDS[a.state]}`}>
				<span class="run-history-icon" aria-hidden="true">
					<Icon.mail size={18} />
				</span>
				<span class="run-history-text">
					<span class="run-history-line">
						<span class="run-history-when">{a.action.subject}</span>
						<StateBadge k={k} />
					</span>
					<span class="run-history-preview">
						{when(a.created_ms)} · {recipients(a)} · {a.agent_title}
					</span>
				</span>
			</Link>
		</li>
	);
}

/** /approvals: everything agents asked to do with approval that the person may see. */
export function ApprovalsPage({ dine }: { dine: Dine }) {
	const { data } = useApprovals(dine);
	return (
		<main class="content settings-page wf-list-page">
			<div class="page-head">
				<h1 class="head-with-icon">
					<Icon.mail size={24} />
					Approvals
				</h1>
				<p class="sub">
					Emails your agents asked to send with <code>dine mail send</code>, from an account you granted them with approval. Each is sent only after you approve it here, exactly as shown.
				</p>
			</div>
			{data.error && <p class="tone-bad">{data.error}</p>}
			{data.loaded ? (
				data.list.length ? (
					<div class="run-history">
						<ol>
							{data.list.map((k) => (
								<Row key={`${k.machine}:${k.approval.id}`} k={k} />
							))}
						</ol>
					</div>
				) : (
					<p class="hint">
						Nothing asked yet. Grant an agent's sandbox a Gmail send connection with approval (<code>dine cred grant SANDBOX NAME --ask</code>), and it asks here before each email.
					</p>
				)
			) : (
				<span class="skeleton" style="height: 240px" />
			)}
		</main>
	);
}
