// The sections of Settings, in the order its sub-nav lists them. A section
// that is per machine takes a machine picker and keeps the pick in its address.
// A fleet section is the same everywhere: it is read from the fleet's control
// plane, with no picker.

export type SectionId = "agent-defaults" | "credentials" | "providers" | "connectors" | "browser-profiles" | "sandboxes" | "machines" | "users" | "notifications" | "voice" | "appearance";

export interface SectionInfo {
	id: SectionId;
	label: string;
	/** One line under the label in the phone's section list. */
	sub: string;
	perMachine: boolean;
	/** Kept on the fleet's control plane. */
	fleet?: boolean;
	/** The sub-nav's heading it sits under. */
	group: "Agents" | "Infrastructure" | "Workspace";
}

export const SECTIONS: SectionInfo[] = [
	{ id: "agent-defaults", label: "Agent defaults", sub: "What every agent gets when it starts: git identity, instructions, skills and memory", perMachine: false, fleet: true, group: "Agents" },
	{ id: "credentials", label: "Credentials", sub: "Tokens agents can use on every machine. The ones switched on for new agents are used unless you pick others", perMachine: false, fleet: true, group: "Agents" },
	{ id: "providers", label: "Providers", sub: "Where agents' models come from: the built-in services and your own servers", perMachine: false, fleet: true, group: "Agents" },
	{ id: "connectors", label: "Connectors", sub: "Accounts at Google and other providers, connected in the browser and kept for the whole fleet", perMachine: false, fleet: true, group: "Agents" },
	{ id: "browser-profiles", label: "Browser profiles", sub: "Your sign-ins, for the Chrome of the agents you choose", perMachine: false, fleet: true, group: "Agents" },
	{ id: "sandboxes", label: "Sandboxes", sub: "Network, credentials and mounts of each sandbox", perMachine: true, group: "Infrastructure" },
	{ id: "machines", label: "Machines", sub: "Names, status and adding a machine", perMachine: false, group: "Infrastructure" },
	{ id: "users", label: "Users", sub: "Who may sign in, and their role", perMachine: false, group: "Workspace" },
	{ id: "notifications", label: "Notifications", sub: "What you hear about, by email, in the app and on this device", perMachine: false, group: "Workspace" },
	{ id: "voice", label: "Voice", sub: "The voice agents speak to you in, and a different one per agent if you like", perMachine: false, fleet: true, group: "Workspace" },
	{ id: "appearance", label: "Appearance", sub: "Theme, terminal text, and what agents may copy to your clipboard", perMachine: false, group: "Workspace" },
];

/** The section /settings opens: Settings has no page of its own. */
export const FIRST_SECTION: SectionId = SECTIONS[0].id;

export function sectionOf(id: string | undefined): SectionInfo | undefined {
	return SECTIONS.find((s) => s.id === id);
}

/** Where an address of an earlier Settings section now leads. */
export const MOVED: Record<string, SectionId | "profile" | "workflows"> = {
	// The agent's git identity and its files were two sections.
	files: "agent-defaults",
	// Agent defaults' address before it was named for its label.
	agent: "agent-defaults",
	// The person and this device's preferences moved out to the Profile page.
	profile: "profile",
	device: "profile",
	// Custom agents became Workflows, a page of their own.
	agents: "workflows",
};
