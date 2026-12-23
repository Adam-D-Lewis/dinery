// New agent's and a schedule's GitHub field: which repositories and how much,
// for an agent that gets a GitHub App connection.

import { Disclosure } from "./disclosure";
import { githubGiven, githubOffers, githubProblem, githubReach, setPermission, type GithubConn, type GithubForm } from "./github-access";
import { Segmented } from "./segmented";
import { ToggleRow } from "./settings-row";
import type { GithubLevel } from "./types";
import { Icon } from "./ui";

const WORDS: Record<GithubLevel | "none", string> = { none: "None", read: "Read", write: "Write" };

export function GithubAccessField({ form, onChange, conns, urls }: { form: GithubForm; onChange: (f: GithubForm) => void; conns: GithubConn[]; urls: string[] }) {
	const reach = githubReach(form, conns, urls);
	const given = githubGiven(form, conns, urls);
	const problem = githubProblem(form, given);
	const offers = githubOffers(given);
	return (
		<Disclosure section="github" title="GitHub access" icon={<Icon.key size={14} />} summary={{ text: problem ?? reach.text, attention: problem }}>
			<div class="field">
				<span class="label">What it may do</span>
				<Segmented
					label="What it may do on GitHub"
					value={form.level}
					onChange={(level) => onChange({ ...form, level })}
					options={[
						{ value: "full", label: "Full" },
						{ value: "read", label: "Read-only" },
						{ value: "custom", label: "Custom" },
					]}
				/>
				{form.level === "custom" &&
					offers.map((p) => (
						<div class="field" key={p.id}>
							<span class="label">{p.name}</span>
							<Segmented label={p.name} value={form.custom[p.id] ?? "none"} onChange={(l) => onChange(setPermission(form, p.id, l))} options={(["none", ...p.levels] as const).map((l) => ({ value: l, label: WORDS[l] }))} />
						</div>
					))}
				{!offers.some((p) => p.id === "workflows") && <small class="hint">Workflow files cannot change: this connection does not allow it.</small>}
				<ul class="toggles">
					{!form.allRepos &&
						form.repos.map((r) => (
							<li key={r}>
								<ToggleRow title={r} detail="Besides the ones this agent starts on." checked onChange={() => onChange({ ...form, repos: form.repos.filter((x) => x !== r) })} />
							</li>
						))}
					<li>
						<ToggleRow title="Every repository" detail="All the connection reaches, not only the ones this agent starts on." checked={form.allRepos} onChange={(e) => onChange({ ...form, allRepos: e.currentTarget.checked })} />
					</li>
				</ul>
				<small class="hint">{problem ?? `${reach.text}.`}</small>
			</div>
		</Disclosure>
	);
}
