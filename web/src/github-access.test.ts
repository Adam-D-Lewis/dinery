import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { GITHUB_FORM, GITHUB_PERMISSIONS, githubAsk, githubConns, githubForm, githubGiven, githubLeft, githubOffers, githubProblem, githubReach, githubRepos, isGithubPart, partTitle, setPermission, type GithubConn } from "./github-access.ts";
import type { GithubAsk, GithubLevel } from "./types.ts";

const all: Record<string, GithubLevel> = { contents: "write", pull_requests: "write", issues: "write", actions: "read", checks: "read" };
const conn = (account: string, more: Partial<GithubConn["reach"]> = {}): GithubConn => ({ id: `github-${account}-app`, account, reach: { permissions: all, ...more } });
const web = ["https://github.com/Acme/web"];

test("the permissions are the ones the machine knows", () => {
	const rust = readFileSync(new URL("../../crates/dine-proto/src/github_access.rs", import.meta.url), "utf8").replace("id: WORKFLOWS,", 'id: "workflows",');
	const theirs = [...rust.matchAll(/id: "(\w+)",\s*name: "([^"]+)",\s*least: Level::(\w+),\s*most: Level::(\w+)/g)].map(([, id, name, least, most]) => ({
		id,
		name,
		levels: ["read", "write"].filter((l) => (l === "read" ? least === "Read" : most === "Write")),
	}));
	assert.equal(theirs.length, 6);
	assert.deepEqual(GITHUB_PERMISSIONS, theirs);
});

test("nothing is asked for unless something other than the machine's rule is chosen", () => {
	const c = [conn("acme")];
	assert.equal(githubAsk(GITHUB_FORM, c), undefined);
	assert.equal(githubAsk({ ...GITHUB_FORM, level: "read" }, []), undefined);
	assert.deepEqual(githubAsk({ ...GITHUB_FORM, level: "read" }, c), { access: { level: "read" } });
	assert.deepEqual(githubAsk({ ...GITHUB_FORM, allRepos: true }, c), { access: { level: "full" }, all_repos: true });
	const custom = setPermission(setPermission({ ...GITHUB_FORM, level: "custom" }, "contents", "write"), "issues", "none");
	assert.deepEqual(githubAsk(custom, c), { access: { level: "custom", permissions: { contents: "write", pull_requests: "read" } } });
});

test("what a schedule saved shows as it is, and is saved again unchanged", () => {
	const c = [conn("acme")];
	assert.equal(githubForm(null), GITHUB_FORM);
	for (const a of [
		{ access: { level: "read" } },
		{ access: { level: "full" }, all_repos: true },
		{ access: { level: "full" }, repos: ["acme/lib"] },
		{ access: { level: "custom", permissions: { contents: "write" } }, repos: ["acme/lib"] },
	] as GithubAsk[])
		assert.deepEqual(githubAsk(githubForm(a), c), a);
	const lib = githubForm({ access: { level: "read" }, repos: ["acme/lib"] });
	assert.equal(githubReach(lib, c, web).text, "Read-only to Acme/web, acme/lib");
	// Its own repositories are someone else's: the one named is enough.
	assert.deepEqual(githubLeft(lib, c, ["https://github.com/stranger/tool"]), []);
	assert.equal(githubReach(lib, c, []).wide, false);
});

test("custom offers and asks for the same, whatever other connections are on", () => {
	const ci = conn("acme", { permissions: { ...all, workflows: "write" } });
	const f = setPermission({ ...GITHUB_FORM, level: "custom" }, "workflows", "write");
	const theirs = ["https://github.com/stranger/tool"];
	// bob's reaches none of these repositories, so its limits do not count; with one of his own, they do.
	for (const [urls, given] of [
		[web, ["acme"]],
		[[...web, "https://github.com/bob/tool"], ["acme", "bob"]],
		[theirs, ["acme", "bob"]],
	] as const) {
		const g = githubGiven(f, [ci, conn("bob")], [...urls]);
		assert.deepEqual(g.map((c) => c.account), given);
		const asked = githubAsk(f, g)!.access as { permissions: Record<string, GithubLevel> };
		assert.equal("workflows" in asked.permissions, githubOffers(g).some((p) => p.id === "workflows"));
	}
});

