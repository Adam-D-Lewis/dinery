// /device: a terminal on the person's computer (`curl .../handoff | sh`)
// shows a code and waits; here the person looks the code up, sees what asks,
// picks the machine for the agent and approves or denies it. Only the
// gateway machine knows the terminals that wait (gateway.ts).

import { useEffect, useState } from "preact/hooks";
import type { Dine } from "./dine";
import type { Response } from "./types";
import { askGateway } from "./gateway";
import { ago, userCode } from "./device-code";
import { Segmented } from "./segmented";
import { Button, Icon } from "./ui";
import "./run-page.css";
import "./calls.css";
import "./device.css";

type Asked = Extract<Response, { result: "device_request" }> & { seen: number };

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

export function DevicePage({ dine, code: given }: { dine: Dine; code?: string }) {
	const [typed, setTyped] = useState((given ?? "").toUpperCase());
	const [asked, setAsked] = useState<Asked | null>(null);
	const [machine, setMachine] = useState<string | null>(null);
	const [busy, setBusy] = useState<"look" | "approve" | "deny" | null>(null);
	const [error, setError] = useState<string | null>(null);
	const [decided, setDecided] = useState<boolean | null>(null);
	const [creds, setCreds] = useState(false);
	const [now, setNow] = useState(Date.now());
	const code = userCode(typed);
	const machines = [...dine.states.values()];
	const chosen = machine ?? dine.gatewayId ?? machines[0]?.machine.id ?? "";

	// While a request shows, its ages count on.
	useEffect(() => {
		if (!asked || decided !== null) return;
		const t = setInterval(() => setNow(Date.now()), 1000);
		return () => clearInterval(t);
	}, [asked, decided]);

	const lookUp = async (c: string) => {
		setBusy("look");
		setError(null);
		setAsked(null);
		setDecided(null);
		try {
			const r = await askGateway(dine, { op: "device_lookup", user_code: c }, "device_request");
			setAsked({ ...r, seen: Date.now() });
			setNow(Date.now());
		} catch (e) {
			setError(message(e));
		} finally {
			setBusy(null);
		}
	};
	// A link that carries the code looks it up at once.
	useEffect(() => {
		const c = given ? userCode(given) : null;
		if (c && dine.gateway) void lookUp(c);
	}, []);

	const decide = async (approve: boolean) => {
		if (!asked) return;
		setBusy(approve ? "approve" : "deny");
		setError(null);
		try {
			await askGateway(dine, { op: "device_decide", user_code: asked.user_code, approve, credentials: approve && creds, ...(approve && chosen ? { machine: chosen } : {}) }, "ok");
			setDecided(approve);
		} catch (e) {
			setError(message(e));
		} finally {
			setBusy(null);
		}
	};

	const since = asked ? Math.floor((now - asked.seen) / 1000) : 0;
	const left = asked ? Math.max(0, asked.expires_secs - since) : 0;

	return (
		<main class="content run-page device-page">
			<header class="run-head">
				<h1>Approve a terminal</h1>
				<p class="sub">A terminal on your computer asks to send the work in its folder here, and to start an agent with it.</p>
			</header>
			{!dine.gateway ? (
				<section class="panel">
					<p class="hint">Terminals ask through the app's website. Open this page there to approve one.</p>
				</section>
			) : (
				<form
					class="panel device-look"
					onSubmit={(e) => {
						e.preventDefault();
						if (code) void lookUp(code);
					}}
				>
					<div class="field">
						<label for="device-code">Code the terminal shows</label>
						<div class="device-look-row">
							<input id="device-code" class="input mono" value={typed} placeholder="XXXX-XXXX" autoComplete="off" autoCapitalize="characters" spellcheck={false} maxLength={12} aria-invalid={typed.trim() !== "" && !code ? "true" : undefined} onInput={(e) => setTyped(e.currentTarget.value.toUpperCase())} />
							<Button type="submit" busy={busy === "look"} disabled={!code || busy !== null}>
								Look up
							</Button>
						</div>
					</div>
					{error !== null && !asked && (
						<p class="error-text" role="alert">
							{error}
						</p>
					)}
				</form>
			)}
			{asked && decided === null && (
				<section class="panel call-approve device-ask" aria-labelledby="device-ask-h">
					<h2 class="panel-title" id="device-ask-h">
						<Icon.terminal size={16} />
						A terminal asks to send its work
					</h2>
					<p class="call-number">{asked.user_code}</p>
					<dl class="run-facts">
						<div>
							<dt>Folder</dt>
							<dd class="mono">{asked.folder}</dd>
						</div>
						<div>
							<dt>Branch</dt>
							<dd class="mono">{asked.branch}</dd>
						</div>
						{asked.github && (
							<div>
								<dt>Repository</dt>
								<dd class="mono">{asked.github}</dd>
							</div>
						)}
						{asked.prompt && (
							<div>
								<dt>First message</dt>
								<dd class="device-prompt">{asked.prompt}</dd>
							</div>
						)}
						<div>
							<dt>From</dt>
							<dd class="mono">{asked.from}</dd>
						</div>
						<div>
							<dt>Asked</dt>
							<dd>{ago(asked.age_secs + since)} ago</dd>
						</div>
						<div>
							<dt>Expires</dt>
							<dd>{left > 0 ? `in ${ago(left)}` : "expired"}</dd>
						</div>
					</dl>
					{machines.length > 1 && (
						<div class="field">
							<span class="device-label">Start the agent on</span>
							<Segmented label="Start the agent on" value={chosen} options={machines.map((s) => ({ value: s.machine.id, label: s.machine.name, disabled: s.link === "offline" }))} onChange={setMachine} />
						</div>
					)}
					<label class="device-creds">
						<input class="switch" type="checkbox" role="switch" checked={creds} disabled={busy !== null} onChange={(e) => setCreds(e.currentTarget.checked)} />
						<span>Also give the agent my default service credentials (GitHub, clouds and others)</span>
					</label>
					<div class="device-warn" role="note">
						<Icon.alert size={18} />
						<div>
							<p>Approve only a code shown in a terminal you started yourself, just now. Never one someone sent you.</p>
							<p>Whoever you approve gets an agent started as you, signed in to its model{creds ? ` and with your default service credentials${asked.github ? ` (on GitHub, through dine's app, only ${asked.github})` : ""}` : " and with none of your service credentials"}, and its first message.</p>
							<p>Folder, branch, repository and message are what that terminal says; nothing checked them.</p>
						</div>
					</div>
					{error !== null && (
						<p class="error-text" role="alert">
							{error}
						</p>
					)}
					<div class="call-actions">
						<Button class="btn-primary" icon={Icon.check} busy={busy === "approve"} disabled={busy !== null || left === 0} onClick={() => void decide(true)}>
							Approve
						</Button>
						<Button class="btn-quiet" icon={Icon.close} busy={busy === "deny"} disabled={busy !== null || left === 0} onClick={() => void decide(false)}>
							Deny
						</Button>
					</div>
				</section>
			)}
			{decided !== null && (
				<section class={`panel device-done${decided ? " ok" : ""}`} role="status">
					{decided ? <Icon.pass size={20} /> : <Icon.fail size={20} />}
					<p>{decided ? "Approved: go back to your terminal, it continues by itself." : "Denied."}</p>
				</section>
			)}
		</main>
	);
}
