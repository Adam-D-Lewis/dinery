// Bundles the app into dist/. The wasm client in pkg/ comes from scripts/build-web.sh.
import * as esbuild from "esbuild";
import { cpSync, mkdirSync, rmSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { createHash } from "node:crypto";
import { basename, dirname } from "node:path";
import { wasmProblem } from "./src/wasm-file.ts";

rmSync("dist", { recursive: true, force: true });
mkdirSync("dist", { recursive: true });
if (!existsSync("pkg/dine_web.js")) {
	console.error("pkg/ is missing: run scripts/build-web.sh");
	process.exit(1);
}
const wasmWhy = wasmProblem(readFileSync("pkg/dine_web_bg.wasm"));
if (wasmWhy) {
	console.error(`pkg/dine_web_bg.wasm cannot be bundled: ${wasmWhy}. Build the wasm client with scripts/build-web.sh`);
	process.exit(1);
}
// Everything index.html loads has its content's hash in its name, under
// assets/, so a page never runs with a file from another build, and the files
// can be cached for good while index.html is fetched again every time. The
// worker scripts keep fixed names: a service worker's address is its identity.
mkdirSync("dist/assets");
const wasmHash = createHash("sha256").update(readFileSync("pkg/dine_web_bg.wasm")).digest("hex").slice(0, 12);
const wasm = `/assets/dine_web_bg-${wasmHash}.wasm`;
cpSync("pkg/dine_web_bg.wasm", `dist${wasm}`);
const define = { __DINE_WASM__: JSON.stringify(wasm) };
// The demo agent's model (src/demo-llm-worker.ts) and the two ONNX Runtime builds it runs on: WebGPU, and the CPU
// alone. They go to dist-llm/, not dist/: only the landing page's demo loads them (scripts/build-site.sh adds them to
// its copy of the app), and the dine binary, which embeds dist/, has no use for 40 MB of it.
rmSync("dist-llm", { recursive: true, force: true });
mkdirSync("dist-llm/assets", { recursive: true });
const ortFile = (file) => {
	const bytes = readFileSync(`node_modules/onnxruntime-web/dist/${file}`);
	const name = file.replace(/\.(\w+)$/, `-${createHash("sha256").update(bytes).digest("hex").slice(0, 12)}.$1`);
	writeFileSync(`dist-llm/assets/${name}`, bytes);
	return name;
};
const ort = {
	gpu: { mjs: ortFile("ort-wasm-simd-threaded.asyncify.mjs"), wasm: ortFile("ort-wasm-simd-threaded.asyncify.wasm") },
	cpu: { mjs: ortFile("ort-wasm-simd-threaded.mjs"), wasm: ortFile("ort-wasm-simd-threaded.wasm") },
};
const llm = await esbuild.build({
	entryPoints: { "demo-llm": "src/demo-llm-worker.ts" },
	bundle: true,
	format: "esm",
	minify: true,
	outdir: "dist-llm",
	entryNames: "assets/[name]-[hash]",
	metafile: true,
	define: { __DINE_ORT__: JSON.stringify(ort) },
	logLevel: "warning",
});
define.__DINE_LLM_WORKER__ = JSON.stringify(`./${basename(Object.keys(llm.metafile.outputs).find((o) => o.endsWith(".js")))}`);
// The preview worker and its opener are classic scripts: module service
// workers are not available in every browser dine supports. theme.js is
// one too: index.html runs it in <head>, before first paint.
await esbuild.build({
	entryPoints: { "__dine-sw": "src/preview/sw.ts", "__dine/open": "src/preview/open.ts" },
	bundle: true,
	format: "iife",
	minify: true,
	outdir: "dist",
	define,
	logLevel: "error",
});
const theme = await esbuild.build({
	entryPoints: { theme: "src/theme-boot.ts" },
	bundle: true,
	format: "iife",
	minify: true,
	outdir: "dist",
	entryNames: "assets/[name]-[hash]",
	metafile: true,
	logLevel: "error",
});
// Every browser dine supports reads woff2: the woff copy beside each
// @fontsource face would only make the bundle (and the dine binary that
// embeds it) larger.
const woff2Only = {
	name: "woff2-only",
	setup(b) {
		b.onLoad({ filter: /[\\/]@fontsource[\\/].*\.css$/ }, async (a) => ({
			contents: (await readFile(a.path, "utf8")).replace(/,\s*url\([^)]*\.woff\) format\(['"]woff['"]\)/g, ""),
			loader: "css",
			resolveDir: dirname(a.path),
		}));
	},
};
const app = await esbuild.build({
	entryPoints: { app: "src/main.tsx" },
	plugins: [woff2Only],
	entryNames: "assets/[name]-[hash]",
	// Code loaded only when needed (Mermaid, for a page with a diagram) is
	// split into chunks, hashed under assets/ like the rest.
	splitting: true,
	chunkNames: "assets/chunk-[hash]",
	metafile: true,
	define,
	bundle: true,
	format: "esm",
	minify: true,
	sourcemap: false,
	outdir: "dist",
	loader: { ".woff2": "file", ".woff": "file", ".wasm": "file" },
	assetNames: "assets/[name]-[hash]",
	jsx: "automatic",
	jsxImportSource: "preact",
	logLevel: "warning",
});
cpSync("public", "dist", { recursive: true });
/** An entry's script and its stylesheet, as the page addresses them. */
const output = (meta, entry) => {
	const [js, o] = Object.entries(meta.outputs).find(([, o]) => o.entryPoint === entry);
	return { js: `/${js.replace(/^dist\//, "")}`, css: o.cssBundle && `/${o.cssBundle.replace(/^dist\//, "")}` };
};
const main = output(app.metafile, "src/main.tsx");
// The app's service worker names its cache after this build, so a new build
// changes sw.js, and the browser installs it and drops the old cache.
await esbuild.build({
	entryPoints: { sw: "src/sw.ts" },
	bundle: true,
	format: "esm",
	minify: true,
	outdir: "dist",
	define: { __DINE_BUILD__: JSON.stringify(basename(main.js)) },
	logLevel: "warning",
});
const named = { "/app.js": main.js, "/app.css": main.css, "/theme.js": output(theme.metafile, "src/theme-boot.ts").js };
let page = readFileSync("public/index.html", "utf8");
for (const [plain, hashed] of Object.entries(named)) {
	if (!page.includes(`"${plain}"`)) throw new Error(`public/index.html does not load ${plain}`);
	page = page.replace(`"${plain}"`, `"${hashed}"`);
}
writeFileSync("dist/index.html", page);
console.log(`dist ready: ${basename(named["/app.js"])}`);