test("custom offers and asks only what the connection may do", () => {
	assert.deepEqual(githubOffers([conn("acme")]).map((p) => p.id), ["contents", "pull_requests", "issues", "actions", "checks"]);
	assert.ok(githubOffers([conn("acme", { permissions: { ...all, workflows: "write" } })]).some((p) => p.id === "workflows"));
	const reading = conn("alice", { permissions: { contents: "read" } });
	assert.deepEqual(githubOffers([conn("acme"), reading]), [{ id: "contents", name: "Code", levels: ["read"] }]);
	const f = { ...GITHUB_FORM, level: "custom" as const, custom: { contents: "write" as const, issues: "read" as const } };
	assert.deepEqual(githubAsk(f, [conn("acme")])?.access, { level: "custom", permissions: { contents: "write", issues: "read" } });
	assert.match(githubProblem(f, [reading])!, /at least one/);
	assert.equal(githubProblem(f, []), null);
	assert.equal(githubProblem({ ...f, level: "full" }, [reading]), null);
});

test("the line says which repositories, and when it is all of them", () => {
	assert.deepEqual(githubRepos(["https://github.com/acme/web.git", "https://github.com/acme/api/", "https://gitlab.com/a/b", "https://github.com.evil.example/a/b"]), ["acme/web", "acme/api"]);
	assert.deepEqual(githubRepos(["https://GitHub.com/acme/a", "https://www.github.com/acme/b", "https://github.com:443/acme/c", "https://github.com//acme/d.git/", "https://github.com/acme/e/pulls", "http://github.com/acme/f", "nonsense"]), ["acme/a", "acme/b", "acme/c", "acme/d"]);
	assert.deepEqual(githubReach({ ...GITHUB_FORM, level: "read" }, [conn("acme")], web), { text: "Read-only to Acme/web", wide: false });
	assert.deepEqual(githubReach({ ...GITHUB_FORM, allRepos: true }, [conn("acme")], web), { text: "Full access to every repository of acme the app is installed on", wide: true });
	assert.equal(githubReach(GITHUB_FORM, [conn("acme")], []).wide, true);
	assert.equal(githubReach(GITHUB_FORM, [conn("acme", { permissions: { contents: "read" } })], web).text, "Read-only to Acme/web");
});

test("a connection that reaches none of the agent's repositories is left out, and said", () => {
	const theirs = ["https://github.com/stranger/tool"];
	assert.deepEqual(githubLeft(GITHUB_FORM, [conn("acme"), conn("alice")], web).map((c) => c.account), ["alice"]);
	assert.equal(githubReach(GITHUB_FORM, [conn("acme"), conn("alice")], web).text, "Full access to Acme/web");
	assert.equal(githubReach(GITHUB_FORM, [conn("acme")], theirs).text, "None: this agent's repositories are not among acme's");
	assert.equal(githubLeft({ ...GITHUB_FORM, allRepos: true }, [conn("acme")], theirs).length, 0);
	assert.equal(githubLeft(GITHUB_FORM, [conn("acme")], []).length, 0);
	// Limited by its owner to other repositories.
	assert.equal(githubLeft(GITHUB_FORM, [conn("acme", { repos: ["acme/docs"] })], web).length, 1);
});

test("what dine made for agents is no connection to choose, and is named by its repositories", () => {
	const info = { provider: "github", account: "acme", label: "", scopes: [], capabilities: [], needs_reconnect: false };
	const whole = { name: "a", id: "a", connection: { ...info, github: { permissions: all } } };
	const part = { name: "b", id: "b", connection: { ...info, github: { permissions: all, repos: ["acme/web"], part_of: "a", exact: true } } };
	const old = { name: "c", id: "c", connection: info };
	assert.deepEqual(githubConns([whole, part, old]).map((c) => c.id), ["a"]);
	assert.deepEqual([whole, part, old].map(isGithubPart), [false, true, false]);
	assert.equal(partTitle("acme", part.connection.github), "acme/web");
	assert.equal(partTitle("acme", { permissions: all, repos: ["acme/api", "acme/web"] }), "acme/api and 1 more");
	assert.equal(partTitle("acme", { permissions: all }), "acme, every repository");
});
