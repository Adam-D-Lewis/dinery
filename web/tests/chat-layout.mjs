// The chat's layout check, run in CI: the orchestrator chat in the demo (?demo=agents), on a desktop (1440 and 1946 wide) and a
// phone (375 wide), light and dark, in each of its states (the setup, empty, a conversation, the orchestrator working,
// the actions menu, files in the box, the control plane restarting). It fails on:
// - text clipped by its box without an ellipsis, or spilling out of it; a short identifier broken across lines;
// - elements that overlap or touch (closer than 2px), and text flush against the edge of the box it sits in;
// - the page scrolling sideways, or content closer than 8px to the window's edge (the bottom too);
// - a missing icon (an icon-only button with no drawn icon, an empty icon);
// - text with contrast below WCAG AA (4.5:1, 3:1 for large text);
// - type off the app's scale: any size that is not one of its tokens, a message's text not at the body size and a line
//   height of about 1.5, a heading larger than the app's page title (a message's larger than a title), a page title of
//   the chat's own;
// - a head that is not one compact row of the page's bar (the agent's logo tile, its state, the model and account
//   pickers on one line on a desk; within 52px on a phone), or a coloured dot for the state;
// - an agent's card on a line with a message's words; text faded by a mask; a message column wider than 768px, not
//   centred, or not lined up with the text box;
// - a raw transport error on screen.
// Usage: node chat-layout.mjs <base-url> [out-dir]
// CHROMIUM=/path/to/chromium uses that browser instead of Playwright's own.
import { chromium } from "playwright";

const [base, out] = process.argv.slice(2);
const launch = process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {};
const variants = [
	{ name: "desktop-light", viewport: { width: 1440, height: 900 }, scheme: "light" },
	{ name: "desktop-dark", viewport: { width: 1440, height: 900 }, scheme: "dark" },
	{ name: "wide-light", viewport: { width: 1946, height: 1000 }, scheme: "light" },
	{ name: "wide-dark", viewport: { width: 1946, height: 1000 }, scheme: "dark" },
	{ name: "phone-light", viewport: { width: 375, height: 812 }, scheme: "light", touch: true },
	{ name: "phone-dark", viewport: { width: 375, height: 812 }, scheme: "dark", touch: true },
];

const box = (p) => p.locator("#chat-input");
const states = [
	{ name: "setup", url: "/chat?demo=agents&chat=new", ready: (p) => p.getByRole("button", { name: /Start orchestrator|^Start$/ }).waitFor() },
	{ name: "empty", url: "/chat?demo=agents&chat=empty", ready: (p) => box(p).waitFor() },
	{ name: "conversation", url: "/chat?demo=agents", ready: (p) => box(p).waitFor() },
	{
		name: "working",
		url: "/chat?demo=agents",
		ready: async (p) => {
			await box(p).fill("status?");
			await p.getByRole("button", { name: /^Send/ }).click();
			await p.locator(".chat-typing").waitFor();
		},
	},
	{
		name: "actions",
		url: "/chat?demo=agents",
		ready: async (p) => {
			await box(p).fill("");
			await box(p).pressSequentially("/");
			await p.getByRole("listbox").waitFor();
		},
	},
	{
		name: "restarting",
		url: "/chat?demo=agents",
		ready: async (p) => {
			await box(p).waitFor();
			await p.evaluate(() => (window.dineDemoChatDown = true));
			// A message sent meanwhile stays, said so, with Retry.
			await box(p).fill("are you there?");
			await p.getByRole("button", { name: /^Send/ }).click();
			await p
				.getByText(/^Not sent yet/)
				.waitFor({ timeout: 8000 })
				.catch(() => p.evaluate(() => (window.chatLayoutFault = "a message sent while the machine restarts shows no inline state with Retry")));
			// Longer than the chat may stay quiet about it.
			await p.waitForTimeout(23_000);
		},
	},
];

