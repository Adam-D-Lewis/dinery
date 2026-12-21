// The Users section of Settings: the people who may sign in through the
// proxy, and what each may do.

import { useEffect, useState } from "preact/hooks";
import { UserAvatar } from "./avatar-view";
import { ConfirmButton } from "./confirm";
import { Combobox } from "./combobox";
import { SettingsRow, SettingsRows } from "./settings-row";
import type { Dine } from "./dine";
import { useMe } from "./use-me";
import { Fold } from "./fold";
import { inPlainWords } from "./machine-error";
import type { Profile, ProfileChange, Role } from "./types";
import { Button, Icon, toast } from "./ui";

export const ROLES: [Role, string, string][] = [
	["owner", "Owner", "Everything, including who may sign in."],
	["member", "Member", "Starts agents; sees and controls only their own."],
	["viewer", "Viewer", "Read only."],
];
const ROLE_OPTIONS = ROLES.map(([value, label, detail]) => ({ value, label, detail }));

export function Users({ dine }: { dine: Dine }) {
	const online = [...dine.states.values()].find((s) => s.link === "online");
	const [profile, setProfile] = useState<Profile | null>(null);
	const me = useMe(dine, online?.machine);
	const [error, setError] = useState<string | null>(null);
	const [busy, setBusy] = useState(false);
	const [email, setEmail] = useState("");
	const [role, setRole] = useState<Role>("member");
	const machine = online?.machine.name ?? "the machine";

	useEffect(() => {
		if (!online) return;
		void dine.request(online.machine, { op: "profile_get" }).then((r) => (r.result === "profile" ? setProfile(r.profile) : setError(r.result === "error" ? r.message : "unexpected reply")), (e) => setError(String(e)));
	}, [online?.machine.id]);

	const change = async (c: ProfileChange, said: string) => {
		if (!online) return false;
		setBusy(true);
		try {
			const r = await dine.request(online.machine, { op: "profile_update", change: c });
			if (r.result !== "profile") throw new Error(r.result === "error" ? r.message : `unexpected reply ${r.result}`);
			setProfile(r.profile);
			setError(null);
			toast(said);
			return true;
		} catch (e) {
			setError(inPlainWords(e instanceof Error ? e.message : String(e), machine));
			return false;
		} finally {
			setBusy(false);
		}
	};

	const canEdit = me === null || me.role === "owner";
	const users = Object.entries(profile?.users ?? {}).sort(([a], [b]) => a.localeCompare(b));
	const owners = users.filter(([, r]) => r === "owner").length;

	return (
		<Fold title="People" icon={<Icon.users size={16} />} count={users.length}>
				{error && (
					<p class="error-text section-error" role="alert">
						{error}
					</p>
				)}
				{!profile && !error && <p class="hint">Reading the list from {machine}…</p>}
				{profile && users.length === 0 && (
					<div class="panel empty-panel">
						<Icon.users size={20} />
						<p class="hint">Nobody is listed yet. The owner lists the first person at the control plane: dine user add EMAIL --role owner.</p>
					</div>
				)}
				{users.length > 0 && (
					<SettingsRows label="People">
						{users.map(([who, r]) => {
							const name = profile?.identities?.[who]?.name;
							const you = me?.email === who;
							const lastOwner = r === "owner" && owners === 1;
							return (
								<SettingsRow
									key={who}
									mark={<UserAvatar dine={dine} email={who} name={name} size={32} />}
									title={name || who}
									badges={you && <span class="fold-count you">you</span>}
									actions={
										<>
											<Combobox class="srow-pick" label={`Role of ${who}`} value={r} options={ROLE_OPTIONS} disabled={busy || !canEdit || lastOwner} onChange={(v) => void change({ change: "set_user", email: who, role: v }, `${who} is now ${v}`)} />
											{/* Removing yourself would lock you out, and the last owner must stay: no button for either. */}
											{canEdit && !you && !lastOwner ? (
												<ConfirmButton class="btn-quiet" disabled={busy} label={`Remove ${who}`} confirm="Remove?" onConfirm={() => void change({ change: "remove_user", email: who }, `Removed ${who}`)} icon={Icon.trash}>
													Remove
												</ConfirmButton>
											) : (
												<span class="srow-slot" aria-hidden="true" />
											)}
										</>
									}
								>
									{name && <span class="row-sub user-email">{who}</span>}
									<span class="row-sub">{lastOwner ? "The only owner: make someone else an owner before changing this." : ROLES.find(([k]) => k === r)?.[2]}</span>
								</SettingsRow>
							);
						})}
					</SettingsRows>
				)}
				{canEdit && profile && (
					<form
						class="panel"
						onSubmit={async (e) => {
							e.preventDefault();
							if (await change({ change: "set_user", email: email.trim(), role }, `Added ${email.trim()}`)) setEmail("");
						}}
					>
						<h3 class="panel-title">
							<Icon.userPlus size={16} />
							Add a person
						</h3>
						<div class="field-pair">
							<div class="field">
								<label for="user-email">
									<Icon.mail size={14} />
									Google email
								</label>
								<input id="user-email" class="input" type="email" inputMode="email" autoCapitalize="off" spellcheck={false} value={email} onInput={(e) => setEmail(e.currentTarget.value)} placeholder="alice@example.com" />
							</div>
							<div class="field">
								<label for="user-role">
									<Icon.tag size={14} />
									Role
								</label>
								<Combobox id="user-role" label="Role" value={role} options={ROLE_OPTIONS} onChange={setRole} />
							</div>
						</div>
						<Button class="btn-primary" type="submit" disabled={busy || !email.trim()} icon={Icon.userPlus}>
							Add
						</Button>
						<p class="hint">They sign in with Google through the proxy; dine checks the address the proxy reports against this list.</p>
					</form>
				)}
				{!canEdit && <p class="hint">Only an owner can change this list.</p>}
			</Fold>
	);
}
