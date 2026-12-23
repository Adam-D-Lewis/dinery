// Page layout checks and screenshots, from the demo data (?demo=agents), on a
// phone and a desktop, light and dark. On every page: the content column sits
// centred in the main panel, nothing scrolls sideways, and a bottom action bar
// is a footer of the panel: as wide as the panel, at the bottom of the window
// (or of the panel, on a page shorter than the window),
// with solid ground (no fade over the cards) and its last button ending on the
// content column's right edge.
// Usage: node page-layout.mjs <base-url> <out-dir>
// CHROMIUM=/path/to/chromium uses that browser instead of Playwright's own.
// ONLY=new-agent,workflows limits the pages.
import { chromium } from "playwright";
import { settings } from "./settings-nav.mjs";
import { treeFaults } from "./tree-lines.mjs";

const [base, out] = process.argv.slice(2);
const launch = process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {};
const variants = [
	// A phone is a touch screen: no hover and a coarse pointer, as the CSS sees it.
	{ name: "phone-light", viewport: { width: 390, height: 844 }, scheme: "light", touch: true },
	{ name: "phone-dark", viewport: { width: 390, height: 844 }, scheme: "dark", touch: true },
	{ name: "desktop-light", viewport: { width: 1440, height: 900 }, scheme: "light" },
	{ name: "desktop-dark", viewport: { width: 1440, height: 900 }, scheme: "dark" },
	{ name: "tablet-light", viewport: { width: 900, height: 1100 }, scheme: "light" },
	{ name: "wide-dark", viewport: { width: 1920, height: 1080 }, scheme: "dark" },
];
const go = (p, view) => p.evaluate((v) => dispatchEvent(new CustomEvent("dine:go", { detail: { view: v, replace: false } })), view);
// An app address, opened as a link inside the app opens it.
const path = (p, to) =>
	p.evaluate((to) => {
		const u = new URL(to, location.href);
		history.pushState(null, "", u.pathname + u.search);
		dispatchEvent(new PopStateEvent("popstate"));
	}, to);
