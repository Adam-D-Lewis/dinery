import { test } from "node:test";
import assert from "node:assert/strict";
import { chooseAccount, credMark, groupCreds, groupLabel, newAccountName, providerGroups, startAccess, pickedCreds } from "./cred-groups.ts";

const cred = (name: string, env: string) => ({ name, env, hosts: ["h"] });

test("accounts that set the same variable form one group, in a steady order", () => {
	const groups = groupCreds([cred("github", "GH_TOKEN"), cred("claude-work", "CLAUDE_CODE_OAUTH_TOKEN"), cred("claude", "CLAUDE_CODE_OAUTH_TOKEN"), cred("odd", "ODD_KEY")]);
	assert.deepEqual(
		groups.map((g) => [g.env, g.kind, g.accounts.map((a) => a.name)]),
		[
			["GH_TOKEN", "github", ["github"]],
			["CLAUDE_CODE_OAUTH_TOKEN", "claude", ["claude", "claude-work"]],
			["ODD_KEY", null, ["odd"]],
		],
	);
});

test("the default account is the one named like the kind, else the last used, else the first", () => {
	const [g] = groupCreds([cred("work", "CLAUDE_CODE_OAUTH_TOKEN"), cred("claude", "CLAUDE_CODE_OAUTH_TOKEN"), cred("home", "CLAUDE_CODE_OAUTH_TOKEN")]);
	assert.equal(chooseAccount(g, { last: "home" }), "home", "last used beats the preset name");
	assert.equal(chooseAccount(g, {}), "claude");
	const [h] = groupCreds([cred("work", "CLAUDE_CODE_OAUTH_TOKEN"), cred("home", "CLAUDE_CODE_OAUTH_TOKEN")]);
	assert.equal(chooseAccount(h, { last: "gone" }), "home", "a removed last-used account is ignored");
});

test("accounts switched off for this agent are never the default; all off means none", () => {
	const [g] = groupCreds([cred("claude", "CLAUDE_CODE_OAUTH_TOKEN"), cred("claude-work", "CLAUDE_CODE_OAUTH_TOKEN")]);
	assert.equal(chooseAccount(g, { off: new Set(["claude"]) }), "claude-work");
	assert.equal(chooseAccount(g, { off: new Set(["claude", "claude-work"]) }), null);
});

test("a name for another account of a kind is the first free one", () => {
	assert.equal(newAccountName("claude", ["claude"]), "claude-work");
	assert.equal(newAccountName("claude", ["claude", "claude-work"]), "claude-2");
	assert.equal(newAccountName("claude", ["claude", "claude-work", "claude-2"]), "claude-3");
});

test("a kind is named for people without the token wording", async () => {
	const { accountKind } = await import("./cred-groups.ts");
	assert.deepEqual(["claude", "github", "anthropic", "openai"].map(accountKind), ["Claude", "GitHub", "Anthropic", "OpenAI"]);
});

test("New agent's switches start from each credential's default; the agent's own sign-in is on and required", async () => {
	const { startAccess } = await import("./cred-groups.ts");
	const c = (name: string, env: string, on: boolean) => ({ name, env, hosts: ["h"], grant_by_default: on });
	const groups = groupCreds([
		c("claude", "CLAUDE_CODE_OAUTH_TOKEN", false),
		c("claude-work", "CLAUDE_CODE_OAUTH_TOKEN", false),
		c("github", "GH_TOKEN", true),
		c("github-work", "GH_TOKEN", false),
		c("grafana", "GRAFANA_CLOUD_API_KEY", false),
		c("openai", "OPENAI_API_KEY", true),
	]);
	const rows = startAccess(groups, { required: "CLAUDE_CODE_OAUTH_TOKEN", off: new Set(["openai"]), last: () => undefined });
	assert.deepEqual(rows, {
		// Off by default, but the agent cannot run without it.
		CLAUDE_CODE_OAUTH_TOKEN: { account: "claude", on: true, required: true },
		// On: the account that is on, never one left off.
		GH_TOKEN: { account: "github", on: true, required: false },
		// Off: the picker still shows the account a switch-on would give.
		GRAFANA_CLOUD_API_KEY: { account: "grafana", on: false, required: false },
		// On by default, but another agent's sign-in.
		OPENAI_API_KEY: { account: "openai", on: false, required: false },
	});
	// The last account used wins only among those that are on.
	assert.equal(startAccess(groups, { last: () => "github-work" }).GH_TOKEN.account, "github");
});

