// Copies the built-in model lists of the providers dine has a credential
// preset for from Pi's own catalogue (pi-ai's models.generated.js at the
// Pi version dine pins) into crates/dine/src/models/builtin.json.
//
//   node scripts/models-catalogue.mjs /usr/local/lib/node_modules/@earendil-works/pi-coding-agent > crates/dine/src/models/builtin.json
//
// Run it again whenever the Pi pin in presets.rs moves.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const pi = process.argv[2];
if (!pi) throw new Error("usage: models-catalogue.mjs <pi-coding-agent package dir>");
const ai = join(pi, "node_modules/@earendil-works/pi-ai");
const version = JSON.parse(readFileSync(join(pi, "package.json"), "utf8")).version;
const { MODELS } = await import(pathToFileURL(join(ai, "dist/models.generated.js")).href);
// Pi's provider ids, which are also the first half of a model's name.
const PROVIDERS = ["anthropic", "openai", "fireworks", "openrouter", "google", "huggingface"];
const out = { pi: version, providers: {} };
for (const p of PROVIDERS) {
	const models = Object.values(MODELS[p] ?? {});
	if (models.length === 0) throw new Error(`Pi ${version} has no provider ${p}`);
	out.providers[p] = models
		.map((m) => ({
			id: m.id,
			name: m.name ?? m.id,
			context: m.contextWindow ?? null,
			reasoning: !!m.reasoning,
			images: (m.input ?? []).includes("image"),
		}))
		.sort((a, b) => a.id.localeCompare(b.id));
}
process.stdout.write(JSON.stringify(out, null, 1) + "\n");
