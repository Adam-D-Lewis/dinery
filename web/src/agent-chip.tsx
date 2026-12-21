// An agent as the app shows it wherever it appears: the state chip of the agents table (its mark and word), and the
// chip that names an agent inside text (the chat's messages): its harness's logo tile, its title and its state, opening
// the agent's page.

import { Link } from "./link";
import { useChanges } from "./motion";
import { bucketOf, stateTone, status, subtitle, type Row } from "./model";
import { brandOf } from "./brand";
import { Glyph, KindTile } from "./ui";

/** The agents table's state: the mark and the word, coloured by state; a change plays once. */
export function AgentState({ r }: { r: Row }) {
	const st = status(r);
	const tone = stateTone(r);
	const toneChanged = useChanges(tone);
	const wordChanged = useChanges(st.text);
	return (
		<span class={`ag-state ${st.tone === "failed" || st.tone === "stalled" ? st.tone : bucketOf(r)}`}>
			<Glyph tone={tone} changed={toneChanged} />
			<span key={wordChanged} class={wordChanged ? "m-swap" : undefined}>
				{st.text}
			</span>
		</span>
	);
}

/** An agent named in text: its logo tile, title and state, a link to its page. */
export function AgentChip({ r }: { r: Row }) {
	return (
		<Link to={{ name: "agent", machine: r.machine.id, agent: r.agent.id }} class="agent-chip" label={`${subtitle(r)}, ${status(r).text}, on ${r.machine.name}`}>
			<KindTile brand={brandOf(r.agent.harness)} small />
			<span class="agent-chip-title">{subtitle(r)}</span>
			<AgentState r={r} />
		</Link>
	);
}