const pickWorkflow = async (p, name) => {
	await go(p, { name: "new" });
	await p.locator("#start-from").click();
	await p.getByRole("option", { name: new RegExp(name) }).click();
};
/** Opens Rename for the first agent: its row's button, or on a touch screen its page's More menu. */
const renameAgent = async (p, menu = false) => {
	const b = p.locator('.card-act[aria-label^="Rename"]').first();
	if (!menu && (await b.isVisible())) return b.click({ force: true });
	await p.locator(".ag-row-btn").first().click();
	await p.getByRole("button", { name: "More", exact: true }).click();
	await p.getByRole("menuitem", { name: "Rename" }).click();
};
export const pages = [
	// New agent's start line closes the form in its column, not a bar along the panel's foot.
	{ name: "new-agent", open: (p) => go(p, { name: "new" }) },
	{ name: "new-agent-workflow", open: (p) => pickWorkflow(p, "Work inbox") },
	{ name: "new-agent-server-check", open: (p) => pickWorkflow(p, "Server check"), check: lockedSettings },
	{ name: "workflows", open: (p) => go(p, { name: "workflows" }) },
	{ name: "workflow-edit", open: (p) => go(p, { name: "workflow-edit", id: "inbox-work" }) },
	{ name: "schedules", open: (p) => go(p, { name: "schedules" }) },
	{ name: "schedule", open: (p) => go(p, { name: "schedule", id: "demo0001" }) },
	{ name: "schedule-edit", open: (p) => go(p, { name: "schedule-edit", id: "demo0001" }) },
	{ name: "schedule-new", open: (p) => go(p, { name: "schedule-new" }) },
	{ name: "schedule-run", open: (p) => go(p, { name: "schedule-run", id: "demo0001", run: "run00001" }) },
	{ name: "artifacts", open: (p) => go(p, { name: "artifacts" }) },
	{ name: "artifact", open: (p) => go(p, { name: "artifact", id: "0a1b2c3d4e5f6071" }) },
	{ name: "approvals", open: (p) => go(p, { name: "approvals" }) },
	{ name: "approval", open: (p) => go(p, { name: "approval", id: "5c1e9a7b20d4f6e3" }) },
	{ name: "approval-sent", open: (p) => go(p, { name: "approval", id: "9f20b3c4d5e6a718" }) },
	{ name: "approval-slack", open: (p) => go(p, { name: "approval", id: "6d7e8f9a0b1c2d3e" }) },
	{ name: "approval-sms", open: (p) => go(p, { name: "approval", id: "7a8b9c0d1e2f3a4b" }) },
	{ name: "agents", open: async () => {} },
	// The orchestrator chat sits in the shell like every page: its text box at the panel's foot.
	{ name: "chat", open: (p) => go(p, { name: "chat" }), foot: true },
	{ name: "github-needs", open: (p) => go(p, { name: "github", list: "needs" }) },
	{ name: "github-prs", open: (p) => go(p, { name: "github", list: "mine" }) },
	{
		// Filters that match nothing say so and offer the way back.
		name: "github-no-match",
		open: async (p) => {
			await go(p, { name: "github", list: "needs" });
			await p.getByRole("radio", { name: "Issues" }).click();
			await p.getByLabel("Filter by title, repository or number").fill("thumbnails");
		},
		check: noMatch,
	},
	{ name: "agents-needs", open: (p) => path(p, "/needs") },
	{ name: "agents-machine", open: (p) => path(p, "/h/m-workstation") },
	{ name: "agents-repo", open: (p) => path(p, "/r/api-server") },
	{ name: "agents-working", open: (p) => path(p, "/?filter=working") },
	{
		name: "agents-picked",
		open: async (p) => {
			for (const b of (await p.locator(".pick").all()).slice(0, 2)) await b.click({ force: true });
		},
	},
	// Rename in an agent's More menu and on a group's heading; then the list with a group and an agent renamed (on a row's
	// button where there is one; a touch screen has none, so the agent's More menu).
	{ name: "rename-agent", open: (p) => renameAgent(p, true), full: true },
	{ name: "rename-group", open: (p) => p.locator(".repo-rename").first().click({ force: true }) },
	{
		name: "agents-renamed",
		open: async (p) => {
			await p.locator(".repo-rename").first().click({ force: true });
			await p.locator("#rename-group-name").fill("Billing");
			await p.locator("#rename-group-name").press("Enter");
			await p.locator("#rename-group-name").waitFor({ state: "detached" });
			const touch = !(await p.locator('.card-act[aria-label^="Rename"]').first().isVisible());
			await renameAgent(p);
			await p.locator("#rename-agent-name").fill("Setup only");
			await p.locator("#rename-agent-name").press("Enter");
			await p.locator("#rename-agent-name").waitFor({ state: "detached" });
			if (touch) await path(p, "/");
			// The list, once the toasts that said so are gone.
			await p.waitForFunction(() => !document.querySelector(".toasts > *"), null, { timeout: 15000 });
		},
	},
	{ name: "notices", open: (p) => p.getByRole("button", { name: /^Notifications/ }).first().click() },
	{ name: "workflow", open: (p) => go(p, { name: "workflow", id: "inbox-work" }) },
	{ name: "workflow-new", open: (p) => go(p, { name: "workflow-new" }) },
	{ name: "workflow-run", open: (p) => go(p, { name: "workflow-run", id: "inbox-work", run: "drun0001" }) },
	{ name: "schedule-run-timed-out", open: (p) => go(p, { name: "schedule-run", id: "demo0001", run: "run00002" }) },
	{ name: "agent-settings", open: (p) => go(p, { name: "settings", machine: "m-workstation", agent: "a1b2c3d4:0" }) },
	{ name: "connect-callback", open: (p) => go(p, { name: "connect-callback" }), check: snugButton },
	// The terminal fills the panel by design: there is no content column to centre.
	{ name: "agent", open: (p) => p.locator(".ag-row-btn").first().click(), full: true, check: dockAligned },
	{ name: "agent-changes", open: (p) => go(p, { name: "changes", machine: "m-workstation", agent: "a1b2c3d4:0" }) },
	{ name: "profile", open: (p) => go(p, { name: "profile" }) },
	{ name: "agent-defaults", open: (p) => settings(p, "agent-defaults") },
	{ name: "credentials", open: (p) => settings(p, "credentials"), drive: rememberedGroups, check: credentialRows },
	{ name: "appearance", open: (p) => settings(p, "appearance") },
	{ name: "connectors", open: (p) => settings(p, "connectors"), drive: connectorTree },
	{ name: "browser-profiles", open: (p) => settings(p, "browser-profiles") },
	{ name: "sandboxes", open: (p) => settings(p, "sandboxes") },
	{ name: "machines", open: (p) => settings(p, "machines") },
	{ name: "users", open: (p) => settings(p, "users") },
	{ name: "notifications", open: (p) => settings(p, "notifications") },
	{
		name: "sandbox-settings",
		open: async (p) => {
			await settings(p, "sandboxes");
			await p.getByRole("link", { name: /^Settings of the sandbox/ }).first().click();
		},
	},
	{
		// The file editor's bar shows Save once the text differs from the file.
		name: "instructions-edit",
		open: async (p) => {
			await settings(p, "agent-defaults");
			await p.getByRole("button", { name: /^Edit .* instructions$/ }).first().click();
			await p.locator("textarea.editor").fill("Be brief.");
		},
		bar: true,
	},
];
const only = process.env.ONLY ? process.env.ONLY.split(",") : null;

