// Draws the Mermaid diagrams of rendered Markdown in the browser (diagrams.ts
// says how they are shown). Mermaid is a separate chunk, fetched the first
// time a page has a diagram, so other pages load nothing more.

import { useEffect, useState } from "preact/hooks";
import type { MermaidConfig } from "mermaid";
import sansUrl from "./fonts/GoogleSans-Latin.woff2";
import { SANS, styledSvg, withDiagrams, type Draw } from "./diagrams";
import "./diagram.css";

/**
 * The hand-drawn style. securityLevel "strict" is on mermaid's `secure` list,
 * so an %%{init}%% directive in a diagram cannot change it. Mermaid 12 lays out
 * with ELK unless told otherwise; dagre keeps the look this style was drawn in.
 */
const CONFIG: MermaidConfig = {
	startOnLoad: false,
	securityLevel: "strict",
	look: "handDrawn",
	theme: "base",
	handDrawnSeed: 7,
	layout: "dagre",
	themeVariables: {
		fontFamily: `${SANS}, Helvetica Neue, Arial, sans-serif`,
		fontSize: "18px",
		background: "#F5F3FF",
		primaryColor: "#E0E7FF",
		primaryBorderColor: "#4338CA",
		primaryTextColor: "#312E81",
		lineColor: "#7C3AED",
		clusterBkg: "#FAF9FF",
		clusterBorder: "#C4B5FD",
		edgeLabelBackground: "#F5F3FF",
	},
	flowchart: { curve: "basis", padding: 18, useMaxWidth: false, htmlLabels: true },
	// A diagram is laid out in the live page, where an image or a CSS url() in a label would be fetched, telling its
	// server the reader's address: labels keep no images, media or style, and no %%{init}%% directive can change that
	// or bring CSS of its own (themeCSS, fonts, theme variables).
	dompurifyConfig: { FORBID_TAGS: ["style", "img", "image", "picture", "source", "video", "audio", "input"], FORBID_ATTR: ["style", "srcset", "background", "poster"] },
	secure: ["secure", "securityLevel", "startOnLoad", "maxTextSize", "suppressErrorRendering", "maxEdges", "dompurifyConfig", "themeCSS", "themeVariables", "fontFamily", "altFontFamily"],
};

/** A font file's bytes: esbuild gives its address relative to this script, not to the page. */
async function bytes(file: string): Promise<Uint8Array> {
	const r = await fetch(new URL(file, import.meta.url));
	if (!r.ok) throw new Error(`Could not load ${file}: ${r.status}`);
	return new Uint8Array(await r.arrayBuffer());
}

let ready: Promise<{ render: (id: string, src: string, into: Element) => Promise<{ svg: string }>; font: Uint8Array }> | null = null;

/** Mermaid, set up, with the font files to put in each drawing. */
function load() {
	ready ??= (async () => {
		const [{ default: mermaid }, font] = await Promise.all([
			import("mermaid"),
			bytes(sansUrl),
			// Mermaid sizes each box from its label as the page sets it: in the app's sans, as the image will.
			document.fonts.load(`400 18px "${SANS}"`),
			document.fonts.load(`500 18px "${SANS}"`),
		]);
		mermaid.initialize(CONFIG);
		return { render: (id: string, src: string, into: Element) => mermaid.render(id, src, into), font };
	})().catch((e) => {
		ready = null;
		throw e;
	});
	return ready;
}

/**
 * Mermaid writes its SVG as HTML (`<br>`, `<img ...>` in labels), which an
 * image, read as XML, refuses to show: parsed in an inert document, where
 * nothing loads or runs, and written out again as XML.
 */
function asXml(svg: string): string {
	const el = new DOMParser().parseFromString(svg, "text/html").body.querySelector("svg");
	if (!el) throw new Error("Mermaid drew no SVG");
	return new XMLSerializer().serializeToString(el);
}

let drawn = 0;
/**
 * Mermaid lays a drawing out in the page before writing it out (its labels
 * already sanitised, securityLevel "strict"): here in a node out of sight that
 * none of the app's styles reach (diagram.css), removed once it is done.
 */
const draw: Draw = async (src) => {
	const m = await load();
	const work = document.createElement("div");
	work.id = "dine-diagram-work";
	document.body.append(work);
	try {
		return styledSvg(asXml((await m.render(`dine-diagram-${++drawn}`, src, work)).svg), m.font);
	} finally {
		work.remove();
	}
};

// A click on a drawing shows it at its own size, another fits it to its panel again.
document.addEventListener("click", (e) => {
	const img = e.target instanceof Element ? e.target.closest(".run-answer .diagram img") : null;
	img?.parentElement?.classList.toggle("full");
});

/** `html` (renderMarkdown's) with its diagrams drawn once they are; `html` itself until then, or when `on` is false. */
export function useDiagrams(html: string, on = true): string {
	const [out, setOut] = useState<{ from: string; html: string } | null>(null);
	useEffect(() => {
		if (!on) return;
		let live = true;
		void withDiagrams(html, draw).then((h) => live && setOut({ from: html, html: h }));
		return () => void (live = false);
	}, [html, on]);
	return on && out?.from === html ? out.html : html;
}