test("an edited schedule's switches start from its own list, and a machine that predates defaults keeps every credential on", async () => {
	const { startAccess } = await import("./cred-groups.ts");
	const groups = groupCreds([{ ...cred("grafana", "GRAFANA_CLOUD_API_KEY"), grant_by_default: false }, { ...cred("github", "GH_TOKEN"), grant_by_default: true }]);
	const kept = startAccess(groups, { keep: new Set(["grafana"]) });
	assert.deepEqual([kept.GRAFANA_CLOUD_API_KEY.on, kept.GH_TOKEN.on], [true, false]);
	const older = startAccess(groupCreds([cred("grafana", "GRAFANA_CLOUD_API_KEY")]), {});
	assert.equal(older.GRAFANA_CLOUD_API_KEY.on, true);
});

test("a credential wears the mark of the service it reaches: by its variable, else its name or hosts, else a key", () => {
	const mark = (name: string, env: string, hosts: string[] = []) => credMark({ name, env, hosts });
	assert.equal(mark("work", "GH_TOKEN"), "github");
	assert.equal(mark("x", "CLAUDE_CODE_OAUTH_TOKEN"), "claude");
	assert.equal(mark("x", "ANTHROPIC_API_KEY"), "anthropic");
	assert.equal(mark("claude-key", "TOKEN", ["api.anthropic.com"]), "claude");
	assert.equal(mark("x", "TOKEN", ["api.anthropic.com"]), "anthropic");
	assert.equal(mark("x", "OPENAI_API_KEY"), "openai");
	assert.equal(mark("grafana", "GRAFANA_TOKEN"), "grafana");
	assert.equal(mark("metrics", "TOKEN", ["grafana.example.com"]), "grafana");
	assert.equal(mark("gemini", "GEMINI_API_KEY", ["generativelanguage.googleapis.com"]), "gemini");
	assert.equal(mark("cloudflare", "CLOUDFLARE_API_TOKEN", ["api.cloudflare.com"]), "cloudflare");
	assert.equal(mark("dns", "TOKEN", ["api.cloudflare.com"]), "cloudflare");
	// A connected account wears its connector's mark, whatever its variable.
	assert.equal(credMark({ name: "cf", env: "X_TOKEN", hosts: [], connection: { provider: "cloudflare", label: "Cloudflare · API token" } }), "cloudflare");
	assert.equal(credMark({ name: "agy", env: "ANTIGRAVITY_OAUTH_TOKEN", hosts: [], connection: { provider: "antigravity", label: "Google Antigravity · alice@example.com · Antigravity" } }), "antigravity");
	assert.equal(mark("ci", "GITLAB_TOKEN", ["gitlab.example.com"]), "key");
});

test("connected accounts group under their provider's name, not their variable", () => {
	const conn = (name: string, account: string) => ({ name, env: "GOOGLE_WORKSPACE_CLI_TOKEN", hosts: ["gmail.googleapis.com"], connection: { label: `Google · ${account} · Gmail read-only` } });
	const [g] = groupCreds([conn("google-a", "alice@example.com"), conn("google-b", "bob@example.org")]);
	assert.equal(groupLabel(g), "Google");
	const imported = { name: "google", env: "GOOGLE_WORKSPACE_CLI_TOKEN", hosts: ["gmail.googleapis.com"] };
	assert.equal(groupLabel(groupCreds([imported])[0]), "Google");
	assert.equal(groupLabel(groupCreds([{ name: "x", env: "X_API_KEY", hosts: ["api.example.com"] }])[0]), "X_API_KEY");
	assert.equal(groupLabel(groupCreds([{ name: "github", env: "GH_TOKEN", hosts: ["api.github.com"] }])[0]), "GitHub");
});

