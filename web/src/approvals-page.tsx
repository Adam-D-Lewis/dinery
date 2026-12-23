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
import { answerable, heading, noun, recipients, STATE_WORDS, stateTone, text, title, type KeptApproval } from "./approvals-view";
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
			<Button class="btn-primary" icon={k.approval.action.kind === "mail_send" ? Icon.mail : k.approval.action.kind === "sms_send" ? Icon.smartphone : Icon.comment} busy={busy} onClick={() => run(true, "Doing it")}>
				{k.approval.action.kind === "slack_post" ? "Approve and post" : "Approve and send"}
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
	const mail = m.kind === "mail_send";
	// The machine its sandbox runs on: a worker's, when the control plane keeps it.
	const ranOn = a.machine ?? k.machine;
	const facts: [string, string][] = [
		[m.kind === "slack_post" ? "As" : "From", a.account],
		["Asked by", a.agent_title],
		["Asked", when(a.created_ms)],
		["Machine", dine.states.get(ranOn)?.machine.name ?? ranOn],
	];
	if (a.decided_by) facts.push([a.state === "declined" ? "Declined by" : "Approved by", a.decided_by === "owner" ? "the owner" : a.decided_by]);
	if (a.done_ms) facts.push([a.state === "done" ? (m.kind === "slack_post" ? "Posted" : "Sent") : "Ended", when(a.done_ms)]);
	const what = noun(a);
	const verb = { mail_send: "send", slack_post: "post", sms_send: "send" }[m.kind];
	return (
		<main class="content run-page call-page">
			<header class="run-head">
				<h1>{heading(a)}</h1>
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
					{a.state === "awaiting_approval" ? `${verb === "post" ? "Post" : "Send"} this ${what}?` : `The ${what}`}
				</h2>
				<dl class="run-facts">
					{m.kind === "mail_send" ? (
						<>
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
						</>
					) : (
						<div>
							<dt>{m.kind === "slack_post" ? "Channel" : "To"}</dt>
							<dd>{recipients(a)}</dd>
						</div>
					)}
				</dl>
				<blockquote class="call-goal">{text(a)}</blockquote>
				{a.state === "awaiting_approval" && (
					<p class="hint">
						{mail
							? `Sent from ${a.account} exactly as shown: plain text, these recipients and no others.`
							: m.kind === "slack_post"
								? `Posted as ${a.account} exactly as shown: plain text, Slack's markup and links not turned into anything.`
								: `Sent from ${a.account} exactly as shown, to this number only.`}{" "}
						Unanswered, this request expires 30 minutes after it was asked.
					</p>
				)}
				<Answer dine={dine} store={store} k={k} />
			</section>
			{(a.result || a.error) && (
				<section class={`panel call-outcome tone-${a.state === "done" ? "ok" : "bad"}`} aria-labelledby="approval-outcome-h">
					<h2 class="panel-title" id="approval-outcome-h">
						{a.state === "done" ? `${{ mail_send: "Gmail", slack_post: "Slack", sms_send: "Twilio" }[m.kind]} receipt` : "Why it was not done"}
					</h2>
					<p>
						{a.state === "done" ? (
							<>
								{m.kind === "slack_post" ? "Slack posted it as" : `${mail ? "Gmail" : "Twilio"} took it as message`} <code>{a.result}</code>.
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
					{a.action.kind === "mail_send" ? <Icon.mail size={18} /> : a.action.kind === "sms_send" ? <Icon.smartphone size={18} /> : <Icon.comment size={18} />}
				</span>
				<span class="run-history-text">
					<span class="run-history-line">
						<span class="run-history-when">{heading(a)}</span>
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
					Emails, Slack messages and texts your agents asked to send (<code>dine mail send</code>, <code>dine slack post</code>, <code>dine sms</code>) with an account you granted them with approval. Each is done only after you approve it here, exactly as shown.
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
						Nothing asked yet. Grant an agent's sandbox a Gmail send, Slack or Twilio connection with approval (<code>dine cred grant SANDBOX NAME --ask</code>), and it asks here before each use.
					</p>
				)
			) : (
				<span class="skeleton" style="height: 240px" />
			)}
		</main>
	);
}
