// Drives the real web app in Chromium and WebKit against a real dined.
// Runs inside a sandbox (scripts/e2e-browser.sh) with the app served on :8080.
// Usage: node app.mjs <agent-id> <sign-in-dir> <screenshot-dir>
// <sign-in-dir> holds config-a.json from `dine web-config` and receives the
// devices to add (see signin.mjs).
import { chromium, webkit, devices } from "playwright";
import { addDevice, useMachineConfig } from "./signin.mjs";
import { settings } from "./settings-nav.mjs";


const [agent, signin, shots] = process.argv.slice(2);
const failures = [];
const check = (ok, msg) => {
	if (!ok) failures.push(msg);
	console.log(`${ok ? "ok  " : "FAIL"} ${msg}`);
};

/** Text that spills out of its box, and horizontal page overflow. */
async function layoutProblems(page) {
	// Cards slide and settle after a change; measure the settled layout.
	await page.evaluate(() =>
		Promise.all(
			document
				.getAnimations()
				.filter((a) => a.effect?.getComputedTiming().iterations !== Infinity)
				.map((a) => a.finished.catch(() => {})),
		),
	);
	return page.evaluate(() => {
		const out = [];
		if (document.documentElement.scrollWidth > window.innerWidth + 1) out.push(`page scrolls sideways: ${document.documentElement.scrollWidth} > ${window.innerWidth}`);
		for (const el of document.querySelectorAll("h1,button,label,p,li,span,code,.pill,.machine")) {
			if (el.closest(".xterm") || !el.textContent.trim()) continue;
			const cs = getComputedStyle(el);
			if (cs.textOverflow === "ellipsis" || cs.webkitLineClamp !== "none") continue;
			if (el.scrollWidth > el.clientWidth + 1 && cs.overflowX !== "auto") {
				let widest = "";
				let max = 0;
				const edge = el.getBoundingClientRect().right;
				for (const c of el.querySelectorAll("*")) {
					const past = c.getBoundingClientRect().right - edge;
					if (past > max) [max, widest] = [Math.round(past), `${c.tagName.toLowerCase()}.${c.className} (${getComputedStyle(c).transform})`];
				}
				out.push(`text overflows <${el.tagName.toLowerCase()} class="${el.className}"> (${el.scrollWidth} > ${el.clientWidth}, furthest out ${widest} by ${max}px): ${el.textContent.trim().slice(0, 40)}`);
			}
		}
		return out;
	});
}

