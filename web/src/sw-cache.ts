// What the service worker keeps for offline starts: the app shell, never what
// a person viewed. Documents' images and files come over /ws/ and
// config.json names the machines; neither is ever kept.

/** The prefix of every cache the app makes, for clearing them all. */
export const CACHE_PREFIX = "dine-shell-";

/** Files of the shell outside /assets/, fixed by the build. */
const FIXED = new Set(["/manifest.webmanifest"]);

/**
 * The key a response is kept under, or null when it is not part of the shell:
 * the page itself (any navigation answered with HTML) under "/", the build's
 * hashed files under /assets/, its icons under /brand/.
 */
export function shellKey(url: URL, mode: RequestMode, contentType: string | null, origin: string): string | null {
	if (url.origin !== origin) return null;
	const path = url.pathname;
	if (mode === "navigate") return (contentType ?? "").startsWith("text/html") && !path.startsWith("/ws/") ? "/" : null;
	if (url.search) return null;
	if (path.startsWith("/assets/") || path.startsWith("/brand/") || FIXED.has(path)) return path;
	return null;
}

/** Removes every cache the app made (on sign-out). */
export async function clearShellCaches(store: CacheStorage | undefined = globalThis.caches): Promise<void> {
	if (!store) return;
	for (const k of await store.keys()) if (k.startsWith(CACHE_PREFIX)) await store.delete(k);
}
