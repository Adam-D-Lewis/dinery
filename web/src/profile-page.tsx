// Profile: the signed-in person. Their picture, email and role, the GitHub
// account their picture comes from, the devices signed in to the fleet,
// signing out, and what only this device keeps (theme, time zone,
// notifications). How agents and machines are set up is in Settings.

import { useEffect, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { useMe } from "./use-me";
import type { Profile } from "./types";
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
import { Button, Icon, toast } from "./ui";
import { AddDevice } from "./add-device";

export function ProfilePage({ dine }: { dine: Dine }) {
	const online = [...dine.states.values()].find((s) => s.link === "online");
	const avatar = useAvatar(dine);
	const me = useMe(dine, online?.machine);
	const [profile, setProfile] = useState<Profile | null>(null);
	const [devices, setDevices] = useState<{ id: string; name: string }[] | null>(null);
	const [error, setError] = useState<string | null>(null);
	const [busy, setBusy] = useState(false);
	const [adding, setAdding] = useState(false);
	const fail = (e: unknown) => setError(inPlainWords(e instanceof Error ? e.message : String(e), online?.machine.name ?? "the machine"));
	useEffect(() => {
		if (!online) return;
		const m = online.machine;
		void dine.request(m, { op: "profile_get" }).then((r) => r.result === "profile" && setProfile(r.profile), fail);
		void dine.request(m, { op: "fleet" }).then((r) => r.result === "fleet" && setDevices(r.clients), fail);
	}, [online?.machine.id]);
	const refreshDevices = () => {
		if (online) void dine.request(online.machine, { op: "fleet" }).then((r) => r.result === "fleet" && setDevices(r.clients), fail);
	};

	const own = me?.email ? profile?.identities?.[me.email] : undefined;
	/** A name when one is known; else the email (or this device) is the heading. */
	const named = own?.name || avatar?.login || null;
	const heading = named ?? me?.email ?? (dine.signIn ? dine.signIn.deviceName : "You");
	const line = named ? me?.email : me?.email ? null : dine.signIn ? "This device, signed in with its key" : "Signed in through this network";
	const role = ROLES.find(([r]) => r === me?.role);
	const thisDevice = dine.signIn?.deviceKey ?? null;
	/** Removing a device is an owner's right; a device itself is one. */
	const maySignOut = me?.role === "owner";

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
					<ul class="rows">
						{devices.map((d) => (
							<li class="row" key={d.id}>
								<div class="file-row">
									<span class="row-lead">
										<span class="row-icon">
											<Icon.monitor size={18} />
										</span>
										<span class="row-main">
											<span class="row-title">{d.name}</span>
											<span class="row-sub mono">{d.id === thisDevice ? "This device" : `${d.id.slice(0, 12)}…`}</span>
										</span>
									</span>
									{maySignOut && d.id !== thisDevice && (
										<ConfirmButton class="btn-quiet" disabled={busy} label={`Sign out ${d.name}`} confirm="Sign out?" onConfirm={() => void revoke(d.id, d.name)} icon={Icon.trash}>
											Sign out
										</ConfirmButton>
									)}
								</div>
							</li>
						))}
					</ul>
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

