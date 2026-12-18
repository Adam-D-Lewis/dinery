// Captures every screen on iPhone and desktop, light and dark.
// Usage: node screens.mjs <out-dir> <sign-in-dir>
// <sign-in-dir> holds config-a.json and config-c.json from `dine web-config`
// on the machine with agents and on the empty one, and receives the devices
// to add (see signin.mjs).
import { chromium, webkit, devices } from "playwright";
import { addDevice, useMachineConfig } from "./signin.mjs";
import { settings } from "./settings-nav.mjs";

const [out, signin] = process.argv.slice(2);

const variants = [
	{ name: "iphone-light", type: webkit, device: devices["iPhone 15"], scheme: "light" },
	{ name: "iphone-dark", type: webkit, device: devices["iPhone 15"], scheme: "dark" },
	{ name: "desktop-light", type: chromium, device: { viewport: { width: 1280, height: 860 } }, scheme: "light" },
	{ name: "desktop-dark", type: chromium, device: { viewport: { width: 1280, height: 860 } }, scheme: "dark" },
];

async function shot(page, v, screen, full = false) {
	await page.waitForTimeout(400);
	await page.screenshot({ path: `${out}/${v.name}-${screen}.png`, fullPage: full });
	console.log(`ok ${v.name} ${screen}`);
}

for (const [i, v] of variants.entries()) {
	const browser = await v.type.launch();
	// No service worker: a cached config.json would bypass the test machines routed in below.
	const ctx = await browser.newContext({ ...v.device, colorScheme: v.scheme, serviceWorkers: "block" });
	await useMachineConfig(ctx, `${signin}/config-a.json`);
	const page = await ctx.newPage();
	page.on("pageerror", (e) => console.log(`[${v.name}] page error: ${e.message}`));
	try {
		// The screen when dine cannot start.
		await page.goto("http://localhost:8080/?filter=all");
		await page.locator("[data-device-key]").waitFor();
		// Without the service worker, so the cached copy cannot stand in.
		const errCtx = await browser.newContext({ ...v.device, colorScheme: v.scheme, serviceWorkers: "block" });
		const errPage = await errCtx.newPage();
		await errPage.route("**/dine_web_bg*.wasm", (r) => r.abort());
		await errPage.goto("http://localhost:8080/?filter=all");
		await errPage.getByText("dine could not start").waitFor();
		await shot(errPage, v, "error");
		await errCtx.close();

		// The empty list, on a machine without agents.
		const emptyCtx = await browser.newContext({ ...v.device, colorScheme: v.scheme, serviceWorkers: "block" });
		await useMachineConfig(emptyCtx, `${signin}/config-c.json`);
		const ep = await emptyCtx.newPage();
		await ep.goto("http://localhost:8080/?filter=all");
		await ep.locator("[data-device-key]").waitFor();
		await addDevice(ep, signin, "c", `${v.name}-empty`);
		await ep.getByText("No agents on studio yet").waitFor({ timeout: 60_000 });
		await shot(ep, v, "empty");
		await emptyCtx.close();

		await addDevice(page, signin, "a", v.name, () => shot(page, v, "signin"));
		await page.locator("[data-agent]").first().waitFor({ timeout: 60_000 });
		await page.locator(".needs-band").waitFor({ timeout: 60_000 });

		// Start an agent from the app once, to capture the live boot checklist.
		if (i === 0) {
			await page.getByRole("button", { name: "New agent" }).click();
			await page.getByLabel("Repository").fill("https://github.com/octocat/Spoon-Knife");
			await page.getByLabel("Prompt").fill("Write release notes for the next version");
			await page.getByRole("button", { name: "Start agent" }).click();
			await page.getByText("Setting up the sandbox").waitFor();
			await page.waitForTimeout(1500);
			await shot(page, v, "boot");
			await page.locator(".term-screen").waitFor({ timeout: 120_000 });
			await page.getByRole("button", { name: "Back to agents" }).click();
		}
		await page.locator('[data-link="offline"]').waitFor({ timeout: 60_000 }).catch(() => console.log(`[${v.name}] machine-b never showed offline`));
		await shot(page, v, "agents");

		// The New agent form, filled in.
		await page.getByRole("button", { name: "New agent" }).click();
		await page.getByLabel("Repository").fill("https://github.com/octocat/Hello-World");
		await page.getByLabel("Prompt").fill("Add a CONTRIBUTING guide and link it from the README");
		await page.getByLabel("Credentials").waitFor({ timeout: 30_000 });
		await shot(page, v, "new-agent");
		await page.locator(".page-back").click();
		// The form has unsaved text: leaving asks first.
		await page.getByRole("button", { name: "Discard changes" }).click();

		// The agent that needs you, in its terminal. The Claude agent started
		// above has a fake token and comes to need you too.
		await page.locator(".needs-band [data-agent]", { hasText: "Refactor the greeting" }).click();
		await page.waitForFunction(() => document.querySelector(".xterm-rows")?.textContent.includes("pull request"), null, { timeout: 30_000 });
		await shot(page, v, "terminal");
		await page.getByRole("button", { name: "More" }).click();
		await shot(page, v, "terminal-menu");

		await page.getByRole("menuitem", { name: "Sandbox settings" }).click();
		await page.getByRole("heading", { name: "Network" }).waitFor();
		await shot(page, v, "settings", true);
		await page.locator(".page-back").click();

		// What the agent changed, and one file's diff.
		await page.getByRole("button", { name: "More" }).click();
		await page.getByRole("menuitem", { name: "Changes and commits" }).click();
		await page.locator("[data-file]").first().waitFor({ timeout: 30_000 });
		await shot(page, v, "changes", true);
		await page.locator('[data-file="README"]').click();
		await page.locator(".ch-code").waitFor({ timeout: 30_000 });
		await shot(page, v, "diff");
		await page.locator(".page-back").click();
		await page.locator(".page-back").click();

		// The agent profile, and its CLAUDE.md editor.
		await page.getByRole("button", { name: "Back to agents" }).click();
		await settings(page, "agent-defaults");
		await page.getByRole("button", { name: "Edit Claude Code instructions" }).waitFor({ timeout: 30_000 });
		await shot(page, v, "profile", true);
		await page.getByRole("button", { name: "Edit Claude Code instructions" }).click();
		await shot(page, v, "profile-editor");
		await page.locator(".page-back").click();
		await page.locator(".brand-home").click();
		await page.locator(".needs-band [data-agent]", { hasText: "Refactor the greeting" }).click();

		await page.getByRole("button", { name: "More" }).click();
		await page.getByRole("menuitem", { name: "Browser" }).click();
		await page.getByTestId("screen").waitFor({ timeout: 90_000 });
		await page.getByLabel("Address").fill("https://example.com");
		await page.getByRole("button", { name: "Go" }).click();
		await page.locator(".page-bar-note", { hasText: "Example Domain" }).waitFor({ timeout: 30_000 });
		await page.waitForTimeout(800);
		await shot(page, v, "browser");
	} catch (e) {
		console.log(`FAIL ${v.name}: ${String(e).split("\n")[0]}`);
		await page.screenshot({ path: `${out}/${v.name}-failure.png` }).catch(() => {});
	}
	await browser.close();
}