async function run(browserType, device, name) {
	const browser = await browserType.launch();
	const ctx = await browser.newContext({ ...device });
	await useMachineConfig(ctx, `${signin}/config-a.json`);
	const page = await ctx.newPage();
	page.on("pageerror", (e) => console.log(`[${name}] page error: ${e.message}`));
	page.on("console", (m) => m.type() !== "debug" && console.log(`[${name}] console.${m.type()}: ${m.text().slice(0, 300)}`));
	current = page;

	await page.goto("http://localhost:8080/?filter=all");
	await page.locator("[data-device-key]").waitFor();
	check((await layoutProblems(page)).length === 0, `${name}: sign-in screen layout ${JSON.stringify(await layoutProblems(page))}`);
	await page.screenshot({ path: `${shots}/${name}-signin.png` });

	const t0 = Date.now();
	await addDevice(page, signin, "a", name);
	check((await layoutProblems(page)).length === 0, `${name}: add-this-device layout ${JSON.stringify(await layoutProblems(page))}`);
	const row = page.locator(`[data-agent="${agent}"]`);
	await row.waitFor({ timeout: 60_000 });
	console.log(`[${name}] added on the machine and listed agents in ${Date.now() - t0} ms`);
	check(true, `${name}: a device added with dine device add lists agent ${agent} without a reload`);
	await page.locator('[data-link="online"]').first().waitFor();
	await page.locator('[data-machine][data-link="online"]', { hasText: "machine-b" }).waitFor({ timeout: 60_000 });
	check(true, `${name}: a machine that joined later shows up online without signing in again`);
	check((await page.getByText("Notify me when an agent needs input").count()) === 0, `${name}: the list has no notifications prompt (they are switched on in Settings > Notifications)`);
	check((await layoutProblems(page)).length === 0, `${name}: agent list layout ${JSON.stringify(await layoutProblems(page))}`);
	await page.screenshot({ path: `${shots}/${name}-agents.png` });

	await row.click();
	const term = page.getByTestId("terminal");
	await page.waitForFunction(() => document.querySelector(".xterm-rows")?.textContent.includes("browser-ready"), null, { timeout: 30_000 });
	check(true, `${name}: terminal shows the agent's output`);
	await term.click();
	await page.keyboard.type(`typed-in-${name}`);
	await page.keyboard.press("Enter");
	await page.waitForFunction((n) => (document.querySelector(".xterm-rows")?.textContent.match(new RegExp(`typed-in-${n}`, "g")) ?? []).length >= 2, name, { timeout: 30_000 });
	check(true, `${name}: typed input reaches the agent and echoes back`);
	await page.screenshot({ path: `${shots}/${name}-terminal.png` });

	// The sandbox's port 8000 opens on the preview origin, through the tunnel.
	const port = page.locator('[data-port="8000"]');
	await port.waitFor({ timeout: 30_000 });
	const [preview] = await Promise.all([ctx.waitForEvent("page"), port.click()]);
	preview.on("console", (m) => console.log(`[${name} preview] console.${m.type()}: ${m.text().slice(0, 200)}`));
	await preview.waitForFunction(() => document.title === "preview-tunnel-ok", null, { timeout: 60_000 });
	const origin = await preview.evaluate(() => location.origin);
	check(origin !== "http://localhost:8080", `${name}: preview runs on its own origin (${origin})`);
	check(!(await preview.evaluate(() => location.href)).includes("#"), `${name}: the grant secret is gone from the address bar`);
	const appStorage = await preview.evaluate(() => localStorage.getItem("dine.secret"));
	check(appStorage === null, `${name}: the preview cannot read the app's device key`);
	check(true, `${name}: preview page and its script and fetch load through the tunnel`);
	await preview.screenshot({ path: `${shots}/${name}-preview.png` });
	await preview.close();

	// Without a preview origin, the same tap asks the machine for a one-time
	// link on its LAN address. This host cannot accept TCP, so only the link
	// is checked here; the gate behind it has its own tests.
	// No service worker, so its cached config.json cannot stand in for the override.
	const lanCtx = await browser.newContext({ ...device, storageState: await ctx.storageState(), serviceWorkers: "block" });
	await lanCtx.route("**/config.json", (r) => r.fulfill({ contentType: "application/json", body: "{}" }));
	let lanUrl = "";
	const lanSeen = new Promise((resolve) =>
		lanCtx.route(/__dine\/lan\?t=/, (r) => {
			lanUrl = r.request().url();
			resolve();
			return r.fulfill({ contentType: "text/plain", body: "lan" });
		}),
	);
	const lanPage = await lanCtx.newPage();
	await lanPage.goto("http://localhost:8080/?filter=all");
	await lanPage.locator(`[data-agent="${agent}"]`).click();
	const lanPort = lanPage.locator('[data-port="8000"]');
	await lanPort.waitFor({ timeout: 30_000 });
	await lanPort.click();
	await Promise.race([lanSeen, lanPage.waitForTimeout(30_000)]);
	check(/^http:\/\/(10|172\.(1[6-9]|2\d|3[01])|192\.168)\.[\d.]+:\d+\/__dine\/lan\?t=[0-9a-f]{64}$/.test(lanUrl), `${name}: without a preview origin the port opens a one-time link on the machine's LAN address (${lanUrl.replace(/t=.*/, "t=…") || "no link"})`);
	await lanCtx.close();

	// The sandbox's Chrome: start it, open the sandbox's own server, tap a button.
	await page.getByRole("button", { name: "More" }).click();
	await page.getByRole("menuitem", { name: "Open the sandbox's browser" }).click();
	const start = page.getByRole("button", { name: "Start the browser" });
	if (await start.isVisible().catch(() => false)) await start.click();
	const screen = page.getByTestId("screen");
	await screen.waitFor({ timeout: 90_000 });
	await page.getByLabel("Address").fill("localhost:8000");
	await page.getByRole("button", { name: "Go" }).click();
	await page.locator(".page-bar-note", { hasText: "preview-tunnel-ok" }).waitFor({ timeout: 30_000 });
	check(true, `${name}: the sandbox's Chrome shows the sandbox's own server`);
	await page.waitForTimeout(700);
	const box = await screen.boundingBox();
	await page.mouse.click(box.x + box.width * 0.5, box.y + box.height * 0.65);
	await page.locator(".page-bar-note", { hasText: "clicked-in-sandbox" }).waitFor({ timeout: 30_000 });
	check(true, `${name}: a tap on the screencast clicks the page in the sandbox`);
	check((await layoutProblems(page)).length === 0, `${name}: browser layout ${JSON.stringify(await layoutProblems(page))}`);
	await page.waitForTimeout(700);
	await page.screenshot({ path: `${shots}/${name}-browser.png` });
	await page.locator(".page-back").click();

	// Change the running sandbox from outside: block a host.
	await page.getByRole("button", { name: "More" }).click();
	await page.getByRole("menuitem", { name: "Sandbox settings" }).click();
	await page.getByRole("heading", { name: "Network" }).waitFor();
	const chip = page.getByText("Blocked example.com");
	if (!(await chip.count())) {
		await page.getByLabel("Host").fill("example.com");
		await page.getByRole("button", { name: "Block" }).click();
	}
	await chip.waitFor({ timeout: 30_000 });
	await page.waitForFunction(() => !document.querySelector(".banner"), null, { timeout: 120_000 });
	check(true, `${name}: blocking a host from the app restarts the sandbox and shows the rule`);
	const project = `notes-${name.split("-")[0]}`;
	await page.getByLabel("Repository or name").fill(project);
	await page.getByRole("button", { name: "Add", exact: true }).click();
	await page.getByText(`/workspace/${project}`).waitFor({ timeout: 30_000 });
	check(true, `${name}: adding a project from the app works without a restart`);
	check((await layoutProblems(page)).length === 0, `${name}: settings layout ${JSON.stringify(await layoutProblems(page))}`);
	await page.screenshot({ path: `${shots}/${name}-settings.png`, fullPage: true });

	// What the agent changed: the sandbox serves a site from /tmp, so its
	// project has no changes; the screen still shows the push status.
	await page.goto("http://localhost:8080/?filter=all");
	await row.click();
	await page.getByRole("button", { name: "More" }).click();
	await page.getByRole("menuitem", { name: "Changes and commits" }).click();
	await page.locator(".ch-sync").first().waitFor({ timeout: 30_000 });
	check((await page.locator(".ch-sync").first().innerText()).length > 0, `${name}: the Changes screen shows the push status`);
	check((await layoutProblems(page)).length === 0, `${name}: changes layout ${JSON.stringify(await layoutProblems(page))}`);

	// The agent profile: git identity and instructions for every agent.
	await page.goto("http://localhost:8080/?filter=all");
	await row.waitFor({ timeout: 60_000 });
	await settings(page, "agent-defaults");
	await page.getByLabel("Name", { exact: true }).waitFor({ timeout: 30_000 });
	const who = `Alice ${name}`;
	await page.getByLabel("Name", { exact: true }).fill(who);
	await page.getByLabel("Email", { exact: true }).fill("alice@example.com");
	await page.getByRole("button", { name: "Save", exact: true }).first().click();
	await page.getByText(`${who} <alice@example.com>`, { exact: true }).waitFor({ timeout: 30_000 });
	await page.getByRole("button", { name: "Edit Claude Code instructions" }).click();
	await page.getByLabel("Contents of CLAUDE.md").fill(`Written from ${name}.`);
	await page.getByRole("button", { name: "Save", exact: true }).click();
	await page.getByRole("button", { name: "Edit Claude Code instructions" }).waitFor({ timeout: 30_000 });
	check((await layoutProblems(page)).length === 0, `${name}: profile layout ${JSON.stringify(await layoutProblems(page))}`);
	await page.screenshot({ path: `${shots}/${name}-profile.png`, fullPage: true });
	// A reload stays on the section and reads it from the machine again.
	await page.reload();
	await page.getByRole("button", { name: "Edit Claude Code instructions" }).click();
	check((await page.getByLabel("Contents of CLAUDE.md").inputValue()) === `Written from ${name}.`, `${name}: CLAUDE.md is saved in the profile`);
	await settings(page, "agent-defaults");
	await page.getByLabel("Name", { exact: true }).waitFor({ timeout: 30_000 });
	check((await page.getByLabel("Name", { exact: true }).inputValue()) === who, `${name}: the git identity is saved on the machine`);

	// A reload keeps the sign-in.
	await page.goto("http://localhost:8080/?filter=all");
	await row.waitFor({ timeout: 60_000 });
	check(true, `${name}: the sign-in survives a reload`);
	await browser.close();
}

let current = null;
try {
	await run(chromium, { viewport: { width: 1280, height: 800 } }, "desktop-chromium");
	await run(webkit, devices["iPhone 15"], "iphone-webkit");
} catch (e) {
	failures.push(String(e));
	console.log("FAIL", e.message.split("\n")[0]);
	if (current) console.log("page text:", (await current.evaluate(() => document.body.innerText).catch(() => "?")).slice(0, 1500));
}
console.log(failures.length ? `${failures.length} failures` : "all browser checks passed");
process.exit(failures.length ? 1 : 0);