test("the Credentials page groups by provider: agent sign-ins and keys by service, connections by their provider, the rest as custom", () => {
	const c = (name: string, env: string, more: object = {}) => ({ name, env, hosts: ["h"], ...more });
	const conn = (name: string, provider: string, label: string) => c(name, "X_TOKEN", { connection: { provider, label } });
	const groups = providerGroups([
		c("odd", "ODD_KEY"),
		conn("cb", "wiki", "Wiki · API token · Read-only"),
		c("gws", "GOOGLE_WORKSPACE_CLI_TOKEN", { hosts: ["gmail.googleapis.com"], oauth: { scopes: [] } }),
		conn("g1", "google", "Google · alice@example.com · Gmail read-only"),
		c("grafana", "GRAFANA_CLOUD_API_KEY"),
		c("github", "GH_TOKEN"),
		c("anthropic", "ANTHROPIC_API_KEY"),
		c("claude", "CLAUDE_CODE_OAUTH_TOKEN"),
		c("gemini", "GEMINI_API_KEY"),
	]);
	assert.deepEqual(
		groups.map((g) => [g.label, g.creds.map((x) => x.name)]),
		[
			["Claude", ["anthropic", "claude"]],
			["GitHub", ["github"]],
			["Google AI (Gemini)", ["gemini"]],
			["Grafana Cloud", ["grafana"]],
			["Google", ["g1", "gws"]],
			["Wiki", ["cb"]],
			["Custom", ["odd"]],
		],
	);
	// Each group wears its provider's mark: Claude's even when its first credential is an Anthropic key.
	assert.deepEqual(
		groups.map((g) => g.mark),
		["claude", "github", "gemini", "grafana", "google", "key", "key"],
	);
});

test("a switch the person set survives the list being worked out again, as after a machine change", async () => {
	const { startAccess } = await import("./cred-groups.ts");
	const groups = groupCreds([
		{ name: "claude", env: "CLAUDE_CODE_OAUTH_TOKEN", hosts: ["api.anthropic.com"], grant_by_default: true },
		{ name: "github", env: "GH_TOKEN", hosts: ["github.com"], grant_by_default: true },
		{ name: "wiki-a", env: "WIKI_TOKEN", hosts: ["wiki.example.com"], grant_by_default: false },
		{ name: "wiki-b", env: "WIKI_TOKEN", hosts: ["wiki.example.com"], grant_by_default: false },
	]);
	const edits = { WIKI_TOKEN: { on: true, account: "wiki-b" }, GH_TOKEN: { on: false } };
	const rows = startAccess(groups, { required: "CLAUDE_CODE_OAUTH_TOKEN", edits });
	assert.deepEqual(rows.WIKI_TOKEN, { account: "wiki-b", on: true, required: false });
	assert.equal(rows.GH_TOKEN.on, false);
	// The agent's own sign-in stays on, and an account that is gone falls back.
	const gone = startAccess(groups, { required: "CLAUDE_CODE_OAUTH_TOKEN", edits: { CLAUDE_CODE_OAUTH_TOKEN: { on: false }, WIKI_TOKEN: { on: true, account: "wiki-z" } } });
	assert.equal(gone.CLAUDE_CODE_OAUTH_TOKEN.on, true);
	assert.deepEqual(gone.WIKI_TOKEN, { account: "wiki-a", on: true, required: false });
});

