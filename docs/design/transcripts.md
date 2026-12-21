# Transcripts are kept

Status: being built (see [Slices](#slices)). This note records the decisions.

## The failure

An agent's conversation lives only inside its sandbox: Claude Code's session file under `~/.claude/projects`, Codex's under `~/.codex/sessions`, Pi's under `~/.pi/agent/sessions`. `dine rm` (or Delete in the app) removes the sandbox and with it what the agent was asked, what it did, why, and what it reported. In one cleanup the owner deleted 78 workspaces and lost all of it. Artifacts already outlive their sandbox ([artifacts.md](../artifacts.md)); conversations did not.

## What a transcript is

One transcript per workspace, kept on the control plane, made of:

- **Metadata** (`dine_proto::transcripts::Meta`, scrubbed like the logs): workspace id and name, its owner (email, or none: the fleet's own), the machine that ran it (id and name), its projects (name, plain repository URL with no user or password, last branch), the names of the credentials it held (never values), its agents (index, harness, title, first prompt, who started it, session id), the messages the owner sent through dine (`dine send`: text, when sent, delivered and read), its artifacts (id and title, they stay on the machine that holds them), first and last capture times, and when it was deleted.
- **Per agent, the harness's own log**, scrubbed (below), byte for byte otherwise:
  - Claude Code: `~/.claude/projects/<project dir>/<session>.jsonl`, the agent's own session (dined knows its id), plus its subagents' files under `<session>/`.
  - Codex: every `~/.codex/sessions/**/rollout-*.jsonl` whose `session_meta` names the agent's working folder.
  - Pi: every `~/.pi/agent/sessions/--<folder>--/*.jsonl` of the agent's working folder.
  - Other harnesses (Gemini CLI, opencode, aider, Cursor, Amp, Copilot, Qwen, Kimi, Antigravity, a command line): no log yet. Their transcript holds the metadata, the prompt and the messages, and says the log was not captured. Each can be added later as one more entry in the table of log locations (`crate::transcripts::LOGS`).
- **Per agent, a chat** (`chat.jsonl`): the log turned into one entry per line, `{at, role, kind, text, tool}`, where `kind` is `text`, `thinking`, `tool` (a call, its input as text) or `result` (a tool's output, cut at 64 KiB in the chat; the raw log keeps all of it). The worker makes it from the scrubbed log at capture time, so the app and the CLI render one simple format and never parse three harness formats. The **final report** is the last assistant `text` entry; it is also copied into the metadata for the list and search.

## When it is captured

- **At every turn end** (`on_turn_end`), a capture of that workspace runs in the background, at most one at a time per workspace; a turn end during a capture runs one more after it. A crash or a lost machine then loses at most the turn under way.
- **Before the VM stops** (`stop`, `pause`), as Chrome profiles are saved, so what happened up to the stop is kept even if the machine is lost afterwards.
- **A final capture before `rm`.** `remove` captures (a stopped or paused sandbox's VM is started for it, its agents are not), then marks the transcript deleted, and only then removes the VM. If the capture fails (the control plane is down, the sandbox does not answer, the store is full), `rm` fails, names why, and deletes nothing. `dine rm --force` (and **Delete without transcript** in the app, shown after such a failure) deletes anyway; the transcript keeps what earlier captures stored and is marked deleted when the control plane can be reached.
- Schedules' automatic cleanup removes run sandboxes through the same path: a capture that fails leaves the sandbox for the next cleanup pass.
- **Backfill.** On its first start with this feature, each machine captures every workspace it holds (running, paused, stopped) once, one at a time; stopped ones are read without starting their agents. Done once per workspace (`Workspace::transcript_backfilled`), retried at the next start for those that failed.

Logs are append-only in practice, so captures send only what is new: the worker remembers, per log, how much of the raw file it read and how much scrubbed text it sent; the next capture reads the raw file from that offset (whole lines only), scrubs and appends. A file that shrank, a change to the sandbox's credentials (what is scrubbed), a worker restart, or a control plane whose stored size differs, sends the whole log again.

## Where it is stored

On the control plane, in its SQLite database (schema version 3), like the fleet's other state:

- `transcripts`: one row per workspace. Workspace id, owner, writing machine, sizes and times in the clear (to authorize, sort and enforce limits without opening anything); everything else (the metadata, with names, prompts, messages and the final report) sealed as one value with XChaCha20-Poly1305, bound to its row (`transcript/<workspace>`).
- `transcript_logs`: each log in pieces of at most 1 MiB, each sealed on its own, bound to `transcript/<workspace>/<log>/<generation>/<piece>`. A whole-log replace writes a new generation and swaps it in one transaction, so a capture cut short never leaves a half log.
- Only the machine that first stored a workspace's transcript may write it later, so a compromised worker cannot overwrite another machine's transcripts (it can still write junk for its own workspaces, which it controls anyway).

No compression: the database is the store, and no new dependency is added for it.

### Limits

| Limit | Value | When reached |
| --- | --- | --- |
| One log | 64 MiB scrubbed | The first 4 MiB and the last 60 MiB of whole lines are kept, with a line saying how much was left out between them. A log over the limit is captured at most every 15 minutes and at the final capture, not at every turn end. |
| One transcript | 256 MiB, copies under way included | Further logs of that workspace are left out and listed in the metadata as not kept (`Meta::not_kept`); the capture still succeeds. A copy that never got its last piece is dropped at the start of the next capture. |
| One capture | 10 minutes; a listing of one agent's log folder at most 16 MiB; at most 272 MiB read | It fails with an error and stops what runs in the sandbox for it. `rm --force` waits 15 seconds for its last capture, then deletes anyway. One machine reads one sandbox's logs at a time. |
| A prompt, message or final report in the metadata | 16 KiB each, 200 messages per agent | Cut; the log keeps all of it. |
| One list reply | 3 MiB | The list comes in pages (`before`, `more`). |
| All transcripts | 20 GiB | Captures are refused with an error naming the limit; `rm` then refuses unless `--force`. Never silently dropped. |
| Free disk on the control plane | 2 GiB | Same as the total limit. |
| A line parsed as JSON | 8 MiB (`work_pack::MAX_LINE`) | Scrubbed as text instead. |
| A piece on the wire | 1 MiB | Frames stay well under the 4 MiB limit. |

### Retention

Kept forever. The owner deletes one with `dine transcript rm`, or Delete in the app; that does not touch the sandbox. A deleted transcript leaves a mark with nothing in it (`transcripts.erased`), so the sandbox's later captures are dropped and it does not come back.

Not built yet: an owner-set retention (`dine transcript keep DAYS`), a setting for the 20 GiB total, and a notice to the owners when the store is full; the error names the limit meanwhile.

## Secrets

- Real credential values never enter a sandbox; the sandbox sees placeholders (`DINE_SECRET_...`), so a log can only hold placeholders for them.
- Everything else that looks like a secret is masked before it leaves the worker, by the scrubber the work handoff already uses (`work_pack::scrub`, through `transcripts::scrub_log`): the current values of the credentials the sandbox holds (should one ever appear), values of fields and variables named like secrets (`password`, `token`, `secret`, `api_key`, `authorization`, ...), user and password in URLs, and tokens by their look (GitHub, Anthropic, OpenAI, AWS, Slack, Google, private key blocks, and similar prefixes). Signed thinking blocks are never altered: one holding a secret is dropped.
- Not scrubbed: secrets that look like ordinary words (a password typed as prose with no name next to it), and anything the scrubber does not recognise. The owner reads their own transcript; it is sealed at rest and never shown to anyone else, but it is not guaranteed free of what they pasted.

## Who can read it

Exactly who could see the workspace: `Principal::sees_owner` on the transcript's recorded owner. The owner at the machine and the fleet's devices see all; a signed-in person sees only their own (a person with the owner role also those that belong to no one person), whatever their role, viewers included (they read only). Members and owners may delete their own. Requests (`TranscriptList`, `TranscriptGet`, `TranscriptRead`, `TranscriptDelete`) are answered on the control plane (`for_control_plane`): a worker passes them on with who asked, and the control plane checks again. Workers write only through `CpTranscriptPut` and `CpTranscriptLog`, accepted from fleet machines only, and only for transcripts that machine stored first (a deleted transcript keeps that binding).

**Known limits.** A compromised worker can ask the control plane in the name of whoever it says asked, as for every other passed-on request ([security model](../security-model.md#known-limits)): it can read and delete every transcript it names. It can also store a transcript for a workspace id no machine has stored yet. An agent controls its own log, so it can write lines that read as the owner's words or as dine's notes; the reader shows what the harness's log says.

Log names are checked on the worker and again on the control plane (`transcripts::log_name`): `<agent index>/<file>` where the file is a fixed name or a session file name of letters, digits, `.`, `_`, `-`, at most four folders deep, never `..` or starting with `.`. The worker reads logs with fixed scripts at fixed folders under the agent's home and never follows a path from the sandbox outside them (`find -type f`, no symlinks followed).

## Where it shows

- **App**: **Transcripts** in the sidebar, after Artifacts. A list like All agents (title, repository, machine, harness, dates, a Deleted mark), searchable by text (title, repository, prompts, messages, final reports). A transcript opens as a chat: the owner's prompt and messages, the agent's replies with Markdown rendered, tool calls and results collapsed, thinking collapsed, with **Download .md** and **Download log** (the raw harness log). A live agent's header links to its transcript.
- **CLI**: `dine transcript ls [TEXT]`, `dine transcript show ID [--agent N]` (the chat as Markdown), `dine transcript export ID [--raw] [-o FILE]`, `dine transcript rm ID`, `dine transcript keep DAYS|forever`.

## Slices

Each is tested and pushed on its own. Captures go live with slice 3; the app's page ships when the owner deploys the web app.

1. This note.
2. Storage and API on the control plane: schema 3, `CpTranscriptPut`/`CpTranscriptLog`, `TranscriptList`/`Get`/`Read`/`Delete`, authorization, limits.
3. Capture on the worker: log locations, scrub, chat, append; at turn end, before stop, before `rm` (with `--force`).
4. CLI `dine transcript`.
5. App: list and reader.
6. Backfill and retention.
7. Security review fixes; docs (`docs/transcripts.md`, api.md, security-model.md).
