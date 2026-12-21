// An agent's answer is Markdown the agent wrote, so it is untrusted: raw
// HTML in it is shown as text (html: false), and addresses that would run
// script are dropped (javascript:, vbscript:, file: and data: but images,
// SVG included: an image never runs script). No image loads from another
// server until the owner clicks it. Links open in a new tab that
// gets no handle on this page, and are never to a data: address.

import MarkdownIt from "markdown-it";
import { localRef } from "./artifact-ref.ts";

/** Addresses that would run script or load a document; of data: addresses, images (SVG too) are kept. */
const BAD = /^(vbscript|javascript|file|data):/;
const IMAGE_DATA = /^data:image\/(gif|png|jpeg|webp|svg\+xml);/;

/** What the renderer is given with each document: its own images, by path, as addresses. */
type Env = { files?: Map<string, string>; offline?: boolean };

/** A renderer; `linkify` turns bare addresses in the text into links. */
function renderer(linkify: boolean) {
	const r = new MarkdownIt({ html: false, linkify, typographer: false });
	r.validateLink = (url) => {
		const s = url.trim().toLowerCase();
		return !BAD.test(s) || IMAGE_DATA.test(s);
	};
	const linkOpen = r.renderer.rules.link_open ?? ((tokens, i, opts, _env, self) => self.renderToken(tokens, i, opts));
	r.renderer.rules.link_open = (tokens, i, opts, env, self) => {
		// An inline image is shown, never opened: browsers refuse data: pages anyway.
		if (/^data:/i.test(String(tokens[i].attrGet("href") ?? ""))) tokens[i].attrs = (tokens[i].attrs ?? []).filter(([k]) => k !== "href");
		tokens[i].attrSet("target", "_blank");
		tokens[i].attrSet("rel", "noopener noreferrer");
		return linkOpen(tokens, i, opts, env, self);
	};
	const image = r.renderer.rules.image ?? ((tokens, i, opts, _env, self) => self.renderToken(tokens, i, opts));
	r.renderer.rules.image = (tokens, i, opts, env, self) => {
		const e = env as Env | undefined;
		const t = tokens[i];
		const src = String(t.attrGet("src") ?? "");
		const path = localRef(src);
		const own = e?.files && path !== null ? e.files.get(path) : undefined;
		// A document's own image (`artifact.files`) shows from where the app keeps it; an image written into the text
		// itself (data:) shows as is: neither is fetched from anyone else.
		if (own) t.attrSet("src", own);
		else if (!/^data:image\//i.test(src)) {
			// Anything else would tell its server the owner's address and when they read it: it loads nothing, and an
			// https image (not offline) waits behind a button that shows it (`remoteImageClick`).
			t.attrs = (t.attrs ?? []).filter(([k]) => k !== "src");
			const button = e?.offline ? null : remoteImageButton(src, self.renderInlineAsText(t.children ?? [], opts, env));
			if (button) return button;
		}
		return image(tokens, i, opts, env, self);
	};
	return r;
}

const md = renderer(true);
// A bare agent's text: an address it wrote stays text, so nothing it wrote becomes a link by itself.
const plain = renderer(false);

/**
 * The answer as HTML that is safe to put in the page. `untrusted` (a bare agent's): bare addresses are not made links.
 * `files` (a document's): its own images by path, as the addresses to show them from.
 */
export function renderMarkdown(text: string, o: { untrusted?: boolean; files?: Map<string, string>; offline?: boolean } = {}): string {
	return (o.untrusted ? plain : md).render(text, { files: o.files, offline: o.offline } satisfies Env);
}

const PREVIEW_BLOCKS = 2;
const PREVIEW_CHARS = 160;

const escapeHtml = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/**
 * In place of an image on another server (`src`, an https address; anything else gives null): a button naming that
 * server, which shows the image when clicked (`remoteImageClick`).
 */
export function remoteImageButton(src: string, alt: string): string | null {
	if (!/^https:\/\//i.test(src)) return null;
	let host: string;
	try {
		host = new URL(src).host;
	} catch {
		return null;
	}
	return `<button type="button" class="remote-image" data-src="${escapeHtml(src)}" data-alt="${escapeHtml(alt)}">${escapeHtml(alt || "Image")} <span class="remote-image-from">from ${escapeHtml(host)}: show</span></button>`;
}

/**
 * A click on a remote image's button (`renderMarkdown`): the image it names, from an https address only, in its place.
 * Returns whether it was one. The app listens for it once on the whole page (`installRemoteImages`).
 */
export function remoteImageClick(target: Element, doc: Document = document): boolean {
	const b = target.closest("button.remote-image");
	const src = b?.getAttribute("data-src") ?? "";
	if (!b || !/^https:\/\//i.test(src)) return false;
	const img = doc.createElement("img");
	img.setAttribute("src", src);
	img.setAttribute("alt", b.getAttribute("data-alt") ?? "");
	img.setAttribute("referrerpolicy", "no-referrer");
	b.replaceWith(img);
	return true;
}

/** Shows a remote image when its button is clicked, anywhere in the app. */
export function installRemoteImages(doc: Document = document) {
	doc.addEventListener("click", (e) => {
		if (e.target instanceof Element && remoteImageClick(e.target, doc)) e.preventDefault();
	});
}

/** The answer's first blocks as one line of plain text, for a list. */
export function previewText(text: string): string {
	const pieces: string[] = [];
	for (const t of md.parse(text, {})) {
		if (pieces.length === PREVIEW_BLOCKS) break;
		const plain =
			t.type === "inline"
				? (t.children ?? []).map((c) => (c.type === "text" || c.type === "code_inline" ? c.content : c.type === "softbreak" || c.type === "hardbreak" ? " " : "")).join("")
				: t.type === "fence" || t.type === "code_block"
					? t.content
					: "";
		const line = plain.replace(/\s+/g, " ").trim();
		if (line) pieces.push(line);
	}
	const all = pieces.join(" · ");
	return all.length <= PREVIEW_CHARS ? all : `${all.slice(0, PREVIEW_CHARS - 1).trimEnd()}…`;
}