test("a sign-in that is a connection is held on when it is the only one; with several, one starts on and none is held", () => {
	const ENV = "CODEX_CHATGPT_OAUTH_TOKEN";
	// A connection is off by default and a group of its own, keyed by its name.
	const chatgpt = (name: string) => ({ name, env: ENV, hosts: ["api.openai.com"], grant_by_default: false, connection: { label: `ChatGPT (Codex) · ${name}@example.com · Codex` } });
	const key = { name: "openai", env: "OPENAI_API_KEY", hosts: ["api.openai.com"], grant_by_default: true };
	const one = startAccess(groupCreds([chatgpt("alice"), key]), { required: ENV, last: () => undefined });
	assert.deepEqual(one[`${ENV}/alice`], { account: "alice", on: true, required: true });
	// Codex's other sign-in stays as its own default.
	assert.deepEqual(one.OPENAI_API_KEY, { account: "openai", on: true, required: false });
	// Several: the person picks which, so none is held; the last one used starts on, else the first by name.
	const two = groupCreds([chatgpt("bob"), chatgpt("alice"), key]);
	const first = startAccess(two, { required: ENV, last: () => undefined });
	assert.deepEqual(first[`${ENV}/alice`], { account: "alice", on: true, required: false });
	assert.deepEqual(first[`${ENV}/bob`], { account: "bob", on: false, required: false });
	const used = startAccess(two, { required: ENV, last: (env) => (env === ENV ? "bob" : undefined) });
	assert.deepEqual([used[`${ENV}/alice`].on, used[`${ENV}/bob`].on], [false, true]);
	// A bare start, where every credential starts off, still gets one.
	const bare = startAccess(two, { required: ENV, off: new Set(["alice", "bob", "openai"]) });
	assert.deepEqual([bare[`${ENV}/alice`].on, bare[`${ENV}/bob`].on, bare.OPENAI_API_KEY.on], [true, false, false]);
	// Switched off here, or an edited schedule's own list: nothing is switched back on.
	const off = startAccess(two, { required: ENV, edits: { [`${ENV}/alice`]: { on: false } } });
	assert.deepEqual([off[`${ENV}/alice`].on, off[`${ENV}/bob`].on], [false, false]);
	const kept = startAccess(two, { required: ENV, keep: new Set(["openai"]) });
	assert.deepEqual([kept[`${ENV}/alice`].on, kept[`${ENV}/bob`].on, kept.OPENAI_API_KEY.on], [false, false, true]);
	// The key as the sign-in, with no connection stored: held on as before.
	assert.deepEqual(startAccess(groupCreds([{ ...key, grant_by_default: false }]), { required: "OPENAI_API_KEY" }).OPENAI_API_KEY, { account: "openai", on: true, required: true });
});

test("clusters sit together under Kubernetes, with its mark", () => {
	const kube = (name: string) => ({ name, env: "KUBECONFIG", hosts: [], kube: { context: name, server: "https://k.example.com", auth: "token", namespaces: [], read_only: true } });
	assert.equal(credMark(kube("kube-prod")), "kubernetes");
	const groups = providerGroups([kube("kube-prod"), cred("github", "GH_TOKEN"), kube("kube-lab")]);
	const g = groups.find((x) => x.key === "kubernetes");
	assert.equal(g?.label, "Kubernetes");
	assert.deepEqual(g?.creds.map((c) => c.name), ["kube-lab", "kube-prod"]);
});

const sshKey = (name: string, label: string, hosts: string[]) => ({ name, env: "SSH_AUTH_SOCK", hosts: [], grant_by_default: false, ssh: { label, hosts } });

test("SSH keys sit together under SSH keys, with the key mark", () => {
	assert.equal(credMark(sshKey("lab-server", "Lab server", [])), "ssh");
	const g = providerGroups([sshKey("work", "Work", []), cred("github", "GH_TOKEN"), sshKey("lab-server", "Lab server", [])]).find((x) => x.key === "ssh");
	assert.equal(g?.label, "SSH keys");
	assert.deepEqual(g?.creds.map((c) => c.name), ["lab-server", "work"]);
});

test("each SSH key is a group of its own, named by its label: two keys never stand in for each other", () => {
	const groups = groupCreds([sshKey("work", "Work", ["git@git.example.org"]), sshKey("lab-server", "Lab server", ["lab.example.com"]), cred("github", "GH_TOKEN")]);
	const k = groups.filter((g) => g.accounts[0].env === "SSH_AUTH_SOCK");
	assert.deepEqual(k.map((g) => groupLabel(g)), ["SSH key Lab server", "SSH key Work"]);
	const rows = startAccess(groups, { keep: new Set(["work", "lab-server"]) });
	assert.deepEqual(k.map((g) => rows[g.env].on), [true, true]);
});

