// A run's result as one HTML file to keep or send: the answer with the run's
// facts, styled like the app's run page, with nothing loaded from anywhere
// and no script allowed to run (its policy forbids every script).

const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/** The app's type scale and colours, as literal values: the file has no app around it. */
const CSS = `
:root { color-scheme: light dark; --ink: #14181d; --ink-3: #5d6570; --canvas: #f6f7f5; --line: #d3d8d1; --code: #ffffff; --accent: #2d4fc0; }
@media (prefers-color-scheme: dark) { :root { --ink: #eef0f1; --ink-3: #939ba5; --canvas: #0d1013; --line: #2c333a; --code: #161a1f; --accent: #a3b6ff; } }
* { box-sizing: border-box; }
body { margin: 0; background: var(--canvas); color: var(--ink); font: 400 15px/1.6 "Google Sans", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; }
main { max-width: 72ch; margin: 0 auto; padding: 32px 16px 64px; }
header h1 { font-size: 28px; line-height: 1.25; font-weight: 600; margin: 0 0 16px; }
dl { display: flex; flex-wrap: wrap; gap: 8px 24px; margin: 0 0 24px; padding-bottom: 16px; border-bottom: 1px solid var(--line); }
dt { font-size: 12px; color: var(--ink-3); }
dd { margin: 0; font-size: 14px; overflow-wrap: anywhere; }
article h1, article h2, article h3, article h4 { font-weight: 600; line-height: 1.3; margin: 1.6em 0 0.5em; }
article h1 { font-size: 20px; } article h2 { font-size: 17px; } article h3, article h4 { font-size: 15px; }
article > :first-child { margin-top: 0; }
article p, article ul, article ol, article pre, article table, article blockquote { margin: 0 0 1em; }
article a { color: var(--accent); } article a:not([href]) { color: inherit; text-decoration: none; }
article code { font: 13px/1.5 "Cascadia Code", ui-monospace, Menlo, monospace; background: var(--code); padding: 1px 4px; border-radius: 4px; }
article pre { background: var(--code); border: 1px solid var(--line); padding: 12px; border-radius: 8px; overflow-x: auto; }
article pre code { padding: 0; background: none; }
article table { border-collapse: collapse; display: block; overflow-x: auto; }
article th, article td { border: 1px solid var(--line); padding: 6px 10px; text-align: left; }
article th { font-weight: 600; }
article blockquote { border-left: 3px solid var(--line); padding-left: 12px; color: var(--ink-3); }
article img { max-width: 100%; }
article hr { border: 0; border-top: 1px solid var(--line); }
.diagram { margin: 0 0 1em; padding: 16px; background: #F5F3FF; border-radius: 12px; overflow-x: auto; }
.diagram img { display: block; margin: 0 auto; max-width: 100%; height: auto; }
.diagram-error { color: #B91C1C; font-size: 13px; }
`;

/** A whole HTML file of a run: `body` is the answer already rendered safe (markdown.ts). */
export function runDocument(r: { title: string; facts: [string, string][]; body: string }): string {
	const facts = r.facts.map(([k, v]) => `<div><dt>${esc(k)}</dt><dd>${esc(v)}</dd></div>`).join("");
	return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src https: data:">
<title>${esc(r.title)}</title>
<style>${CSS}</style>
</head>
<body>
<main>
<header><h1>${esc(r.title)}</h1><dl>${facts}</dl></header>
<article>
${r.body}
</article>
</main>
</body>
</html>
`;
}
