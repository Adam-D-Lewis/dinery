// Service worker: keeps the app shell available offline. Agent data never
// passes through here; it travels over the encrypted iroh connection. Only
// the shell is kept (`shellKey`): never a document's images, files or
// config.json, and each build starts a cache of its own, deleting the rest.
import { CACHE_PREFIX, shellKey } from "./sw-cache";

const sw = self as unknown as ServiceWorkerGlobalScope;

declare const __DINE_BUILD__: string;
const CACHE = `${CACHE_PREFIX}${__DINE_BUILD__}`;

sw.addEventListener("install", () => void sw.skipWaiting());
sw.addEventListener("activate", (e) =>
	e.waitUntil(
		(async () => {
			// Caches of other builds, and the one that kept every page's images before.
			for (const k of await caches.keys()) if (k.startsWith(CACHE_PREFIX) && k !== CACHE) await caches.delete(k);
			await sw.clients.claim();
		})(),
	),
);

sw.addEventListener("fetch", (e) => {
	const url = new URL(e.request.url);
	if (e.request.method !== "GET" || url.origin !== sw.location.origin) return;
	const mode = e.request.mode;
	// Network first so a new build shows up at once; the cache covers offline starts.
	e.respondWith(
		fetch(e.request)
			.then((r) => {
				const key = r.ok ? shellKey(url, mode, r.headers.get("content-type"), sw.location.origin) : null;
				if (key) {
					const copy = r.clone();
					void caches.open(CACHE).then((c) => c.put(key, copy));
				}
				return r;
			})
			.catch(async () => {
				const key = mode === "navigate" ? "/" : shellKey(url, mode, null, sw.location.origin);
				return (key && (await caches.open(CACHE).then((c) => c.match(key)))) || Response.error();
			}),
	);
});

// Notifications from dined: the payload was encrypted to this browser and
// holds only a title, a line of text and where in the app it points.
sw.addEventListener("push", (e) => {
	let m: { title?: string; body?: string; machine?: string; agent?: string; link?: string } = {};
	try {
		m = e.data?.json() ?? {};
	} catch {}
	e.waitUntil(sw.registration.showNotification(m.title ?? "dine", { body: m.body ?? "", tag: m.link ?? m.agent, data: m, icon: "/brand/icon-192.png" }));
});

/** An app path from a notification, kept on this app's own origin. */
const appPath = (link: unknown): string | null => (typeof link === "string" && /^\/(?![/\\])/.test(link) ? link.slice(1) : null);

sw.addEventListener("notificationclick", (e) => {
	e.notification.close();
	const d = e.notification.data ?? {};
	const path = appPath(d.link);
	const url = new URL(path ?? `./#agent=${encodeURIComponent(d.machine ?? "")}:${encodeURIComponent(d.agent ?? "")}`, sw.registration.scope).href;
	e.waitUntil(
		sw.clients.matchAll({ type: "window" }).then(async (list) => {
			for (const c of list) {
				await c.navigate(url).catch(() => {});
				return c.focus();
			}
			return sw.clients.openWindow(url);
		}),
	);
});
