// Serves the built app (web/dist) as dined does for a browser check: each file at its path, and the app's own page
// for every other address (/chat, /a/...), on 127.0.0.1. Node's own modules only.
// Usage: node serve-dist.mjs <dist-dir> <port>
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { extname, join, normalize, resolve } from "node:path";

const [dir, port] = process.argv.slice(2);
const root = resolve(dir);
const TYPES = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".json": "application/json", ".wasm": "application/wasm", ".svg": "image/svg+xml", ".png": "image/png", ".woff2": "font/woff2", ".webmanifest": "application/manifest+json" };

createServer(async (req, res) => {
	const path = normalize(decodeURIComponent(new URL(req.url, "http://x").pathname));
	const file = join(root, path);
	const inside = file.startsWith(root);
	try {
		if (!inside) throw new Error("outside");
		const body = await readFile(file);
		res.writeHead(200, { "content-type": TYPES[extname(file)] ?? "application/octet-stream" });
		res.end(body);
	} catch {
		res.writeHead(200, { "content-type": "text/html" });
		res.end(await readFile(join(root, "index.html")));
	}
}).listen(Number(port), "127.0.0.1", () => console.log(`serving ${root} on http://127.0.0.1:${port}`));