test("each cluster is a group of its own, so an agent can be given several", () => {
	const kube = (name: string, context: string) => ({ name, env: "KUBECONFIG", hosts: [], grant_by_default: false, kube: { context } });
	const groups = groupCreds([kube("kube-prod", "prod"), cred("github", "GH_TOKEN"), kube("kube-lab", "lab")]);
	const k = groups.filter((g) => g.accounts[0].env === "KUBECONFIG");
	assert.deepEqual(k.map((g) => g.accounts.map((a) => a.name)), [["kube-lab"], ["kube-prod"]]);
	assert.equal(new Set(groups.map((g) => g.env)).size, groups.length, "every group has its own key");
	assert.deepEqual(k.map((g) => groupLabel(g)), ["Kubernetes lab", "Kubernetes prod"]);
	const rows = startAccess(groups, { keep: new Set(["kube-prod", "kube-lab"]) });
	assert.deepEqual(k.map((g) => rows[g.env]), [
		{ account: "kube-lab", on: true, required: false },
		{ account: "kube-prod", on: true, required: false },
	]);
});

test("databases sit together under Databases, after clusters, with the Postgres mark", () => {
	const db = (name: string) => ({ name, env: "DATABASE_URL", hosts: [], db: { network: "wg-ops" } });
	assert.equal(credMark(db("warehouse")), "postgres");
	assert.equal(credMark({ name: "x", env: "DATABASE_URL", hosts: ["api.example.com"] }), "key");
	const kube = { name: "kube-lab", env: "KUBECONFIG", hosts: [], kube: { context: "lab" } };
	const groups = providerGroups([db("warehouse"), cred("odd", "ODD_KEY"), kube, db("billing")]);
	assert.deepEqual(groups.map((g) => g.label), ["Kubernetes", "Databases", "Custom"]);
	assert.deepEqual(groups.find((g) => g.key === "database")?.creds.map((c) => c.name), ["billing", "warehouse"]);
});

test("each database is a group of its own, and what is switched on is what the agent gets", () => {
	const db = (name: string) => ({ name, env: "DATABASE_URL", hosts: [], grant_by_default: false, db: { network: "wg-ops" } });
	const kube = { name: "kube-lab", env: "KUBECONFIG", hosts: [], grant_by_default: false, kube: { context: "lab" } };
	const gh = cred("github", "GH_TOKEN");
	const creds = [db("warehouse"), db("billing"), kube, gh];
	const groups = groupCreds(creds);
	const d = groups.filter((g) => g.accounts[0].env === "DATABASE_URL");
	assert.deepEqual(d.map((g) => g.accounts.map((a) => a.name)), [["billing"], ["warehouse"]]);
	assert.deepEqual(d.map((g) => groupLabel(g)), ["Postgres billing", "Postgres warehouse"]);
	const rows = startAccess(groups, { keep: new Set(["warehouse", "billing", "kube-lab", "github"]) });
	assert.deepEqual(pickedCreds(creds, rows).map((c) => c.name).sort(), ["billing", "github", "kube-lab", "warehouse"]);
	const off = { ...rows, [groups.find((g) => g.accounts[0].name === "billing")!.env]: { account: "billing", on: false, required: false } };
	assert.deepEqual(pickedCreds(creds, off).map((c) => c.name).sort(), ["github", "kube-lab", "warehouse"]);
});

test("cloud accounts sit under their provider with its mark, each named by its account", () => {
	const aws = (name: string, account: string) => ({ name, env: "AWS_ACCESS_KEY_ID", hosts: [], cloud: { provider: "aws" as const, access_key_id: "AKIAEXAMPLEEXAMPLE", role_arn: `arn:aws:iam::${account}:role/agents`, services: [], regions: [] } });
	const gcp = { name: "gcp-demo-project", env: "GOOGLE_CLOUD_PROJECT", hosts: [], cloud: { provider: "gcp" as const, project_id: "demo-project", client_email: "agents@demo-project.iam.gserviceaccount.com", scopes: [] } };
	const azure = { name: "azure-00000000", env: "AZURE_CLIENT_ID", hosts: [], cloud: { provider: "azure" as const, tenant_id: "00000000-0000-0000-0000-000000000001", client_id: "00000000-0000-0000-0000-000000000002", subscription_id: "00000000-0000-0000-0000-000000000003", resources: [] } };
	assert.deepEqual([credMark(aws("aws-a", "123456789012")), credMark(gcp), credMark(azure)], ["aws", "gcp", "azure"]);
	// A plain token in a cloud's variable is not a cloud account.
	assert.equal(credMark(cred("mine", "AWS_ACCESS_KEY_ID")), "key");
	const groups = providerGroups([azure, aws("aws-b", "210987654321"), cred("github", "GH_TOKEN"), gcp, aws("aws-a", "123456789012")]);
	assert.deepEqual(
		groups.map((g) => [g.key, g.label, g.creds.map((c) => c.name)]),
		[
			["github", "GitHub", ["github"]],
			["aws", "AWS", ["aws-a", "aws-b"]],
			["gcp", "Google Cloud", ["gcp-demo-project"]],
			["azure", "Azure", ["azure-00000000"]],
		],
	);
	const access = groupCreds([aws("aws-a", "123456789012"), aws("aws-b", "210987654321"), gcp, azure]);
	assert.deepEqual(access.map((g) => groupLabel(g)), ["AWS aws-a", "AWS aws-b", "Azure azure-00000000", "Google Cloud gcp-demo-project"]);
});

