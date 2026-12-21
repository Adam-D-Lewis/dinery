/**
 * The kinds of credential the app can store: the variable a sandbox sees,
 * where the real value may go, and the headers it may go in (never any header).
 * Each is `dine cred add <key>` (see cred-add-cases.json). `fixed` kinds are
 * agents' own sign-ins, whose variable and hosts the agents expect as they
 * are; the others are a custom key with these fields filled in.
 */
export const CRED_PRESETS: Record<string, { env: string; hosts: string[]; headers: string[]; label: string; fixed?: boolean }> = {
	github: { env: "GH_TOKEN", hosts: ["github.com", "api.github.com"], headers: ["Authorization"], label: "GitHub token", fixed: true },
	claude: { env: "CLAUDE_CODE_OAUTH_TOKEN", hosts: ["api.anthropic.com"], headers: ["Authorization"], label: "Claude token (claude setup-token)", fixed: true },
	anthropic: { env: "ANTHROPIC_API_KEY", hosts: ["api.anthropic.com"], headers: ["x-api-key"], label: "Anthropic API key", fixed: true },
	openai: { env: "OPENAI_API_KEY", hosts: ["api.openai.com"], headers: ["Authorization"], label: "OpenAI API key", fixed: true },
	gemini: { env: "GEMINI_API_KEY", hosts: ["generativelanguage.googleapis.com"], headers: ["x-goog-api-key"], label: "Google AI (Gemini) API key" },
	grafana: { env: "GRAFANA_CLOUD_API_KEY", hosts: ["grafana.com", "*.grafana.net"], headers: ["Authorization"], label: "Grafana Cloud token" },
	huggingface: { env: "HF_TOKEN", hosts: ["huggingface.co", "*.huggingface.co"], headers: ["Authorization"], label: "Hugging Face token" },
	fireworks: { env: "FIREWORKS_API_KEY", hosts: ["api.fireworks.ai"], headers: ["Authorization"], label: "Fireworks API key" },
	openrouter: { env: "OPENROUTER_API_KEY", hosts: ["openrouter.ai"], headers: ["Authorization"], label: "OpenRouter API key" },
	cloudflare: { env: "CLOUDFLARE_API_TOKEN", hosts: ["api.cloudflare.com"], headers: ["Authorization"], label: "Cloudflare API token" },
};

/** The kind whose variable, hosts and headers you type yourself. */
export const CUSTOM = "custom";

/** The kinds as the Kind dropdown lists them: the name, then the variable and the hosts that see the real value. */
export const CRED_KINDS = [
	...Object.entries(CRED_PRESETS).map(([value, p]) => ({ value, label: p.label, detail: `$${p.env} · ${p.hosts.join(", ")}` })),
	{ value: CUSTOM, label: "Custom API key", detail: "Any variable, any hosts" },
];
