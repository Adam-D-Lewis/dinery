// Links in a terminal's output: web addresses an agent prints (a PR, a docs page, a dev server's
// http://localhost:5173) and OSC 8 hyperlinks. Only http and https ever open.

export interface FoundLink {
	url: string;
	/** Index of its first character in the text. */
	start: number;
	/** Index just past its last character. */
	end: number;
}

const URL_RE = /https?:\/\/[^\s"'<>`]+/g;
const TRAILING = /[.,;:!?'"]$/;
const PAIRS: Record<string, string> = { ")": "(", "]": "[", "}": "{" };

const count = (s: string, c: string) => s.split(c).length - 1;

/** Drops punctuation that ends the sentence, and a closing bracket the address does not open. */
function trim(url: string): string {
	for (;;) {
		const last = url.at(-1) ?? "";
		if (TRAILING.test(last)) url = url.slice(0, -1);
		else if (last in PAIRS && count(url, last) > count(url, PAIRS[last])) url = url.slice(0, -1);
		else return url;
	}
}

/** Every http(s) address in `text`, where it starts and ends. */
export function findLinks(text: string): FoundLink[] {
	const out: FoundLink[] = [];
	for (const m of text.matchAll(URL_RE)) {
		const url = trim(m[0]);
		if (!/^https?:\/\/[^/?#]+/.test(url)) continue;
		out.push({ url, start: m.index, end: m.index + url.length });
	}
	return out;
}

/** The link covering character `i` of `text`, if any. */
export const linkAt = (text: string, i: number): FoundLink | null => findLinks(text).find((l) => i >= l.start && i < l.end) ?? null;

export type LinkTarget = { kind: "preview"; port: number } | { kind: "artifact"; id: string } | { kind: "web"; url: string };

const LOCAL = new Set(["localhost", "127.0.0.1", "0.0.0.0", "[::1]", "[::]"]);
/** A published document's page: `/artifacts/<id>`, under whatever base the app is served at. */
const ARTIFACT = /\/artifacts\/([0-9a-f]{16})\/?$/;

/** A private (RFC 1918) or tailnet (100.64.0.0/10) IPv4 address: where `dine lan-app on` serves the app. */
function privateV4(host: string): boolean {
	const m = /^(\d{1,3})\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/.exec(host);
	if (!m) return false;
	const [a, b] = [Number(m[1]), Number(m[2])];
	return a === 10 || (a === 172 && b >= 16 && b < 32) || (a === 192 && b === 168) || (a === 100 && b >= 64 && b < 128);
}

/** Where a tapped link goes. A published document's page (what `dine artifact publish` prints) on an address the app
 * may be served at (this machine, its private network, or `here`, the app's own origin) opens that page in the app;
 * any other local address is the sandbox's own server, opened as its preview; any other http(s) address opens in the
 * browser. Anything else (javascript:, file:, ...) opens nothing. */
export function linkTarget(url: string, here: string): LinkTarget | null {
	let u: URL;
	try {
		u = new URL(url);
	} catch {
		return null;
	}
	if (u.protocol !== "http:" && u.protocol !== "https:") return null;
	const doc = ARTIFACT.exec(u.pathname);
	if (doc && (LOCAL.has(u.hostname) || privateV4(u.hostname) || u.origin === here)) return { kind: "artifact", id: doc[1] };
	if (LOCAL.has(u.hostname)) return { kind: "preview", port: u.port ? Number(u.port) : u.protocol === "https:" ? 443 : 80 };
	return { kind: "web", url: u.href };
}

/** The address an OSC 8 sequence (`params;uri`) opens a link to, or null when it closes one. */
export function parseOsc8(data: string): string | null {
	const i = data.indexOf(";");
	const uri = i < 0 ? "" : data.slice(i + 1);
	return uri === "" ? null : uri;
}
