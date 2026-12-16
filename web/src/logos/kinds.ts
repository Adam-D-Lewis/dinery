/**
 * The services the app draws a mark for (logo.tsx), and which one a
 * connector provider or an audit entry is. `ssh`, `key`,
 * `plug` and `mic` (speech) are neutral icons, not logos.
 */
export const LOGO_KINDS = ["github", "claude", "anthropic", "openai", "gemini", "google", "cloudflare", "grafana", "aws", "gcp", "azure", "kubernetes", "postgres", "ssh", "antigravity", "vapi", "key", "plug", "mic"] as const;

export type LogoKind = (typeof LOGO_KINDS)[number];

export const isLogoKind = (s: string): s is LogoKind => (LOGO_KINDS as readonly string[]).includes(s);

/** The kinds that are plain icons, not a service's logo. */
const NEUTRAL: readonly string[] = ["ssh", "key", "plug", "mic"];

/** A connector provider's mark: its own by id (Google's by its icon too), else the service its icon names (OpenAI's for ChatGPT), else a plug. */
export function providerKind(p: { id: string; icon: string }): LogoKind {
	if (p.icon === "google") return "google";
	if (isLogoKind(p.id)) return p.id;
	return isLogoKind(p.icon) && !NEUTRAL.includes(p.icon) ? p.icon : "plug";
}

/** An audit entry's mark, by the service it names (AWS STS is AWS), else a key. */
export function auditKind(service: string): LogoKind {
	if (service === "sts") return "aws";
	return isLogoKind(service) ? service : "key";
}
