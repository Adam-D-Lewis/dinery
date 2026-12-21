// The images a document brought (`artifact.files`) and an image document
// itself, as addresses an <img> can show. Over the sign-in proxy's port
// dined serves each at its own address (crates/dine/src/artifact_http.rs,
// with a policy under which an SVG runs nothing); over iroh the app reads
// the bytes and shows a data: address. Either way only ever in an <img>,
// which runs no script: an SVG is never put into the page.

import { localRef } from "./artifact-ref.ts";
import { remoteImageButton } from "./markdown.ts";




/** The http(s) base under which the machine behind the WebSocket `ws` serves images: `wss://h/ws` gives `https://h/ws/`. */
export function filesBase(ws: string): string {
	const u = new URL(ws);
	u.protocol = u.protocol === "wss:" ? "https:" : "http:";
	u.search = "";
	u.hash = "";
	if (!u.pathname.endsWith("/")) u.pathname += "/";
	return u.href;
}

/** The address of image `path` of document `id` on `machine` (null: the document itself, an image). */
export function fileUrl(base: string, machine: string, id: string, path: string | null): string {
	const tail = path === null ? "" : `/${path.split("/").map(encodeSegment).join("/")}`;
	return `${base}artifacts/${id}${tail}?machine=${encodeURIComponent(machine)}`;
}

/** A path segment with every character but letters, digits and `-._~` percent-encoded. */
const encodeSegment = (s: string) => encodeURIComponent(s).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);

/** `bytes` as a data: address of type `media`. */
export function dataUrl(media: string, bytes: Uint8Array): string {
	let bin = "";
	for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
	return `data:${media};base64,${btoa(bin)}`;
}

/** Characters an address may have to be written into an attribute as is. */
const SAFE = /^[A-Za-z0-9+/=:;,._~%?&-]+$/;

/** An attribute's value as sanitised HTML writes it (double quotes, entities), as text. */
const unescape = (v: string) => v.replace(/&(amp|quot|lt|gt|#39|#x27);/g, (_, e: string) => ({ amp: "&", quot: '"', lt: "<", gt: ">", "#39": "'", "#x27": "'" })[e] ?? "");

/**
 * Sanitised HTML with the marks for its own images replaced by `urls` (path to address); a mark for any other is
 * dropped. An image on another server becomes a button that shows it on a click (`remoteImageButton`), so the
 * document cannot tell that server who reads it, or when.
 */
export function withFiles(html: string, urls: Map<string, string>): string {
	return html.replace(/<img\b([^>]*)>/g, (tag: string, attrs: string) => {
		const src = / src="([^"]*)"/.exec(attrs);
		if (!src) return tag;
		const mark = /^https:\/\/dine-file\.invalid\/(.*)$/.exec(src[1]);
		if (mark) {
			const path = localRef(mark[1]);
			const url = path && urls.get(path);
			const kept = attrs.replace(src[0], url && SAFE.test(url) ? ` src="${url.replace(/&/g, "&amp;")}"` : "");
			return `<img${kept}>`;
		}
		const alt = / alt="([^"]*)"/.exec(attrs)?.[1] ?? "";
		return remoteImageButton(unescape(src[1]), unescape(alt)) ?? tag;
	});
}
