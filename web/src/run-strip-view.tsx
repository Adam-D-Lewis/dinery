// The run strip and the run history list, shared by schedules and custom agents.

import { useState } from "preact/hooks";
import { Link } from "./link";
import { cellClass, cellTip, historyPage, runAt, stripRuns, stripSummary } from "./run-strip";
import { lastResult, noteText, ownerZone, runDetail, runDuration, runPreview, showTime, type Run, type Tone } from "./schedules-view";
import { Button, Icon } from "./ui";
import type { View } from "./view";
import "./run-strip.css";

const STRIP = 12;

/** The newest runs (`runs` newest first) as cells, oldest on the left; each opens its run. */
export function RunStrip({ runs, to }: { runs: Run[]; to: (r: Run) => View }) {
	const shown = stripRuns(runs, STRIP);
	if (!shown.length) return <p class="run-strip-none">No runs yet</p>;
	const zone = ownerZone();
	const now = Math.floor(Date.now() / 1000);
	return (
		<ol class="run-strip" aria-label={stripSummary(runs.slice(0, STRIP))}>
			{shown.map((r, i) => {
				const tip = cellTip(r, zone, now);
				return (
					<li key={r.id} class={i >= shown.length / 2 ? "tip-end" : undefined}>
						<Link to={to(r)} class={cellClass(r)} label={tip}>
							<span class="run-tip" aria-hidden="true">
								{tip}
							</span>
						</Link>
					</li>
				);
			})}
		</ol>
	);
}

const ICON: Record<Tone, typeof Icon.pass> = { good: Icon.pass, bad: Icon.fail, live: Icon.pending, quiet: Icon.minus };

/** The agent in a run's kept sandbox, to open; null when it was not kept. */
export type Sandbox = (r: Run) => View | null;

/** Every kept run, newest first, ten to a page (the caller heads it): how it went, when, how long, the start of its answer. */
export function RunHistory({ runs, to, sandbox }: { runs: Run[]; to: (r: Run) => View; sandbox: Sandbox }) {
	const [want, setPage] = useState(0);
	const { rows, page, pages } = historyPage(runs, want);
	const zone = ownerZone();
	const now = Math.floor(Date.now() / 1000);
	return (
		<div class="run-history">
			{runs.length === 0 && <p class="hint">No runs yet.</p>}
			<ol>
				{rows.map((r) => {
					const d = runDetail(r);
					const Glyph = ICON[d.tone];
					const when = showTime(runAt(r), zone, now);
					const took = runDuration(r);
					const preview = runPreview(r);
					const box = sandbox(r);
					return (
						<li key={r.id} class="run-history-row">
							<Link to={to(r)} class="run-history-main" label={`${when}: ${lastResult([r]).text}${took ? `, took ${took}` : ""}`}>
								<span class={`run-history-icon tone-${d.tone}`} aria-hidden="true">
									<Glyph size={18} />
								</span>
								<span class="run-history-text">
									<span class="run-history-line">
										<span class="run-history-when">{when}</span>
										{took && <span class="run-history-took">{took}</span>}
										<span class={`tone-${d.tone}`}>{d.text}</span>
									</span>
									{d.note && <span class="run-history-preview">{noteText(d.note)}</span>}
									{d.error && !d.text.includes(d.error) && <span class="run-history-preview tone-bad">{d.error}</span>}
									{preview && <span class="run-history-preview">{preview}</span>}
								</span>
							</Link>
							{box && (
								<Link to={box} class="run-history-agent">
									Open agent
								</Link>
							)}
						</li>
					);
				})}
			</ol>
			{pages > 1 && (
				<nav class="run-history-pages" aria-label="Run history pages">
					<Button class="btn-quiet" disabled={page === 0} onClick={() => setPage(page - 1)}>
						Newer
					</Button>
					<span>
						Page {page + 1} of {pages}
					</span>
					<Button class="btn-quiet" disabled={page === pages - 1} onClick={() => setPage(page + 1)}>
						Older
					</Button>
				</nav>
			)}
		</div>
	);
}
