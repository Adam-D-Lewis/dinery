// "Add a device" (docs/pairing.md), the only place a new device is let in
// from: type the code it shows, or show a one-time QR code for its camera.
// Either way this screen then shows that device (its name, key and code)
// and lets it in only when approved here. The iPhone app opens its own link
// (dinery://); a browser opens this app's /pair page when this app is
// reached over iroh (through a website, a browser signs in there instead).

import { useEffect, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { userCode } from "./device-code";
import { pairLink, showCode } from "./pairing";
import { qr, qrSvgPath } from "./qr";
import { Segmented } from "./segmented";
import type { MachineInfo, PairingInfo } from "./types";
import { Button, Icon, toast } from "./ui";
import "./add-device.css";

type Kind = "app" | "web";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

export function AddDevice({ dine, machine, onClose, onAdded }: { dine: Dine; machine: MachineInfo; onClose: () => void; onAdded: () => void }) {
	const [typed, setTyped] = useState("");
	const [found, setFound] = useState<{ pairing: PairingInfo; scanned: boolean } | null>(null);
	const [invite, setInvite] = useState<{ token: string; until: number } | null>(null);
	const [error, setError] = useState<string | null>(null);
	const [busy, setBusy] = useState(false);
	const [kind, setKind] = useState<Kind>("app");
	const [now, setNow] = useState(Date.now());
	const web = !dine.gateway;

	const makeInvite = async () => {
		setInvite(null);
		try {
			const r = await dine.request(machine, { op: "pair_invite" });
			if (r.result === "error") throw new Error(r.message);
			if (r.result !== "pair_invited") throw new Error(`unexpected reply ${r.result}`);
			setInvite({ token: r.token, until: Date.now() + r.expires_secs * 1000 });
		} catch (e) {
			setError(message(e));
		}
	};
	useEffect(() => void makeInvite(), [machine.id]);
	useEffect(() => {
		const t = setInterval(() => setNow(Date.now()), 1000);
		return () => clearInterval(t);
	}, []);

	// The device that scans the QR code shows up here to approve.
	useEffect(() => {
		if (!invite || found) return;
		const t = setInterval(async () => {
			if (Date.now() > invite.until) return;
			const r = await dine.request(machine, { op: "pair_invite_status", token: invite.token }).catch(() => null);
			if (r?.result === "pair_invite_status" && r.pairing) setFound({ pairing: r.pairing, scanned: true });
		}, 2000);
		return () => clearInterval(t);
	}, [invite?.token, !!found]);

	const code = userCode(typed);
	const lookUp = async () => {
		if (!code) return;
		setBusy(true);
		setError(null);
		try {
			const r = await dine.request(machine, { op: "pair_lookup", code: code.replace("-", "") });
			if (r.result === "error") throw new Error(r.message);
			if (r.result !== "pairing") throw new Error(`unexpected reply ${r.result}`);
			setFound({ pairing: r.pairing, scanned: false });
		} catch (e) {
			setError(message(e));
		} finally {
			setBusy(false);
		}
	};
	const decide = async (approve: boolean) => {
		if (!found) return;
		setBusy(true);
		setError(null);
		try {
			const r = await dine.request(machine, { op: "pair_decide", code: found.pairing.user_code, approve, key: found.pairing.key });
			if (r.result === "error") throw new Error(r.message);
			toast(approve ? `${found.pairing.name} is signed in` : `Refused ${found.pairing.name}`);
			if (approve) onAdded();
			setFound(null);
			setTyped("");
			if (found.scanned) void makeInvite();
		} catch (e) {
			setError(message(e));
		} finally {
			setBusy(false);
		}
	};

	const left = invite ? Math.max(0, Math.round((invite.until - now) / 1000)) : 0;
	const link = invite ? pairLink(kind, dine.pairTo.origin, { token: invite.token, machine: machine.id }) : null;
	const modules = link ? qr(link) : null;
	const side = modules ? modules.length + 8 : 0;

	return (
		<div class="panel add-device">
			<div class="add-device-head">
				<Icon.monitor size={18} />
				<strong>Add a device</strong>
				<button class="icon-btn" aria-label="Close" onClick={onClose}>
					<Icon.close size={16} />
				</button>
			</div>
			{error && (
				<p class="error-text" role="alert">
					{error}
				</p>
			)}
			{found ? (
				<div class="add-device-found" data-user-code={found.pairing.user_code}>
					<p class="hint">{found.scanned ? "This device scanned the code. Check it shows the same code, then approve:" : "This device asks to sign in:"}</p>
					<strong>{found.pairing.name}</strong>
					<span class="signin-code mono">{showCode(found.pairing.user_code)}</span>
					<span class="hint mono">key {found.pairing.key.slice(0, 16)}…</span>
					<p class="hint">It will control every agent of your fleet. Approve only your own device, showing this code now.</p>
					<div class="panel-actions">
						<Button class="btn-quiet" disabled={busy} onClick={() => void decide(false)}>
							Refuse
						</Button>
						<Button disabled={busy} onClick={() => void decide(true)}>
							Approve
						</Button>
					</div>
				</div>
			) : (
				<>
					<form
						class="add-device-code"
						onSubmit={(e) => {
							e.preventDefault();
							void lookUp();
						}}
					>
						<label class="label" for="add-device-code">
							The code the new device shows
						</label>
						<div class="add-device-row">
							<input id="add-device-code" class="input mono" autocomplete="off" autocapitalize="characters" spellcheck={false} placeholder="BCDF-GHJK" value={typed} onInput={(e) => setTyped((e.target as HTMLInputElement).value)} />
							<Button disabled={busy || !code}>Look up</Button>
						</div>
					</form>
					<p class="hint">Or point the new device's camera at this code:</p>
					{web && <Segmented label="The new device opens it in" value={kind} onChange={setKind} options={[{ value: "app", label: "iPhone app" }, { value: "web", label: "Browser" }]} />}
					{modules && link && left > 0 && (
						<>
							<svg class="add-device-qr" viewBox={`-4 -4 ${side} ${side}`} role="img" aria-label="QR code to sign in a new device" data-link={link}>
								<rect x="-4" y="-4" width={side} height={side} fill="#fff" />
								<path d={qrSvgPath(modules)} fill="#000" />
							</svg>
							{kind === "web" && !dine.pairTo.phoneCanOpen && <p class="hint">A phone cannot open this machine's own address. On this machine run dine lan-app on, then reload this page.</p>}
							{kind === "web" && dine.pairTo.phoneCanOpen && dine.pairTo.origin.startsWith("http:") && <p class="hint">The phone must be on the same Wi-Fi or tailnet as this machine.</p>}
							<p class="hint">Works once, for {left >= 60 ? `${Math.ceil(left / 60)} min` : `${left} s`}. The device that scans it shows up here to approve.</p>
						</>
					)}
					{invite && left === 0 && (
						<div class="panel-actions">
							<Button onClick={() => void makeInvite()}>Show a new code</Button>
						</div>
					)}
				</>
			)}
		</div>
	);
}
