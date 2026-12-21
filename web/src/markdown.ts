// An agent's answer is Markdown the agent wrote, so it is untrusted: raw
// HTML in it is shown as text (html: false), and addresses that would run
// script are dropped (javascript:, vbscript:, file: and data: but images,
// SVG included: an image never runs script). Links open in a new tab that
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
		const files = (env as Env | undefined)?.files;
		const t = tokens[i];
		// Offline: nothing is fetched from anywhere to show it, so a text cannot tell anyone it was opened.
		if ((env as Env | undefined)?.offline && !/^data:image\//i.test(String(t.attrGet("src") ?? ""))) t.attrs = (t.attrs ?? []).filter(([k]) => k !== "src");
		const path = localRef(String(t.attrGet("src") ?? ""));
		// In a document, its own image (`artifact.files`) is shown from where the app keeps it; else only https: and data: images
		// load: not one from the app's own origin, nor plain http.
		if (files) {
			const url = path !== null ? files.get(path) : /^(https:|data:image\/)/i.test(String(t.attrGet("src") ?? "")) ? String(t.attrGet("src")) : undefined;
			if (url) t.attrSet("src", url);
			else t.attrs = (t.attrs ?? []).filter(([k]) => k !== "src");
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
