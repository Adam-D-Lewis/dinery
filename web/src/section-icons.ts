// Each Settings section's icon: the sub-nav, the palette and the breadcrumb show the same one.

import type { JSX } from "preact";
import type { SectionId } from "./settings-sections";
import { Icon } from "./ui";

export const SECTION_ICON: Record<SectionId, (p: { size?: number }) => JSX.Element> = {
	"agent-defaults": Icon.bot,
	credentials: Icon.key,
	providers: Icon.cpu,
	connectors: Icon.plug,
	"browser-profiles": Icon.globe,
	sandboxes: Icon.box,
	machines: Icon.server,
	users: Icon.users,
	notifications: Icon.bell,
	voice: Icon.voice,
	appearance: Icon.palette,
};
