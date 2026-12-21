// The model catalogue the demo machines serve (`op: "models"`): a few models
// of each kind of provider, with placeholder hosts.

import type { ProviderInfo } from "./types";

const base = { api: "open_ai" as const, source: "builtin" as const, harnesses: ["pi"] };

export const DEMO_PROVIDERS: ProviderInfo[] = [
	{
		...base,
		id: "anthropic",
		name: "Anthropic",
		api: "anthropic",
		base_url: "https://api.anthropic.com",
		env: "ANTHROPIC_API_KEY",
		preset: "anthropic",
		credentials: ["claude"],
		harnesses: ["claude", "pi"],
		models: [
			{ id: "claude-opus-5-5", name: "Claude Opus 5.5", context: 1_000_000, reasoning: true, images: true },
			{ id: "claude-sonnet-5-5", name: "Claude Sonnet 5.5", context: 1_000_000, reasoning: true, images: true },
			{ id: "claude-haiku-5-5", name: "Claude Haiku 5.5", context: 200_000, reasoning: true, images: true },
		],
	},
	{
		...base,
		id: "openai",
		name: "OpenAI",
		base_url: "https://api.openai.com/v1",
		env: "OPENAI_API_KEY",
		preset: "openai",
		credentials: [],
		harnesses: ["codex", "pi"],
		models: [
			{ id: "gpt-5", name: "GPT-5", context: 400_000, reasoning: true, images: true },
			{ id: "gpt-5-mini", name: "GPT-5 Mini", context: 400_000, reasoning: true, images: true },
		],
	},
	{
		...base,
		id: "fireworks",
		name: "Fireworks",
		base_url: "https://api.fireworks.ai/inference/v1",
		env: "FIREWORKS_API_KEY",
		preset: "fireworks",
		credentials: ["fireworks"],
		models: [
			{ id: "accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast", name: "DeepSeek V4.1 Flash 1017 Ultra-fast", context: 1_000_000, reasoning: true, images: true },
			{ id: "accounts/fireworks/models/kimi-k3", name: "Kimi K3", context: 1_048_576, reasoning: true, images: true },
			{ id: "accounts/fireworks/models/glm-5p3", name: "GLM 5.3", context: 1_048_576, reasoning: true },
		],
	},
	{
		...base,
		id: "openrouter",
		name: "OpenRouter",
		base_url: "https://openrouter.ai/api/v1",
		env: "OPENROUTER_API_KEY",
		preset: "openrouter",
		credentials: [],
		models: [{ id: "qwen/qwen3.8-max", name: "Qwen3.8 Max", context: 262_144, reasoning: true }],
	},
	{
		...base,
		id: "homelab",
		name: "homelab",
		base_url: "https://llm.lan.example.com/v1",
		credentials: [],
		source: "pi_models",
		models: [{ id: "homelab-gpu", name: "homelab-gpu", context: 131_072 }],
	},
];
