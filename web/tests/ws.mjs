// The web app over dined's LAN-open WebSocket, no sign-in: a real dined
// with a second machine in its fleet, the built app with `websocket` in
// config.json, Chromium and iPhone WebKit.
// Usage: node ws.mjs <app-url> <machine-name> <other-machine-name> <screenshot-dir>
import { chromium, webkit, devices } from "playwright";

const [app, machine, other, shots] = process.argv.slice(2);
const failures = [];
const check = (ok, msg) => {
	if (!ok) failures.push(msg);
	console.log(`${ok ? "ok  " : "FAIL"} ${msg}`);
};

for (const [type, device, name] of [
	[chromium, { viewport: { width: 1280, height: 800 } }, "desktop-chromium"],
	[webkit, devices["iPhone 15"], "iphone-webkit"],
]) {
	const browser = await type.launch();
	// As the sign-in proxy does: dined refuses a connection without it.
	const extraHTTPHeaders = { "X-Dine-Proxy-Secret": process.env.DINE_LAN_PROXY_SECRET ?? "" };
	const page = await (await browser.newContext({ ...device, extraHTTPHeaders })).newPage();
	page.on("pageerror", (e) => console.log(`[${name}] page error: ${e.message}`));
	try {
		await page.goto(app);
		await page.getByText("No agents on your machines yet").waitFor({ timeout: 30_000 });
		check(true, `${name}: the agent list loads over the WebSocket with no sign-in, for both machines`);
		check((await page.locator(".signin-screen").count()) === 0, `${name}: no sign-in screen`);
		await page.screenshot({ path: `${shots}/${name}-ws-empty.png` });
		await page.getByRole("button", { name: "Profile" }).click();
		await page.getByRole("heading", { name: "Devices" }).waitFor({ timeout: 30_000 });
		await page.locator(".id-who strong").waitFor({ timeout: 30_000 });
		check(true, `${name}: a request (the profile) answers over the WebSocket`);
		await page.reload();
		await page.getByRole("heading", { name: "Devices" }).waitFor({ timeout: 30_000 });
		await page.evaluate(() => dispatchEvent(new CustomEvent("dine:go", { detail: { view: { name: "list" }, replace: false } })));
		await page.getByText("No agents on your machines yet").waitFor({ timeout: 30_000 });
		check(true, `${name}: a reload stays on Profile and reconnects`);
		await page.getByRole("button", { name: "Start an agent" }).click();
		const picker = page.getByRole("radiogroup", { name: "Machine" });
		for (const m of [machine, other]) {
			const chip = picker.getByRole("radio", { name: m, exact: true });
			await chip.waitFor({ timeout: 30_000 });
			await page.waitForFunction((el) => el.getAttribute("aria-disabled") !== "true", await chip.elementHandle(), { timeout: 30_000 });
		}
		check(true, `${name}: New agent offers ${machine} and ${other}, both online`);
	} catch (e) {
		check(false, `${name}: ${String(e).split("\n")[0]}`);
		await page.screenshot({ path: `${shots}/${name}-ws-failure.png` }).catch(() => {});
	}
	await browser.close();
}
console.log(failures.length ? `${failures.length} failures` : "all WebSocket browser checks passed");
process.exit(failures.length ? 1 : 0);