/** Every fault on the page, as sentences. Runs in the page. */
function faults() {
	const px = (n) => Math.round(n);
	const rgb = (c) => {
		const m = c.match(/[\d.]+/g)?.map(Number) ?? [0, 0, 0, 1];
		return { r: m[0], g: m[1], b: m[2], a: m[3] ?? 1 };
	};
	const bad = [];
	const root = document.querySelector("main.chat, .chat-setup")?.closest(".page-frame") ?? document.body;
	const name = (e) => `${e.tagName.toLowerCase()}${typeof e.className === "string" && e.className.trim() ? `.${e.className.trim().split(/\s+/).join(".")}` : ""}${e.textContent?.trim() ? ` "${e.textContent.trim().slice(0, 30)}"` : ""}`;
	// On screen: drawn, inside every box that clips it (a scrolled pane shows only its window), and not under a bar that
	// stays put (the page's content scrolls under its sticky action bar by design).
	const clipped = (e) => {
		const r = e.getBoundingClientRect();
		for (let x = e.parentElement; x; x = x.parentElement) {
			if (getComputedStyle(x).overflowY === "visible" && getComputedStyle(x).overflowX === "visible") continue;
			const c = x.getBoundingClientRect();
			if (r.bottom <= c.top + 1 || r.top >= c.bottom - 1 || r.right <= c.left + 1 || r.left >= c.right - 1) return true;
		}
		return false;
	};
	const underBar = (e) => {
		const r = e.getBoundingClientRect();
		const at = document.elementFromPoint(Math.min(innerWidth - 1, Math.max(0, r.left + r.width / 2)), Math.min(innerHeight - 1, Math.max(0, r.top + r.height / 2)));
		if (!at || e.contains(at) || at.contains(e)) return false;
		for (let x = at; x; x = x.parentElement) if (/sticky|fixed/.test(getComputedStyle(x).position) && !x.contains(e)) return true;
		return false;
	};
	const shown = (e) => {
		const r = e.getBoundingClientRect();
		// Text kept for screen readers only (clipped to a pixel) is not on screen.
		if (r.width <= 2 || r.height <= 2) return false;
		if (r.bottom <= 0 || r.top >= innerHeight) return false;
		return e.checkVisibility({ opacityProperty: true, visibilityProperty: true }) && !clipped(e) && !underBar(e);
	};
	// The shared header bar and sidebar have checks of their own (page-layout.mjs); this one is the chat's.
	const all = [...root.querySelectorAll("*")].filter((e) => shown(e) && !e.closest(".page-bar, #side-nav"));
	// The part of a box the eye can see: its rect less what the boxes that clip it hide.
	// For a box, the boxes around it clip it; for its text (`r` given), its own box does too (an ellipsis).
	const visible = (e, r) => {
		let { left, top, right, bottom } = r ?? e.getBoundingClientRect();
		for (let x = r ? e : e.parentElement; x; x = x.parentElement) {
			const cs = getComputedStyle(x);
			if (cs.overflowX === "visible" && cs.overflowY === "visible") continue;
			const c = x.getBoundingClientRect();
			left = Math.max(left, c.left);
			top = Math.max(top, c.top);
			right = Math.min(right, c.right);
			bottom = Math.min(bottom, c.bottom);
		}
		return new DOMRect(left, top, Math.max(0, right - left), Math.max(0, bottom - top));
	};
	// Whether more of the page (or the pane `e` is in) lies below: then what sits at the window's bottom is scrolled there.
	const moreBelow = (e) => {
		for (let x = e.parentElement; x; x = x.parentElement) {
			const cs = getComputedStyle(x);
			if (/auto|scroll/.test(cs.overflowY) && x.scrollHeight > x.clientHeight + 1) return x.scrollTop + x.clientHeight < x.scrollHeight - 1;
		}
		return scrollY + innerHeight < document.documentElement.scrollHeight - 1;
	};
	const ownText = (e) => [...e.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim());

	// Sideways scroll, and the window's own margins.
	if (document.documentElement.scrollWidth > innerWidth + 1) bad.push(`the page scrolls sideways by ${px(document.documentElement.scrollWidth - innerWidth)}px`);
	for (const e of all.filter(ownText)) {
		if (e.closest(".page-bar, #side-nav, [role=listbox], [role=menu], .cbx-pop")) continue;
		const range = document.createRange();
		range.selectNodeContents(e);
		// Text cut short with an ellipsis shows only as far as its box.
		const r = visible(e, range.getBoundingClientRect());
		if (r.width === 0) continue;
		if (r.right > innerWidth - 8 || r.left < 8) bad.push(`${name(e)} comes within 8px of the window's side (${px(r.left)}..${px(r.right)})`);
		if (r.bottom > innerHeight - 8 && r.top < innerHeight && !moreBelow(e)) bad.push(`${name(e)} comes within 8px of the window's bottom`);
	}

	// Icons keep the window's margin too.
	for (const e of all.filter((e) => e.matches("svg") && !e.closest("svg *, [role=listbox], [role=menu], .cbx-pop"))) {
		const r = visible(e);
		if (r.width > 0 && (r.right > innerWidth - 8 || r.left < 8)) bad.push(`an icon in ${name(e.parentElement)} comes within 8px of the window's side`);
	}

	// An ellipsis draws only in a block box: a flex or grid box's text sits in boxes of its own, cut bare.
	const ellipsis = (cs) => cs.textOverflow === "ellipsis" && !/flex|grid/.test(cs.display);

	// Text cut by a box around it that hides overflow (not a pane that scrolls). An ellipsis shows only where the box
	// holding the text is the one that cuts it; a box further out cuts it bare.
	for (const e of all.filter(ownText)) {
		const range = document.createRange();
		range.selectNodeContents(e);
		const t = range.getBoundingClientRect();
		if (t.width === 0) continue;
		for (let x = e; x && x !== root; x = x.parentElement) {
			const cs = getComputedStyle(x);
			if (!/hidden|clip|auto|scroll/.test(cs.overflowX + cs.overflowY)) continue;
			if (x !== e && /auto|scroll/.test(cs.overflowY)) break;
			const c = x.getBoundingClientRect();
			const out = Math.max(c.left - t.left, t.right - c.right, c.top - t.top, t.bottom - c.bottom);
			if (out <= 1) continue;
			if (!(x === e && ellipsis(cs))) bad.push(`${name(e)} is cut ${px(out)}px by ${x === e ? "its own box" : name(x)} with no ellipsis`);
			break;
		}
	}

	// Clipped or spilling text.
	for (const e of all.filter(ownText)) {
		const cs = getComputedStyle(e);
		const cut = e.scrollWidth - e.clientWidth;
		if (cut > 1 && cs.overflowX !== "visible" && !ellipsis(cs) && !/auto|scroll/.test(cs.overflowX)) bad.push(`${name(e)} is cut off by ${cut}px with no ellipsis`);
		if (cut > 1 && cs.overflowX === "visible" && cs.display !== "inline" && !e.matches("textarea, input")) bad.push(`${name(e)} spills ${cut}px out of its box`);
	}

	// A short identifier (an agent's id, a sandbox's, a credential's name) never breaks across lines.
	for (const e of all.filter((e) => e.matches("code, .chat-val, kbd, .ag-state, .chat-account-name, a") && !/\s/.test(e.textContent.trim()) && e.textContent.trim().length <= 40)) {
		if (e.getClientRects().length > 1) bad.push(`${name(e)} breaks across lines`);
	}

	// Overlap and touch, between boxes that neither holds the other: controls, text, icons and marks.
	const things = all.filter(
		(e) =>
			e.matches("button, a, input, textarea, select, h1, h2, h3, p, li, code, pre, img, svg, .kind-tile, .ag-state, .chat-bubble, .kbd, kbd, .chat-small, .chat-time") &&
			!e.closest("svg *") &&
			!(e.matches("svg") && e.closest("button, a, .kind-tile, .ag-state")),
	);
	const leaves = things.filter((e) => !things.some((o) => o !== e && e.contains(o) && !o.matches("svg")));
	const outsideMenus = leaves.filter((e) => !e.closest("[role=listbox], [role=menu], .cbx-pop, .page-bar, #side-nav"));
	// What the eye sees of each: its box when it draws one; else its text, or a borderless field's text area.
	const drawn = (e) => {
		const cs = getComputedStyle(e);
		return parseFloat(cs.borderTopWidth) + parseFloat(cs.borderLeftWidth) > 0 || rgb(cs.backgroundColor).a > 0 || cs.boxShadow !== "none";
	};
	const seen = (e) => {
		const r = visible(e);
		if (drawn(e) || e.matches("svg, img, .kind-tile")) return r;
		const cs = getComputedStyle(e);
		if (e.matches("textarea, input")) return new DOMRect(r.left + parseFloat(cs.paddingLeft), r.top + parseFloat(cs.paddingTop), r.width - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight), r.height - parseFloat(cs.paddingTop) - parseFloat(cs.paddingBottom));
		const range = document.createRange();
		range.selectNodeContents(e);
		const t = visible(e, range.getBoundingClientRect());
		return t.width > 0 ? t : r;
	};
	const rects = outsideMenus.map((e) => [e, seen(e)]);
	for (let i = 0; i < rects.length; i++) {
		for (let j = i + 1; j < rects.length; j++) {
			const [a, ra] = rects[i];
			const [b, rb] = rects[j];
			if (a.contains(b) || b.contains(a) || ra.width === 0 || rb.width === 0 || ra.height === 0 || rb.height === 0) continue;
			// Text in one flowing line (words around an inline link or code) is one run, not two boxes.
			const inline = (e) => getComputedStyle(e).display === "inline";
			if (inline(a) && inline(b)) continue;
			const gapX = Math.max(rb.left - ra.right, ra.left - rb.right);
			const gapY = Math.max(rb.top - ra.bottom, ra.top - rb.bottom);
			if (gapX < 0 && gapY < 0) bad.push(`${name(a)} overlaps ${name(b)}`);
			else if (Math.max(gapX, gapY) < 2 && Math.min(gapX, gapY) < 0) bad.push(`${name(a)} touches ${name(b)} (${px(Math.max(gapX, gapY))}px apart)`);
		}
	}

	// Text flush against the edge of a box drawn around it (a border or its own ground).
	// A ground of its own holds the text on all four sides; a border, on the sides it is drawn.
	for (const e of all.filter((e) => ownText(e) && !e.matches("textarea, input, kbd, .kbd, code, mark"))) {
		const cs = getComputedStyle(e);
		const own = rgb(cs.backgroundColor).a > 0 && cs.backgroundColor !== getComputedStyle(e.parentElement).backgroundColor;
		const sides = ["Top", "Right", "Bottom", "Left"].filter((side) => own || parseFloat(cs[`border${side}Width`]) > 0);
		if (!sides.length) continue;
		const range = document.createRange();
		range.selectNodeContents(e);
		const t = range.getBoundingClientRect();
		const r = e.getBoundingClientRect();
		const gap = { Top: t.top - r.top, Right: r.right - t.right, Bottom: r.bottom - t.bottom, Left: t.left - r.left };
		// The text's line box holds the glyphs' ascent and descent: 1px past it vertically is air; sideways, 4px.
		const tight = sides.filter((side) => gap[side] < (side === "Top" || side === "Bottom" ? 1 : 4));
		if (tight.length) bad.push(`${name(e)}'s text sits ${px(Math.min(...tight.map((side) => gap[side])))}px from its box's ${tight.join(", ").toLowerCase()} edge`);
	}

	// Missing icons.
	for (const b of all.filter((e) => e.matches("button, a") && !e.textContent.trim())) {
		const icon = b.querySelector("svg, img, .kind-tile, .spinner");
		if (!icon || icon.getBoundingClientRect().width < 4) bad.push(`${name(b)} (${b.getAttribute("aria-label") ?? "no name"}) shows no icon`);
	}
	for (const s of all.filter((e) => e.matches("svg") && !e.closest("svg *"))) {
		if (!s.querySelector("path, circle, rect, line, polyline, polygon, ellipse, use, image")) bad.push(`an empty icon in ${name(s.parentElement)}`);
	}

	// Contrast (WCAG AA) of every piece of text, on the ground it sits on.
	const lum = ({ r, g, b }) => {
		const f = (v) => ((v /= 255) <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
		return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
	};
	const over = (top, under) => ({ r: top.r * top.a + under.r * (1 - top.a), g: top.g * top.a + under.g * (1 - top.a), b: top.b * top.a + under.b * (1 - top.a), a: 1 });
	const groundOf = (e) => {
		const layers = [];
		for (let x = e; x; x = x.parentElement) {
			const c = rgb(getComputedStyle(x).backgroundColor);
			if (c.a > 0) layers.push(c);
			if (c.a >= 1) break;
		}
		let g = { r: 255, g: 255, b: 255, a: 1 };
		if (!layers.length || layers.at(-1).a < 1) g = rgb(getComputedStyle(document.body).backgroundColor);
		for (const l of layers.reverse()) g = over(l, g);
		return g;
	};
	for (const e of all.filter(ownText)) {
		if (e.closest("button:disabled, [aria-disabled=true]")) continue;
		const cs = getComputedStyle(e);
		let opacity = 1;
		for (let x = e; x; x = x.parentElement) opacity *= parseFloat(getComputedStyle(x).opacity);
		const bg = groundOf(e);
		const fg = over({ ...rgb(cs.color), a: rgb(cs.color).a * opacity }, bg);
		const [hi, lo] = [lum(fg), lum(bg)].sort((x, y) => y - x);
		const ratio = (hi + 0.05) / (lo + 0.05);
		const size = parseFloat(cs.fontSize);
		const large = size >= 24 || (size >= 18.66 && parseInt(cs.fontWeight) >= 700);
		if (ratio < (large ? 3 : 4.5)) bad.push(`${name(e)} has contrast ${ratio.toFixed(2)}:1, below AA`);
	}

	// The chat's own defects.
	const chat = document.querySelector("main.chat");
	if (chat) {
		const token = (t) => parseFloat(getComputedStyle(document.documentElement).getPropertyValue(t));
		const sizes = ["--fs-2xs", "--fs-xs", "--fs-sm", "--fs-md", "--fs-input", "--fs-lg", "--fs-xl", "--fs-2xl", "--fs-3xl"].map(token);
		const body = token("--fs-md");
		const title = token("--fs-3xl");
		const words = all.filter((e) => ownText(e) && chat.contains(e) && !e.closest("[role=listbox], [role=menu], .cbx-pop"));

		// Type: every size one of the app's, the messages at its body size and line height, as a chat app's (15 to 16px, 1.5).
		for (const e of words) {
			const size = parseFloat(getComputedStyle(e).fontSize);
			if (!sizes.some((t) => Math.abs(t - size) < 0.01)) bad.push(`${name(e)} is ${size}px, not one of the app's type sizes (${sizes.join(", ")})`);
		}
		for (const e of chat.querySelectorAll(".chat-answer :is(p, li), .chat-bubble")) {
			if (!shown(e)) continue;
			const cs = getComputedStyle(e);
			const size = parseFloat(cs.fontSize);
			const lh = parseFloat(cs.lineHeight) / size;
			if (Math.abs(size - body) > 0.01) bad.push(`${name(e)}: a message's text is ${size}px, not the app's body size (${body}px)`);
			if (!(lh >= 1.4 && lh <= 1.6)) bad.push(`${name(e)}: a message's line height is ${lh.toFixed(2)}, not about 1.5`);
		}

		// Headings: none larger than the app's page title; in a message none larger than a title (--fs-lg); and no page
		// title of the chat's own, since the bar names the page.
		for (const h of chat.querySelectorAll("h1, h2, h3, h4, h5, h6")) {
			if (!shown(h)) continue;
			const size = parseFloat(getComputedStyle(h).fontSize);
			if (size > title + 0.01) bad.push(`${name(h)} is ${size}px, larger than the app's page title (${title}px)`);
			if (h.closest(".chat-answer") && size > token("--fs-lg") + 0.01) bad.push(`${name(h)} in a message is ${size}px, larger than a title (${token("--fs-lg")}px)`);
			if (h.matches("h1")) bad.push(`${name(h)}: a page title beside the chat, which the bar already names`);
		}

		// The head: the orchestrator's logo tile, its state and the model and account pickers, in one row of the page's bar.
		const bar = document.querySelector(".page-bar");
		const parts = [bar?.querySelector(".kind-tile"), bar?.querySelector(".glyph"), ...(bar?.querySelectorAll(".mp-switch, .chat-account") ?? [])];
		if (parts.length < 4 || parts.some((p) => !p || !shown(p))) bad.push("the chat's head is not in the page's bar: its logo tile, state, model and account pickers are not all there");
		else {
			const rs = parts.map((p) => p.getBoundingClientRect());
			const top = Math.min(...rs.map((r) => r.top));
			const bottom = Math.max(...rs.map((r) => r.bottom));
			// A desk: every part on one line (their middles within 4px). A phone's bar may stack the pickers under the name.
			const mids = rs.map((r) => (r.top + r.bottom) / 2);
			if (innerWidth > 760 && Math.max(...mids) - Math.min(...mids) > 4) bad.push(`the chat's head is not one row: its parts' middles span ${px(Math.max(...mids) - Math.min(...mids))}px`);
			if (bottom - top > 52) bad.push(`the chat's head is not one compact row: ${px(bottom - top)}px tall`);
		}
		if (bar && document.querySelector(".chat-dot")) bad.push("the orchestrator shows as a coloured dot, not the agents' state mark");

		// An agent named in a message: a card of its own, never on a line with the message's words.
		for (const ref of chat.querySelectorAll(".chat-answer :is(.agent-chip, .agent-card)")) {
			const r = ref.getBoundingClientRect();
			const answer = ref.closest(".chat-answer");
			const walk = document.createTreeWalker(answer, NodeFilter.SHOW_TEXT);
			for (let n = walk.nextNode(); n; n = walk.nextNode()) {
				if (!n.textContent.trim() || ref.contains(n)) continue;
				const range = document.createRange();
				range.selectNodeContents(n);
				const hit = [...range.getClientRects()].find((t) => t.width > 0 && Math.min(t.bottom, r.bottom) - Math.max(t.top, r.top) > 2);
				if (hit) {
					bad.push(`an agent's card ${name(ref)} shares a line with the message's words "${n.textContent.trim().slice(0, 30)}"`);
					break;
				}
			}
		}

		// Nothing fades the messages: text under a mask has no contrast anyone can rely on.
		for (const x of [chat, ...chat.querySelectorAll("*")]) {
			const m = getComputedStyle(x).maskImage;
			if (m && m !== "none" && !x.matches("textarea") && words.some((e) => x.contains(e))) bad.push(`text fades under the mask of ${x.tagName.toLowerCase()}.${[...x.classList].join(".")}`);
		}

		// One readable column, 720 to 768px at most, centred in the panel; the text box lines up with it.
		const col = chat.querySelector(".chat-col");
		const pane = col?.parentElement;
		if (col && shown(col)) {
			const c = col.getBoundingClientRect();
			const p = pane.getBoundingClientRect();
			if (c.width > 768.5) bad.push(`the messages' column is ${px(c.width)}px wide, wider than a reading column (768px)`);
			if (Math.abs(c.left - p.left - (p.right - c.right)) > 2) bad.push(`the messages' column is not centred (${px(c.left - p.left)}px left, ${px(p.right - c.right)}px right)`);
			const box = chat.querySelector(".chat-box")?.getBoundingClientRect();
			if (box && (Math.abs(box.left - c.left) > 1 || Math.abs(box.right - c.right) > 1)) bad.push(`the text box (${px(box.left)}..${px(box.right)}) does not line up with the messages (${px(c.left)}..${px(c.right)})`);
		}
	}
	if (/closed before reply|Reconnecting:/.test(document.body.innerText)) bad.push("a raw transport error is on screen");
	if (window.chatLayoutFault) bad.push(window.chatLayoutFault);
	return [...new Set(bad)];
}