/** The side panel's Changes: the summary line starts and ends where the files' names and counts do. */
function dockAligned() {
	const sum = document.querySelector(".dock .pane-sum");
	const file = document.querySelector(".dock .pane-file");
	if (!sum || !file) return [];
	const s = sum.getBoundingClientRect();
	const f = file.getBoundingClientRect();
	const pad = (e, side) => parseFloat(getComputedStyle(e)[`padding${side}`]);
	const bad = [];
	if (Math.abs(s.left + pad(sum, "Left") - (f.left + pad(file, "Left"))) > 1) bad.push(`changes summary starts at ${Math.round(s.left + pad(sum, "Left"))}px, the files at ${Math.round(f.left + pad(file, "Left"))}px`);
	if (Math.abs(s.right - pad(sum, "Right") - (f.right - pad(file, "Right"))) > 1) bad.push(`changes summary ends at ${Math.round(s.right - pad(sum, "Right"))}px, the files at ${Math.round(f.right - pad(file, "Right"))}px`);
	return bad;
}

/** The emptied list names what it shows of how many, and its reset is in reach. */
function noMatch() {
	const bad = [];
	const count = document.querySelector(".gh-section h2 b")?.textContent;
	if (count !== "0 of 5") bad.push(`list count reads "${count}"`);
	const reset = [...document.querySelectorAll(".gh-nomatch button")].find((b) => b.textContent === "Clear filters");
	if (!reset || reset.getBoundingClientRect().width === 0) bad.push("no Clear filters button");
	return bad;
}

/** A page's lone button is as wide as its words, not the column. */
function snugButton() {
	const b = document.querySelector(".content > .btn");
	const c = document.querySelector(".content");
	if (!b || !c) return ["no button on the page"];
	return b.getBoundingClientRect().width > c.clientWidth / 2 ? [`the button "${b.textContent}" stretches ${Math.round(b.getBoundingClientRect().width)}px across the column`] : [];
}

