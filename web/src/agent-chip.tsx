// An agent as the app shows it wherever it appears: the state chip of the agents table (its mark and word), and the
// card for an agent a message names (the chat's): the agents table's row in short, a block of its own under the words
// that name it, opening the agent's page.

import { Link } from "./link";
import { useChanges } from "./motion";
import { activityLine, bucketOf, stateTone, status, subtitle, type Row } from "./model";
import { brandOf } from "./brand";
import { Glyph, KindTile } from "./ui";
import "./agent-card.css";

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

/** An agent a message names: as its row in the agents table, its logo tile, its title over what it last did, and its
 * state; a link to its page. */
export function AgentCard({ r }: { r: Row }) {
	const act = activityLine(r.agent.activity, 90);
	return (
		<Link to={{ name: "agent", machine: r.machine.id, agent: r.agent.id }} class="agent-card" label={`${subtitle(r)}, ${status(r).text}, on ${r.machine.name}`}>
			<KindTile brand={brandOf(r.agent.harness)} small />
			<span class="agent-card-main">
				<span class="agent-card-title">{subtitle(r)}</span>
				{act && <span class="agent-card-act">{act}</span>}
			</span>
			<AgentState r={r} />
		</Link>
	);
}
