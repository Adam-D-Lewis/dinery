// The sidebar's sections, in labelled groups, top to bottom: one row each,
// opening the section's page. The sidebar renders them in this order, so focus and keyboard order
// follow it too; reorder here to move one.
import type { View } from "./view.ts";

export const SIDE_GROUPS = [
	{
		label: "Core",
		sections: [
			{ id: "chat", title: "Chat" },
			{ id: "agents", title: "Agents" },
			{ id: "workflows", title: "Workflows" },
			{ id: "artifacts", title: "Artifacts" },
			{ id: "transcripts", title: "Transcripts" },
			{ id: "schedules", title: "Schedules" },
		],
	},
	{
		label: "Fleet",
		sections: [
			{ id: "hosts", title: "Hosts" },
			{ id: "network", title: "Network" },
			{ id: "github", title: "GitHub" },
		],
	},
] as const;

export type SideSectionId = (typeof SIDE_GROUPS)[number]["sections"][number]["id"];

/** The sidebar row a screen belongs to, or null for screens outside them (New agent, Settings, Profile).
 * `onHost` is a machine's own list of agents, which sits under Hosts. */
export function sectionOf(view: View, onHost: boolean): SideSectionId | null {
	if (view.name === "chat") return "chat";
	if (view.name === "network") return "network";
	if (onHost || view.name === "hosts") return "hosts";
	if (view.name === "list" || view.name === "agent" || view.name === "settings" || view.name === "changes" || view.name === "browser") return "agents";
	if (view.name.startsWith("workflow")) return "workflows";
	if (view.name === "artifacts" || view.name === "artifact") return "artifacts";
	if (view.name === "transcripts" || view.name === "transcript") return "transcripts";
	if (view.name === "github" || view.name === "github-pr") return "github";
	if (view.name.startsWith("schedule")) return "schedules";
	return null;
}