/** A workflow picked in New agent: the subtitle says what it fixes, and its folded settings name each credential with its tags, under the workflow's own icon. */
function lockedSettings() {
	const bad = [];
	const sub = document.querySelector(".page-head .sub")?.textContent ?? "";
	if (!/^Uses Server check's settings: Claude Code on \S+, GitHub \+ Claude \+ SSH key Lab server, common dev hosts/.test(sub)) bad.push(`subtitle reads "${sub}"`);
	const head = [...document.querySelectorAll(".disclosure-head")].find((h) => h.querySelector(".disclosure-title")?.textContent === "Settings");
	if (!head) return [...bad, "no Settings row"];
	const value = head.querySelector(".disclosure-value")?.textContent ?? "";
	for (const w of ["GitHub", "Claude", "SSH key Lab server", "Common dev hosts"]) if (!value.includes(w)) bad.push(`Settings row lacks "${w}": "${value}"`);
	if (/listed hosts|\d credentials?/.test(value)) bad.push(`Settings row counts instead of naming: "${value}"`);
	if (!head.querySelector(".disclosure-value .tag-pill")) bad.push("Settings row shows no tags");
	if (head.querySelector(".disclosure-icon svg.lucide-lock")) bad.push("Settings row shows a lock");
	return bad;
}

/**
 * Credentials: a named one is called by its name (its token's ending only in
 * its details); a provider's card and each row say whether they are open, the
 * whole row opens it while its switch does not; the picked tag looks picked.
 * Leaves claude-work open, so the screenshot shows a row's details.
 */
async function credentialRows() {
	const bad = [];
	const frame = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
	const names = [...document.querySelectorAll(".srow-name")].map((e) => e.textContent.trim());
	if (!names.includes("claude-work")) bad.push(`no row called claude-work, rows: ${names.join(", ")}`);
	const masked = names.filter((n) => /ending/.test(n));
	if (masked.length) bad.push(`rows called by a masked token: ${masked.join(", ")}`);
	// The provider card: its header button says whether it is open, and names what it opens (rememberedGroups left Claude open).
	const head = [...document.querySelectorAll(".scard-head")].find((h) => h.querySelector(".scard-title")?.textContent === "Claude");
	const opens = (b) => b?.getAttribute("aria-expanded");
	if (opens(head) !== "true" || !document.getElementById(head?.getAttribute("aria-controls") ?? "")) return [...bad, "the Claude card is not open, or names no body"];
	head.click();
	await frame();
	if (opens(head) !== "false") bad.push("closing a provider card does not say so");
	head.click();
	await frame();
	if (opens(head) !== "true") bad.push("opening a provider card again does not say so");
	// A row: the switch does not open it; anywhere else on the row does.
	const row = [...document.querySelectorAll(".srow")].find((li) => li.querySelector(".srow-name")?.textContent.trim() === "claude-work");
	const more = row?.querySelector("button.srow-more");
	if (!more) return [...bad, "the claude-work row is not a button that opens"];
	if (opens(more) !== "false") bad.push("the claude-work row starts open");
	row.querySelector(".srow-toggle .switch")?.click();
	await frame();
	if (opens(more) !== "false") bad.push("pressing a row's switch opens the row");
	row.querySelector(".srow-toggle .switch")?.click();
	// The switch's change settles before the screenshot.
	for (let i = 0; i < 60 && row.querySelector(".srow-toggle .switch")?.disabled; i++) await frame();
	row.querySelector(".srow-mark").click();
	await frame();
	if (opens(more) !== "true") bad.push("pressing a row's mark does not open the row");
	const details = document.getElementById(more.getAttribute("aria-controls") ?? "");
	if (!/token ending …9xZb/.test(details?.textContent ?? "")) bad.push("the open row's details do not show its token's ending");
	// The tag filter: the picked chip is filled, and says it is pressed.
	const chip = (t) => [...document.querySelectorAll(".cred-filter button")].find((b) => b.textContent.trim() === t);
	const work = chip("work");
	if (chip("All")?.getAttribute("aria-pressed") !== "true") bad.push("All is not pressed at first");
	const before = getComputedStyle(work).backgroundColor;
	work.click();
	await frame();
	const after = getComputedStyle(chip("work")).backgroundColor;
	if (chip("work").getAttribute("aria-pressed") !== "true" || chip("All").getAttribute("aria-pressed") !== "false") bad.push("picking work does not press it alone");
	if (after === before) bad.push(`the picked tag's ground stays ${after}`);
	if (getComputedStyle(chip("work")).color === after) bad.push("the picked tag's words are its ground's colour");
	// Picking a tag shows only the groups holding it, each as open or closed as it was.
	const shown = [...document.querySelectorAll(".scard-head")];
	const untagged = shown.filter((h) => ![...h.querySelectorAll(".tag-pill")].some((t) => t.textContent === "work")).map((h) => h.querySelector(".scard-title").textContent);
	if (untagged.length) bad.push(`picking work still shows ${untagged.join(", ")}`);
	if (!shown.some((h) => h.getAttribute("aria-expanded") === "false")) bad.push("picking work opens every group");
	chip("All").click();
	await frame();
	return bad;
}

/** The provider cards' headers on the open Settings page: name, whether open, its line, its tags and its notes. */
const heads = (p) =>
	p.evaluate(() =>
		[...document.querySelectorAll(".scard:not(.scard-nested) > .scard-heading > .scard-head")].map((h) => ({
			title: h.querySelector(".scard-title")?.textContent,
			open: h.getAttribute("aria-expanded"),
			summary: h.querySelector(".scard-summary")?.textContent ?? "",
			tags: [...h.querySelectorAll(".tag-pill")].filter((t) => t.checkVisibility()).map((t) => t.textContent),
			hidden: [...h.querySelectorAll(".scard-status")].filter((e) => !e.checkVisibility() || e.getBoundingClientRect().width === 0).length,
		})),
	);
const openGroups = async (p) => (await heads(p)).filter((h) => h.open === "true").map((h) => h.title);
const card = (p, title) => p.locator(".scard:not(.scard-nested) > .scard-heading > .scard-head", { has: p.locator(".scard-title", { hasText: new RegExp(`^${title}$`) }) });
const visit = async (p, section, reload = false) => {
	if (reload) {
		// The demo drops ?demo from the address once loaded: a reload asks for it again.
		await p.goto(`${base}/?demo=agents`);
		await p.waitForLoadState("networkidle");
	}
	await settings(p, section);
	await p.locator(".scard-head").first().waitFor();
	await p.waitForTimeout(300);
};

/**
 * Credentials and Connectors: every provider's group starts closed, its
 * header still saying how many it holds, their tags and anything that needs
 * attention; a group opened stays open across a reload, each page its own;
 * an open group's rows hang off a tree line. Leaves Claude open on
 * Credentials and GitHub open on Connectors.
 */
async function rememberedGroups(p) {
	const bad = [];
	for (const section of ["credentials", "connectors"]) {
		await visit(p, section);
		const hs = await heads(p);
		const open = hs.filter((h) => h.open !== "false").map((h) => h.title);
		if (open.length) bad.push(`${section}: ${open.join(", ")} start open`);
		const quiet = hs.filter((h) => !/\d|^No /.test(h.summary)).map((h) => `${h.title} ("${h.summary}")`);
		if (quiet.length) bad.push(`${section}: closed, ${quiet.join(", ")} say not how many they hold`);
		const hidden = hs.filter((h) => h.hidden).map((h) => h.title);
		if (hidden.length) bad.push(`${section}: closed, ${hidden.join(", ")} hide their note`);
		const tagged = new Set(hs.flatMap((h) => h.tags));
		if (section === "credentials") {
			const filter = await p.locator(".cred-filter button").allTextContents();
			const missing = filter.filter((t) => t !== "All" && !tagged.has(t));
			if (missing.length) bad.push(`credentials: no closed group shows the tag ${missing.join(", ")}`);
		} else if (!tagged.size) bad.push("connectors: no closed group shows its connections' tags");
	}
	await visit(p, "credentials");
	await card(p, "Claude").click();
	await visit(p, "credentials", true);
	const creds = await openGroups(p);
	if (creds.join() !== "Claude") bad.push(`credentials after a reload: open ${creds.join(", ") || "none"}, not Claude`);
	await visit(p, "connectors");
	const leaked = await openGroups(p);
	if (leaked.length) bad.push(`connectors open ${leaked.join(", ")} once Claude was opened on Credentials`);
	await card(p, "GitHub").click();
	await visit(p, "connectors", true);
	const conns = await openGroups(p);
	if (conns.join() !== "GitHub") bad.push(`connectors after a reload: open ${conns.join(", ") || "none"}, not GitHub`);
	await visit(p, "credentials");
	const again = await openGroups(p);
	if (again.join() !== "Claude") bad.push(`credentials once GitHub was opened on Connectors: open ${again.join(", ") || "none"}, not Claude`);
	// Every group open, so each one's tree line is measured; then Claude alone again.
	await p.evaluate(() => document.querySelectorAll('.scard-head[aria-expanded="false"]').forEach((h) => h.click()));
	await p.waitForTimeout(500);
	const tree = await p.evaluate(treeFaults, { list: ".cred-page .tree-children", head: [".scard", ".scard-heading .srow-mark"] });
	if (tree.seen < 3) bad.push(`credentials: ${tree.seen} groups with tree lines`);
	bad.push(...tree.bad.map((b) => `credentials: ${b}`));
	await p.evaluate(() => document.querySelectorAll('.scard-head[aria-expanded="true"]').forEach((h) => h.querySelector(".scard-title")?.textContent !== "Claude" && h.click()));
	await p.waitForTimeout(500);
	return bad;
}

/** Connectors: GitHub, left open by rememberedGroups, hangs its connections off a tree line. */
async function connectorTree(p) {
	const tree = await p.evaluate(treeFaults, { list: ".scard .tree-children", head: [".scard", ".scard-heading .srow-mark"] });
	return [...(tree.seen < 1 ? ["connectors: no open group with a tree line"] : []), ...tree.bad.map((b) => `connectors: ${b}`)];
}

/** Every layout fault on the page, as sentences. */
function faults({ bar, full, foot }) {
	const px = (n) => Math.round(n);
	const bad = [];
	if (document.documentElement.scrollWidth > innerWidth + 1) bad.push(`the page scrolls sideways by ${document.documentElement.scrollWidth - innerWidth}px`);
	// A page opened from a link further down another page starts at its own top; a conversation at its latest message.
	const below = document.documentElement.scrollHeight - innerHeight - scrollY;
	if (foot && below > 2) bad.push(`the conversation opens ${px(below)}px above its latest message`);
	if (!foot && scrollY > 0) bad.push(`the page opens scrolled down by ${px(scrollY)}px`);
	// The page header and the terminal's footer: nothing spills out of its box, and the page's own name stays readable.
	for (const e of document.querySelectorAll(".page-bar, .page-bar *, .term-foot, .term-foot > *")) {
		if (e.clientWidth > 0 && getComputedStyle(e).overflowX === "visible" && e.scrollWidth > e.clientWidth + 1) bad.push(`${e.className || e.tagName} spills ${e.scrollWidth - e.clientWidth}px out of its box`);
	}
	// The line under the breadcrumb cuts a word short only when the header has no room left for it.
	const subLine = document.querySelector(".page-bar-sub");
	if (subLine) {
		const free = subLine.getBoundingClientRect().right - Math.max(...[...subLine.querySelectorAll("*")].map((e) => e.getBoundingClientRect().right));
		for (const e of subLine.querySelectorAll("*")) {
			const cut = e.scrollWidth - e.clientWidth;
			if (e.clientWidth > 0 && cut > 1 && getComputedStyle(e).overflowX === "hidden" && free > cut) bad.push(`"${e.textContent}" under the breadcrumb is cut short by ${cut}px with ${px(free)}px free beside it`);
		}
	}
	const own = document.querySelector(".page-bar .crumb.current .crumb-text");
	if (own && own.clientWidth < Math.min(own.scrollWidth, 80)) bad.push(`the page's own name in the header shows ${own.clientWidth}px of ${own.scrollWidth}px`);
	// The rows of a list keep their trailing details in one column.
	const sides = new Set([...document.querySelectorAll(".ag-row-side")].map((e) => px(e.getBoundingClientRect().right)));
	if (sides.size > 1) bad.push(`list rows' details end at ${[...sides].join(", ")}px`);
	// A page's title and the line that explains it sit together, as on every list page.
	const h1 = document.querySelector(".shell-body .content h1.head-with-icon");
	const sub = h1 && [...document.querySelectorAll(".shell-body .content .sub")].find((p) => h1.compareDocumentPosition(p) & Node.DOCUMENT_POSITION_FOLLOWING);
	if (sub) {
		const gap = sub.getBoundingClientRect().top - h1.getBoundingClientRect().bottom;
		if (gap > 16) bad.push(`the line under the title sits ${px(gap)}px below it`);
	}
	if (full) return bad;
	const panel = document.querySelector(".shell-body")?.getBoundingClientRect();
	const content = document.querySelector(".shell-body :is(.content, .main, .chat-col)");
	if (!panel || !content) return [...bad, "no main panel or content column"];
	const c = content.getBoundingClientRect();
	if (Math.abs(c.left - panel.left - (panel.right - c.right)) > 4) bad.push(`content column off centre: ${px(c.left - panel.left)}px left, ${px(panel.right - c.right)}px right`);
	const ab = document.querySelector(".actionbar");
	if (bar && !ab) bad.push("no action bar");
	if (ab && getComputedStyle(ab).display !== "none") {
		const r = ab.getBoundingClientRect();
		const cs = getComputedStyle(content);
		const colRight = c.right - parseFloat(cs.paddingRight);
		const colLeft = c.left + parseFloat(cs.paddingLeft);
		if (Math.abs(r.left - panel.left) > 2 || Math.abs(r.right - panel.right) > 2) bad.push(`action bar spans ${px(r.left)}..${px(r.right)}, panel ${px(panel.left)}..${px(panel.right)}`);
		// A short page's panel ends above the window's foot; its bar sits at the panel's.
		const foot = Math.min(innerHeight, panel.bottom);
		if (Math.abs(r.bottom - foot) > 2) bad.push(`action bar bottom at ${px(r.bottom)}, panel foot ${px(foot)}`);
		const bg = getComputedStyle(ab);
		if (bg.backgroundImage !== "none") bad.push("action bar fades over the page");
		if (bg.backgroundColor === "rgba(0, 0, 0, 0)") bad.push("action bar has no ground");
		const btns = [...ab.querySelectorAll(".btn")].filter((b) => b.getBoundingClientRect().width > 0);
		const last = btns.at(-1)?.getBoundingClientRect();
		if (last && Math.abs(last.right - colRight) > 2) bad.push(`last button ends at ${px(last.right)}, content column at ${px(colRight)}`);
		const first = [...ab.children].find((e) => e.getBoundingClientRect().width > 0)?.getBoundingClientRect();
		if (first && first.left < colLeft - 2) bad.push(`action bar content starts at ${px(first.left)}, content column at ${px(colLeft)}`);
	}
	return bad;
}

/**
 * Faults any page can have, found the same way on every page: something sticks
 * out past the window's edge, text is cut off by its box without an ellipsis, a
 * bar that stays put covers the first or last of the content with the page
 * scrolled to its top or its foot, or the trailing buttons of a list's rows end
 * at different places.
 */
async function generic() {
	const px = (n) => Math.round(n);
	const bad = [];
	const name = (e) => `${e.tagName.toLowerCase()}${e.className && typeof e.className === "string" ? `.${e.className.trim().split(/\s+/).join(".")}` : ""}`;
	const shown = (e) => {
		const r = e.getBoundingClientRect();
		if (r.width === 0 || r.height === 0) return false;
		const cs = getComputedStyle(e);
		return cs.visibility !== "hidden" && e.checkVisibility({ opacityProperty: true });
	};
	const clips = (e) => getComputedStyle(e).overflowX !== "visible";
	const all = [...document.body.querySelectorAll("*")].filter((e) => !(e instanceof SVGElement && !(e instanceof SVGSVGElement)) && shown(e));
	// Past the window's edge: a box partly outside it, with no box between that scrolls or clips it.
	// One wholly outside is a drawer put away, not a fault.
	const spill = new Set();
	for (const e of all) {
		const r = e.getBoundingClientRect();
		if (r.right <= 0 || r.left >= innerWidth) continue;
		if (r.right <= innerWidth + 1 && r.left >= -1) continue;
		let a = e.parentElement;
		while (a && a !== document.documentElement && !clips(a)) a = a.parentElement;
		if (a && a !== document.documentElement) continue;
		if ([...spill].some((s) => s.contains(e))) continue;
		spill.add(e);
		bad.push(`${name(e)} reaches ${px(r.left)}..${px(r.right)}px, past the ${innerWidth}px window`);
	}
	// Text cut off: a box that hides what overflows it, holding text of its own, with more text than room and no ellipsis or line clamp to show it is cut.
	const ownText = (e) => [...e.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim());
	for (const e of all) {
		if (!ownText(e) && !(e.children.length === 0 && e.textContent.trim())) continue;
		const cs = getComputedStyle(e);
		// A label only for screen readers is a 1px box by design.
		if (e.matches("input, textarea, select, pre, code, .xterm *, .term *") || e.clientWidth <= 1 || e.clientHeight <= 1) continue;
		if (cs.overflowX !== "visible" && cs.textOverflow !== "ellipsis" && e.scrollWidth > e.clientWidth + 1) bad.push(`"${e.textContent.trim().slice(0, 40)}" (${name(e)}) is cut ${e.scrollWidth - e.clientWidth}px short with no ellipsis`);
		else if (cs.overflowY === "hidden" && cs.webkitLineClamp === "none" && e.scrollHeight > e.clientHeight + 2 && e.clientHeight > 0) bad.push(`"${e.textContent.trim().slice(0, 40)}" (${name(e)}) loses ${e.scrollHeight - e.clientHeight}px of its lines`);
	}
	// Text cut off by a box further out: a line partly outside the nearest box that hides overflow, with no ellipsis between.
	const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, { acceptNode: (n) => (n.textContent.trim() ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT) });
	const seen = new Set();
	for (let n = walker.nextNode(); n; n = walker.nextNode()) {
		const host = n.parentElement;
		if (!host || !shown(host) || host.closest("input, textarea, select, pre, code, .xterm, .term, svg")) continue;
		let clip = host;
		let ellipsis = false;
		while (clip && clip !== document.body) {
			const cs = getComputedStyle(clip);
			if (cs.textOverflow === "ellipsis" || cs.webkitLineClamp !== "none") ellipsis = true;
			if (/hidden|clip|auto|scroll/.test(cs.overflowX) || /hidden|clip|auto|scroll/.test(cs.overflowY)) break;
			clip = clip.parentElement;
		}
		// A pane that scrolls shows part of what it holds by design (a conversation, a long list).
		const scrolls = clip && clip !== document.body && /auto|scroll/.test(getComputedStyle(clip).overflowY);
		if (ellipsis || scrolls || !clip || clip === document.body || seen.has(clip) || clip.clientWidth <= 1 || clip.clientHeight <= 1) continue;
		const c = clip.getBoundingClientRect();
		const range = document.createRange();
		range.selectNodeContents(n);
		for (const r of range.getClientRects()) {
			if (r.width === 0) continue;
			const inside = r.right > c.left && r.left < c.right && r.bottom > c.top && r.top < c.bottom;
			const out = Math.max(c.left - r.left, r.right - c.right, c.top - r.top, r.bottom - c.bottom);
			if (inside && out > 2) {
				seen.add(clip);
				bad.push(`"${n.textContent.trim().slice(0, 40)}" is cut ${px(out)}px by ${name(clip)}`);
				break;
			}
		}
	}
	// A bar that stays put (sticky or fixed) covers nothing at the page's top, nor at its foot.
	const frame = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
	const scrollers = [document.scrollingElement, ...all.filter((e) => /auto|scroll/.test(getComputedStyle(e).overflowY) && e.scrollHeight > e.clientHeight + 1)];
	// A modal dialog's own frame (its scrim and wrap) covers the page on purpose.
	const bars = () => all.filter((e) => /sticky|fixed/.test(getComputedStyle(e).position) && shown(e) && !e.closest("[role=dialog], dialog, .bell-panel, .menu, [role=menu], [role=listbox]") && !e.querySelector("[aria-modal=true]"));
	const items = all.filter((e) => e.matches("h1, h2, h3, p, li, label, button, a, input, select, textarea, .card, [role=row]") && !e.closest("[role=dialog], dialog, .bell-panel, [role=menu], [role=listbox]"));
	// The page's top is what a bar along the window's top must leave in view, its foot what a bar along the bottom must.
	const covered = (where) => {
		const bs = bars().filter((b) => {
			const r = b.getBoundingClientRect();
			return where === "top" ? r.top + r.height / 2 < innerHeight / 2 : r.top + r.height / 2 >= innerHeight / 2;
		});
		for (const e of items) {
			if (bs.some((b) => b.contains(e) || e.contains(b))) continue;
			const r = e.getBoundingClientRect();
			if (r.bottom <= 0 || r.top >= innerHeight || r.width === 0) continue;
			const x = Math.min(Math.max(r.left + r.width / 2, 0), innerWidth - 1);
			const y = r.top + Math.min(r.height / 2, 8);
			if (y < 0 || y >= innerHeight) continue;
			const top = document.elementFromPoint(x, y);
			const by = top && bs.find((b) => b.contains(top));
			if (by && !e.contains(top)) {
				bad.push(`at the page's ${where}, ${name(by)} covers "${(e.textContent || e.getAttribute("aria-label") || "").trim().slice(0, 40)}" (${name(e)})`);
				return;
			}
		}
	};
	covered("top");
	for (const s of scrollers) s.scrollTo({ top: s.scrollHeight, behavior: "instant" });
	await frame();
	covered("foot");
	// Bars stuck along the top with the page scrolled stack edge to edge: none slides under another, and no strip of the page shows between them.
	const stuck = bars()
		.map((e) => ({ e, r: e.getBoundingClientRect() }))
		.filter(({ r }) => r.top + r.height / 2 < innerHeight / 2 && r.top < 200)
		.sort((a, b) => a.r.top - b.r.top);
	for (const [i, a] of stuck.entries()) {
		for (const b of stuck.slice(i + 1)) {
			if (a.e.contains(b.e) || b.e.contains(a.e) || Math.min(a.r.right, b.r.right) - Math.max(a.r.left, b.r.left) < 40) continue;
			const gap = b.r.top - a.r.bottom;
			if (gap < -1 && b.r.bottom > a.r.bottom) bad.push(`scrolled, ${name(b.e)} slides ${px(-gap)}px under ${name(a.e)}`);
			else if (gap > 1 && gap < 40) bad.push(`scrolled, the page shows through a ${px(gap)}px strip between ${name(a.e)} and ${name(b.e)}`);
		}
	}
	for (const s of scrollers) s.scrollTo({ top: 0, behavior: "instant" });
	await frame();
	// A list's rows: the buttons that end each row end on one line.
	const lists = all.filter((e) => e.matches("ul, ol, [role=list], tbody") && e.children.length > 1);
	for (const l of lists) {
		const ends = new Map();
		for (const row of l.children) {
			if (!shown(row)) continue;
			const rr = row.getBoundingClientRect();
			const btns = [...row.querySelectorAll("button, a.btn, .btn")].filter((b) => shown(b) && b.parentElement.closest("ul, ol, [role=list], tbody") === l);
			const last = btns.map((b) => b.getBoundingClientRect()).sort((a, b) => b.right - a.right)[0];
			if (!last || rr.right - last.right > 48 || last.left - rr.left < rr.width / 2) continue;
			ends.set(px(last.right), (ends.get(px(last.right)) ?? 0) + 1);
		}
		if (ends.size > 1 && Math.max(...ends.keys()) - Math.min(...ends.keys()) > 1) bad.push(`${name(l)} rows' trailing buttons end at ${[...ends.keys()].join(", ")}px`);
	}
	return bad;
}