const failures = [];
const browser = await chromium.launch(launch);
for (const v of variants) {
	const ctx = await browser.newContext({ viewport: v.viewport, colorScheme: v.scheme, isMobile: !!v.touch, hasTouch: !!v.touch, serviceWorkers: "block" });
	await ctx.addInitScript((s) => {
		try {
			localStorage.setItem("dine.theme", s);
			localStorage.removeItem("dine.chat.draft");
		} catch {}
	}, v.scheme);
	for (const s of states) {
		const page = await ctx.newPage();
		page.on("pageerror", (e) => failures.push(`${v.name} ${s.name}: page error ${e.message}`));
		await page.goto(`${base}${s.url}`);
		await s.ready(page);
		// The pointer leaves what it clicked: no hover look in the picture.
		await page.mouse.move(1, 1);
		await page.waitForTimeout(600);
		await page.evaluate(() => Promise.all(document.getAnimations().filter((a) => a.effect?.getComputedTiming().iterations !== Infinity).map((a) => a.finished.catch(() => {}))));
		const bad = await page.evaluate(faults);
		if (out) await page.screenshot({ path: `${out}/${v.name}-${s.name}.png` });
		for (const b of bad) failures.push(`${v.name} ${s.name}: ${b}`);
		console.log(`${bad.length ? "FAIL" : "ok  "} ${v.name} ${s.name}${bad.length ? `\n  ${bad.join("\n  ")}` : ""}`);
		await page.close();
	}
	await ctx.close();
}
await browser.close();
if (failures.length) {
	console.error(`\n${failures.length} chat layout fault(s)`);
	process.exit(1);
}
