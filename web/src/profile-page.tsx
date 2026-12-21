// Profile: the signed-in person. Their picture, email and role, the GitHub
// account their picture comes from, the devices signed in to the fleet,
// signing out, and what only this device keeps (theme, time zone,
// notifications). How agents and machines are set up is in Settings.

import { useEffect, useRef, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { useMe } from "./use-me";
import type { DeviceInfo, LastUsed, Profile } from "./types";
import { byLastUse, deviceKind, lastUsedLine, lastUsedParts, type DeviceKind } from "./devices-view";
import { Face, useAvatar } from "./avatar-view";
import { forgetAvatar } from "./avatar";
import { ROLES } from "./app-settings";
import { ConfirmButton } from "./confirm";
import { Fold } from "./fold";
import { GitHubMark } from "./logos/marks";
import { inPlainWords } from "./machine-error";
import { ownerZone } from "./schedules-view";
import { ThemePicker } from "./theme-view";
import { Link } from "./link";
import { Button, Icon, toast, useMedia } from "./ui";
import { SettingsRow, SettingsRows } from "./settings-row";
import { AddDevice } from "./add-device";

export function ProfilePage({ dine }: { dine: Dine }) {
	const online = [...dine.states.values()].find((s) => s.link === "online");
	const avatar = useAvatar(dine);
	const me = useMe(dine, online?.machine);
	const [profile, setProfile] = useState<Profile | null>(null);
	const [devices, setDevices] = useState<DeviceInfo[] | null>(null);
	/** Whether this person sees when devices were used (an owner's right). */
	const [usedShown, setUsedShown] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const [busy, setBusy] = useState(false);
	const [adding, setAdding] = useState(false);
	const fail = (e: unknown) => setError(inPlainWords(e instanceof Error ? e.message : String(e), online?.machine.name ?? "the machine"));
	useEffect(() => {
		if (!online) return;
		const m = online.machine;
		void dine.request(m, { op: "profile_get" }).then((r) => r.result === "profile" && setProfile(r.profile), fail);
		refreshDevices();
	}, [online?.machine.id]);
	/** The devices from the control plane, with when each was last used; from a control plane too old to say, the fleet's list. */
	function refreshDevices() {
		if (!online) return;
		const m = online.machine;
		void dine
			.request(m, { op: "devices" })
			.then(async (r) => {
				if (r.result === "devices") {
					setUsedShown(r.last_used_shown);
					return setDevices([...r.devices].sort(byLastUse));
				}
				const f = await dine.request(m, { op: "fleet" });
				if (f.result === "fleet") setDevices(f.clients);
			})
			.catch(fail);
	}
	const machineName = (id: string) => dine.states.get(id)?.machine.name ?? null;

	const own = me?.email ? profile?.identities?.[me.email] : undefined;
	/** A name when one is known; else the email (or this device) is the heading. */
	const named = own?.name || avatar?.login || null;
	const heading = named ?? me?.email ?? (dine.signIn ? dine.signIn.deviceName : "You");
	const line = named ? me?.email : me?.email ? null : dine.signIn ? "This device, signed in with its key" : "Signed in through this network";
	const role = ROLES.find(([r]) => r === me?.role);
	const thisDevice = dine.signIn?.deviceKey ?? null;
	/** Removing a device is an owner's right; a device itself is one. */
	const maySignOut = me?.role === "owner";
	/** A phone: a row's Sign out is its icon alone, on the row's right, so the row keeps one height. */
	const phone = useMedia("(max-width: 719px)");

	const revoke = async (id: string, label: string) => {
		if (!online) return;
		setBusy(true);
		try {
			const r = await dine.request(online.machine, { op: "revoke", id });
			if (r.result === "error") throw new Error(r.message);
			setDevices((d) => d?.filter((x) => x.id !== id) ?? null);
			toast(`Signed out ${label}`);
		} catch (e) {
			fail(e);
		} finally {
			setBusy(false);
		}
	};
	const signOut = async () => {
		if (!online) return;
		setBusy(true);
		try {
			await dine.signOut(online.machine);
		} catch (e) {
			fail(e);
			setBusy(false);
		}
	};

	return (
		<main class="content settings-page profile-page">
			<div class="page-head">
				<h1 class="head-with-icon">
					<Icon.person size={24} />
					Profile
				</h1>
				<p class="sub">You, and what this device keeps. How agents and machines are set up is in Settings.</p>
			</div>
			{!online && (
				<p class="settings-note" role="status">
					<Icon.unplugged size={18} />
					<span>No machine is online. Your account shows here once one answers.</span>
				</p>
			)}
			{error && (
				<p class="error-text section-error" role="alert">
					{error}
				</p>
			)}
			<div class="panel id-card">
				<div class="id-head">
					<Face class="id-avatar" image={avatar?.image ?? null} email={me?.email ?? heading} name={named} size={44} />
					<span class="id-who">
						<strong>{heading}</strong>
						{line && <span>{line}</span>}
					</span>
				</div>
				{role && (
					<p class="hint head-with-icon">
						<Icon.users size={14} />
						<span>
							<strong>{role[1]}</strong>: {role[2]}
						</span>
					</p>
				)}
			</div>

			{me?.email && profile && <GitHubPicture dine={dine} email={me.email} profile={profile} onProfile={setProfile} fallback={avatar?.login ?? null} fromSignIn={avatar?.source === "sign_in"} />}

			<Fold title="Devices" icon={<Icon.monitor size={16} />} count={devices?.length}>
				{devices === null ? (
					<span class="skeleton" style="height: 64px" />
				) : devices.length === 0 ? (
					<div class="panel empty-panel">
						<Icon.monitor size={20} />
						<p class="hint">No devices signed in with a key yet.</p>
					</div>
				) : (
					<div class="devices-list">
						<SettingsRows label="Devices">
							{devices.map((d) => {
								const here = d.id === thisDevice;
								return (
									<SettingsRow
										key={d.id}
										mark={
											<span class="cred-icon">
												<DeviceIcon device={d} />
											</span>
										}
										title={d.name}
										badges={here && <span class="fold-count you">This device</span>}
										actions={
											maySignOut &&
											(here ? (
												<span class="srow-slot" aria-hidden="true" />
											) : (
												<ConfirmButton class="btn-quiet" disabled={busy} label={`Sign out ${d.name}`} title={phone ? `Sign out ${d.name}` : undefined} confirm="Sign out?" onConfirm={() => void revoke(d.id, d.name)} icon={Icon.logout}>
													{phone ? undefined : "Sign out"}
												</ConfirmButton>
											))
										}
									>
										{usedShown && <UsedLine used={d.last_used} machineName={machineName} />}
										<span class="row-sub mono">{`${d.id.slice(0, 12)}…`}</span>
									</SettingsRow>
								);
							})}
						</SettingsRows>
					</div>
				)}
				{maySignOut && online && (adding ? <AddDevice dine={dine} machine={(dine.fleetMachine() ?? online).machine} onClose={() => setAdding(false)} onAdded={refreshDevices} /> : <div class="panel-actions"><Button onClick={() => setAdding(true)}>Add a device</Button></div>)}
				<p class="hint">{maySignOut ? "Signing out a device also signs out the devices it added. A device signed out must be added again to come back." : "Only an owner can add devices or sign them out."}</p>
			</Fold>

			<Fold title="Preferences" icon={<Icon.sliders size={16} />}>
				<div class="panel">
					<span class="label head-with-icon">
						<Icon.palette size={14} />
						Theme
					</span>
					<ThemePicker />
					<p class="hint">
						Only this phone or computer. System follows its light or dark setting. Terminal fonts and sizes are in <Link to={{ name: "config", section: "appearance" }}>Appearance</Link>.
					</p>
					<p class="hint head-with-icon">
						<Icon.clock size={14} />
						<span>
							Time zone: <strong>{ownerZone()}</strong>, from this device. Schedules show their times in it.
						</span>
					</p>
					<p class="hint head-with-icon">
						<Icon.bell size={14} />
						<span>
							Notifications are set in <Link to={{ name: "config", section: "notifications" }}>Notifications</Link>.
						</span>
					</p>
				</div>
			</Fold>

			<div class="panel">
				{dine.signIn ? (
					<>
						<p class="hint">This device forgets its key and every machine stops answering it. Add it again on a machine to come back.</p>
						<div class="panel-actions">
							<ConfirmButton disabled={busy || !online} label="Sign out of this device" confirm="Sign out of this device?" onConfirm={() => void signOut()} icon={Icon.logout}>
								Sign out
							</ConfirmButton>
						</div>
					</>
				) : (
					<p class="hint">You are signed in by the sign-in page in front of dine. Sign out there.</p>
				)}
			</div>
		</main>
	);
}

const KIND_ICON: Record<DeviceKind, typeof Icon.monitor> = {
	phone: Icon.smartphone,
	browser: Icon.globe,
	terminal: Icon.terminal,
	gateway: Icon.server,
	desktop: Icon.monitor,
};

/** A smartphone for the iPhone app, a globe for a browser, a terminal for the CLI, a server for a LAN gateway. */
function DeviceIcon({ device }: { device: DeviceInfo }) {
	const Kind = KIND_ICON[deviceKind(device)];
	return <Kind size={18} />;
}

/** How long a touch is held before it counts as a long press. */
const LONG_PRESS_MS = 500;

/**
 * "Last used 3 min ago on studio, through the relay", or "Never used". The exact time shows on hover (its title) and,
 * on a touch screen, in place of the line after a long press, until the next one.
 */
function UsedLine({ used, machineName }: { used: LastUsed | undefined; machineName: (id: string) => string | null }) {
	const [exact, setExact] = useState(false);
	const held = useRef<number | undefined>(undefined);
	if (!used) return <span class="row-sub">{lastUsedLine(undefined, machineName)}</span>;
	const at = new Date(used.at_ms);
	const full = at.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
	const letGo = () => window.clearTimeout(held.current);
	return (
		<time
			class="row-sub"
			dateTime={at.toISOString()}
			title={full}
			onPointerDown={(e) => {
				if (e.pointerType === "touch") held.current = window.setTimeout(() => setExact((x) => !x), LONG_PRESS_MS);
			}}
			onPointerUp={letGo}
			onPointerCancel={letGo}
			onPointerLeave={letGo}
			onContextMenu={(e) => e.preventDefault()}
		>
			{exact ? `Last used ${full}` : <Parts {...lastUsedParts(used, machineName)} />}
		</time>
	);
}

/** A last use's words, the machine's name kept whole (never broken at its hyphen). */
function Parts({ when, before, on, after }: { when: string; before: string; on: string | null; after: string }) {
	return (
		<>
			{when}
			{before}
			{on && <span class="used-on">{on}</span>}
			{after}
		</>
	);
}

/** The GitHub account the person's picture comes from: theirs to pick, or found automatically. */
function GitHubPicture({ dine, email, profile, onProfile, fallback, fromSignIn }: { dine: Dine; email: string; profile: Profile; onProfile: (p: Profile) => void; fallback: string | null; fromSignIn: boolean }) {
	const chosen = profile.github?.[email] ?? "";
	const [login, setLogin] = useState(chosen);
	const [busy, setBusy] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const online = [...dine.states.values()].find((s) => s.link === "online");
	const save = async (value: string | null) => {
		if (!online) return;
		setBusy(true);
		setError(null);
		try {
			const r = await dine.request(online.machine, { op: "profile_update", change: { change: "set_github", user: email, login: value } });
			if (r.result !== "profile") throw new Error(r.result === "error" ? r.message : `unexpected reply ${r.result}`);
			onProfile(r.profile);
			setLogin(value ?? "");
			forgetAvatar();
			toast(value ? `Your picture now comes from ${value}` : "Your picture comes from the account found automatically");
		} catch (e) {
			setError(inPlainWords(e instanceof Error ? e.message : String(e), online.machine.name));
		} finally {
			setBusy(false);
		}
	};
	return (
		<form
			class="panel"
			onSubmit={(e) => {
				e.preventDefault();
				void save(login.trim() || null);
			}}
		>
			<div class="field">
				<label for="github-login">
					<GitHubMark size={14} />
					GitHub account for your picture
				</label>
				<input id="github-login" class="input" autoCapitalize="off" autoComplete="off" spellcheck={false} value={login} onInput={(e) => setLogin(e.currentTarget.value)} placeholder={fallback ?? "alice"} />
			</div>
			{error && (
				<p class="error-text section-error" role="alert">
					{error}
				</p>
			)}
			<div class="panel-actions">
				<p class="hint">
					{fromSignIn ? (
						"Showing the picture from your sign-in. This account is used when the sign-in gives none."
					) : chosen ? (
						<>
							Showing the picture of <a href={`https://github.com/${encodeURIComponent(chosen)}`} target="_blank" rel="noopener noreferrer">{chosen}</a>.
						</>
					) : fallback ? (
						<>
							Showing <a href={`https://github.com/${encodeURIComponent(fallback)}`} target="_blank" rel="noopener noreferrer">{fallback}</a>, found from your GitHub credential or git email.
						</>
					) : (
						"No picture from your sign-in or GitHub, so your initials show. Enter your GitHub username to show its picture."
					)}
				</p>
				{chosen && (
					<Button type="button" disabled={busy} onClick={() => void save(null)} icon={Icon.refresh}>
						Use automatic
					</Button>
				)}
				<Button class="btn-primary" type="submit" disabled={busy || login.trim() === chosen} icon={Icon.save}>
					Save
				</Button>
			</div>
		</form>
	);
}