const failures = [];
const browser = await chromium.launch(launch);
for (const v of variants) {
	const ctx = await browser.newContext({ viewport: v.viewport, colorScheme: v.scheme, isMobile: !!v.touch, hasTouch: !!v.touch });
	const page = await ctx.newPage();
	page.on("pageerror", (e) => failures.push(`${v.name}: page error ${e.message}`));
	for (const s of pages) {
		if (only && !only.includes(s.name)) continue;
		await page.goto(`${base}/?demo=agents`);
		await page.waitForLoadState("networkidle");
		await s.open(page);
		await page.waitForTimeout(700);
		await page.evaluate(() => Promise.all(document.getAnimations().filter((a) => a.effect?.getComputedTiming().iterations !== Infinity).map((a) => a.finished.catch(() => {}))));
		const drove = s.drive ? await s.drive(page) : [];
		const found = await page.evaluate(faults, { bar: !!s.bar, full: !!s.full, foot: !!s.foot });
		// The checks of bars over the page's top start from its top.
		if (s.foot)
			await page.evaluate(() => {
				scrollTo({ top: 0, behavior: "instant" });
				for (const e of document.querySelectorAll("*")) if (/auto|scroll/.test(getComputedStyle(e).overflowY)) e.scrollTop = 0;
			});
		const bad = [...drove, ...found, ...(await page.evaluate(generic)), ...(s.check ? await page.evaluate(s.check) : [])];
		await page.screenshot({ path: `${out}/${v.name}-${s.name}.png` });
		for (const b of bad) failures.push(`${v.name} ${s.name}: ${b}`);
		console.log(`${bad.length ? "FAIL" : "ok  "} ${v.name} ${s.name}${bad.length ? `: ${bad.join("; ")}` : ""}`);
	}
	await ctx.close();
}
await browser.close();
if (failures.length) {
	console.error(`\n${failures.length} layout fault(s)`);
	process.exit(1);
}