test("each cloud account and each connection is a switch of its own, so an agent can be given several of one kind", () => {
	const aws = (name: string, account: string) => ({ name, env: "AWS_ACCESS_KEY_ID", hosts: [], cloud: { provider: "aws" as const, access_key_id: "AKIAEXAMPLEEXAMPLE", role_arn: `arn:aws:iam::${account}:role/agents`, services: [], regions: [] } });
	const gmail = (name: string, account: string) => ({ name, env: "GOOGLE_WORKSPACE_CLI_TOKEN", hosts: ["gmail.googleapis.com"], connection: { label: `Google · ${account} · Gmail read-only` } });
	const creds = [aws("aws-a", "111111111111"), aws("aws-b", "222222222222"), gmail("google-a", "alice@example.com"), gmail("google-b", "bob@example.org"), cred("github", "GH_TOKEN")];
	const groups = groupCreds(creds);
	assert.equal(groups.length, creds.length);
	assert.deepEqual(groups.filter((g) => g.accounts[0].cloud).map((g) => groupLabel(g)), ["AWS aws-a", "AWS aws-b"]);
	const rows = startAccess(groups, { keep: new Set(["aws-a", "aws-b", "google-a", "google-b"]) });
	assert.deepEqual(pickedCreds(creds, rows).map((c) => c.name).sort(), ["aws-a", "aws-b", "google-a", "google-b"]);
});

test("of several credentials given of one kind, the first by name is the one used when none is named; a lone one is not marked", async () => {
	const { firstOfKind } = await import("./cred-groups.ts");
	const aws = (name: string) => ({ name, env: "AWS_ACCESS_KEY_ID", hosts: [], cloud: { provider: "aws" as const, access_key_id: "AKIAEXAMPLEEXAMPLE", services: [], regions: [] } });
	const gmail = (name: string) => ({ name, env: "GOOGLE_WORKSPACE_CLI_TOKEN", hosts: [], connection: { label: "Google" } });
	const first = firstOfKind([aws("aws-b"), gmail("google-z"), aws("aws-a"), gmail("google-c"), cred("github", "GH_TOKEN")]);
	assert.deepEqual([...first].sort(), ["aws-a", "google-c"]);
});

test("a connection's switch is called by the name its person gave it, else its provider", () => {
	const conn = (named?: string) => ({ name: "google-a", env: "GOOGLE_WORKSPACE_CLI_TOKEN", hosts: [], connection: { label: "Google · alice@example.com · Gmail read-only", named } });
	assert.equal(groupLabel(groupCreds([conn("Work mail")])[0]), "Work mail");
	assert.equal(groupLabel(groupCreds([conn()])[0]), "Google");
});

test("a provider connected in Connectors shares one group with the same provider's own tokens", () => {
	const app = { name: "github-acme-app", env: "GH_TOKEN", hosts: ["github.com"], connection: { provider: "github", account: "acme", label: "GitHub · acme", access: "", scopes: [], capabilities: [], needs_reconnect: false } };
	const groups = providerGroups([cred("github", "GH_TOKEN"), app]);
	assert.deepEqual(
		groups.map((g) => [g.label, g.creds.map((c) => c.name)]),
		[["GitHub", ["github", "github-acme-app"]]],
	);
});
