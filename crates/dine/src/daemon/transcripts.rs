//! Transcripts (docs/design/transcripts.md): each workspace's conversation
//! captured to the control plane at every turn end, before its VM stops,
//! and a last time before `rm`; read back by whoever may see it.
//!
//! On the worker, a capture lists each agent's harness log in the guest,
//! reads only what is new since the last capture (whole lines), scrubs it
//! (`crate::transcripts::scrub_log`), makes the chat from it, and sends
//! both on in pieces. On the control plane, the database keeps them sealed
//! (`state::db::transcripts`).

use super::Daemon;
use crate::authz::Principal;
use crate::model::Workspace;
use crate::sandbox::{As, Backend, GUEST_HOME};
use crate::transcripts::{self as tx, LogKind};
use data_encoding::BASE64;
use dine_proto::control::Secret;
use dine_proto::transcripts::{self as proto, Log, Meta, Transcript};
use dine_proto::{Request, Response, WorkspaceId};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// A log over the limit is captured again only this often, but for the
/// final capture: each time it is read and sent whole.
const CAPPED_EVERY_MS: u64 = 15 * 60_000;
/// The most one capture reads out of a sandbox, all logs together.
const MAX_READ: u64 = proto::MAX_TRANSCRIPT + (16 << 20);
/// The longest prompt, message or final report a transcript's metadata
/// keeps; its log keeps all of it.
const MAX_SAID: usize = 16 << 10;
/// The most messages a transcript keeps of one agent, the newest.
const MAX_MESSAGES: usize = 200;
/// The largest metadata a worker may store for one workspace.
const MAX_META: usize = 1 << 20;
/// The control plane keeps at least this much disk free of transcripts.
const DISK_FLOOR_MIB: u64 = 2048;
/// How long a `rm --force` waits for a last capture before it deletes
/// the sandbox anyway.
const FORCED_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// `sh -c LIST sh <dir>`: every file under `dir` as `<size> <path>`, the
/// path relative to `dir`. Symbolic links are not followed.
const LIST: &str = r#"cd "$1" 2>/dev/null || exit 0
find . -type f -name '*.jsonl' | while IFS= read -r f; do
  printf '%s %s\n' "$(wc -c <"$f" | tr -d ' ')" "${f#./}"
done
"#;

/// `sh -c READ sh <dir> <path> <from> <len>...`: each range as
/// `<from> <len> <path>\n` then its bytes, `len` cut to what the file holds.
/// The range is copied first, so a file that changes meanwhile cannot make
/// the header disagree with the bytes after it.
const READ: &str = r#"cd "$1" 2>/dev/null || exit 1
shift
t=$(mktemp) || exit 1
trap 'rm -f "$t"' EXIT
while [ $# -ge 3 ]; do
  f=$1 from=$2 len=$3
  shift 3
  [ -f "$f" ] && [ ! -L "$f" ] || continue
  tail -c +$((from + 1)) -- "./$f" | head -c "$len" >"$t"
  printf '%s %s %s\n' "$from" "$(wc -c <"$t" | tr -d ' ')" "$f"
  cat "$t"
done
"#;

/// What a worker remembers of a log it sent, so the next capture sends
/// only what is new.
#[derive(Debug, Clone, Default)]
struct Sent {
    /// The raw file's bytes read so far: whole lines.
    raw: u64,
    /// The scrubbed bytes the control plane holds.
    stored: u64,
    /// Which secrets it was scrubbed of.
    known: u64,
    /// It was over the limit, cut, and sent whole at this time.
    capped_ms: Option<u64>,
}

/// The workspace's captures under way, and what was sent of each log.
#[derive(Default)]
pub(super) struct Captures {
    sent: Mutex<HashMap<(WorkspaceId, String), Sent>>,
    /// One capture of a workspace at a time.
    turns: Mutex<HashMap<WorkspaceId, Arc<tokio::sync::Mutex<()>>>>,
    /// A turn ended while a capture ran: one more after it.
    again: Mutex<std::collections::HashSet<WorkspaceId>>,
    /// The final report of each agent, as last made.
    reports: Mutex<HashMap<(WorkspaceId, u32), String>>,
    /// One machine reads one sandbox's logs at a time: each read may hold
    /// a transcript's worth of bytes in memory.
    reading: tokio::sync::Mutex<()>,
}

impl Captures {
    fn forget(&self, id: &WorkspaceId) {
        self.sent.lock().unwrap().retain(|(w, _), _| w != id);
        self.reports.lock().unwrap().retain(|(w, _), _| w != id);
        self.turns.lock().unwrap().remove(id);
    }
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

/// The most one log keeps (`DINE_TRANSCRIPT_MAX_LOG` for tests).
fn max_log() -> u64 {
    env_u64("DINE_TRANSCRIPT_MAX_LOG").unwrap_or(proto::MAX_LOG)
}

/// The most a listing of one agent's log folder may print
/// (`DINE_TRANSCRIPT_MAX_LIST` for tests).
fn max_list() -> u64 {
    env_u64("DINE_TRANSCRIPT_MAX_LIST").unwrap_or(16 << 20)
}

/// How long one capture may take (`DINE_TRANSCRIPT_TIMEOUT_MS` for tests).
fn capture_timeout() -> std::time::Duration {
    std::time::Duration::from_millis(env_u64("DINE_TRANSCRIPT_TIMEOUT_MS").unwrap_or(10 * 60_000))
}

/// The most bytes of transcripts one list reply carries
/// (`DINE_TRANSCRIPT_LIST_BYTES` for tests), well inside a frame.
fn list_bytes() -> usize {
    env_u64("DINE_TRANSCRIPT_LIST_BYTES").map_or(3 << 20, |n| n as usize)
}

/// `s` scrubbed of secrets (`work_pack::scrub`) and cut to `max` bytes.
fn clean(s: &str, known: &[Vec<u8>], max: usize) -> String {
    let mut b = s.as_bytes().to_vec();
    crate::work_pack::scrub(&mut b, known);
    let mut s = String::from_utf8_lossy(&b).into_owned();
    if s.len() > max {
        let mut i = max;
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        s.truncate(i);
        s.push_str("...");
    }
    s
}

/// A repository's address with no user, password, query or fragment.
fn repo_address(url: &str) -> Option<String> {
    let u = crate::work_pack::plain_url(url)?;
    let u = u.split(['?', '#']).next().unwrap_or_default().to_owned();
    // `user@host:path`, as scp writes it.
    Some(match u.contains("://") {
        true => u,
        false => u.rsplit_once('@').map_or(u.clone(), |(_, h)| h.to_owned()),
    })
}

/// The most one transcript's logs keep (`DINE_TRANSCRIPT_MAX` for tests).
fn max_transcript() -> u64 {
    env_u64("DINE_TRANSCRIPT_MAX").unwrap_or(proto::MAX_TRANSCRIPT)
}

fn head_size() -> u64 {
    proto::HEAD.min(max_log() / 16)
}

/// A file a capture reads, and how.
struct Plan {
    agent: u32,
    kind: LogKind,
    folder: String,
    path: String,
    /// The log's name in the transcript.
    name: String,
    size: u64,
    /// From where, when only what is new is read.
    append_from: Option<Sent>,
    chat: bool,
}

/// What came back of one file.
struct Read {
    from: u64,
    bytes: Vec<u8>,
}

fn fingerprint(known: &[Vec<u8>]) -> u64 {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    for k in known {
        h.update((k.len() as u64).to_le_bytes());
        h.update(k);
    }
    u64::from_le_bytes(h.finalize()[..8].try_into().expect("8 bytes"))
}

/// Reads at most `max` bytes of what `argv` prints in the guest.
async fn exec_bytes(
    msb: &Backend,
    sandbox: &str,
    argv: &[&str],
    max: u64,
) -> anyhow::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut child = msb.exec_stream(sandbox, As::Agent, argv).await?;
    drop(child.stdin.take());
    let mut stdout = child.stdout.take().expect("piped");
    let mut out = Vec::new();
    (&mut stdout).take(max + 1).read_to_end(&mut out).await?;
    // Over the limit, it is stopped: it would wait for its output to be read.
    if out.len() as u64 > max {
        let _ = child.kill().await;
        anyhow::bail!("the sandbox's logs are over {max} bytes");
    }
    let status = child.wait().await?;
    anyhow::ensure!(status.success(), "the sandbox did not answer");
    Ok(out)
}

/// `<size> <path>` lines.
fn parse_list(b: &[u8]) -> Vec<(u64, String)> {
    String::from_utf8_lossy(b)
        .lines()
        .filter_map(|l| {
            let (n, p) = l.split_once(' ')?;
            Some((n.parse().ok()?, p.to_owned()))
        })
        .collect()
}

/// `<from> <len> <path>\n` and its bytes, each in turn.
fn parse_read(mut b: &[u8]) -> anyhow::Result<Vec<(String, Read)>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let nl = b
            .iter()
            .position(|&c| c == b'\n')
            .ok_or_else(|| anyhow::anyhow!("a log read without its header"))?;
        let head = std::str::from_utf8(&b[..nl])?;
        let mut parts = head.splitn(3, ' ');
        let from: u64 = parts.next().unwrap_or("").parse()?;
        let len: usize = parts.next().unwrap_or("").parse()?;
        let path = parts.next().unwrap_or("").to_owned();
        b = &b[nl + 1..];
        anyhow::ensure!(b.len() >= len, "{path} was cut short");
        out.push((
            path,
            Read {
                from,
                bytes: b[..len].to_vec(),
            },
        ));
        b = &b[len..];
    }
    Ok(out)
}

/// The bytes of `b` up to its last newline.
fn whole_lines(b: &[u8]) -> &[u8] {
    &b[..b.iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1)]
}

impl Daemon {
    /// Captures `id`'s transcript in the background: at a turn end.
    pub(super) fn transcript_soon(self: &Arc<Self>, id: &WorkspaceId) {
        let (d, id) = (self.clone(), id.clone());
        tokio::spawn(async move {
            if let Err(e) = d.transcript_capture(&id, false).await {
                tracing::warn!("transcript of {id}: {e:#}");
            }
        });
    }

    /// Captures `id`'s transcript now; with `deleted`, the last time, and
    /// the transcript is marked deleted. A capture asked while one runs
    /// runs once more after it.
    pub(super) async fn transcript_capture(
        &self,
        id: &WorkspaceId,
        deleted: bool,
    ) -> anyhow::Result<()> {
        self.transcript_capture_within(id, deleted, capture_timeout())
            .await
    }

    /// A last capture before a forced delete: waited for only briefly.
    pub(super) async fn transcript_capture_forced(&self, id: &WorkspaceId) -> anyhow::Result<()> {
        self.transcript_capture_within(id, true, FORCED_WAIT).await
    }

    /// `transcript_capture`, given up after `wait`; a capture still under
    /// way is stopped then.
    async fn transcript_capture_within(
        &self,
        id: &WorkspaceId,
        deleted: bool,
        wait: std::time::Duration,
    ) -> anyhow::Result<()> {
        match tokio::time::timeout(wait, self.capture_serially(id, deleted)).await {
            Ok(r) => r,
            Err(_) => anyhow::bail!("the capture took longer than {} s", wait.as_secs()),
        }
    }

    async fn capture_serially(&self, id: &WorkspaceId, deleted: bool) -> anyhow::Result<()> {
        let turn = self
            .captures
            .turns
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .clone();
        let held = match turn.try_lock() {
            Ok(h) => h,
            Err(_) if !deleted => {
                self.captures.again.lock().unwrap().insert(id.clone());
                return Ok(());
            }
            Err(_) => turn.lock().await,
        };
        let mut r = self.capture_once(id, deleted).await;
        while r.is_ok() && !deleted && self.captures.again.lock().unwrap().remove(id) {
            r = self.capture_once(id, false).await;
        }
        drop(held);
        r
    }

    async fn capture_once(&self, id: &WorkspaceId, deleted: bool) -> anyhow::Result<()> {
        let w = self.require(id)?;
        let mut meta = self.transcript_meta(&w);
        let kept = self.transcript_put(&meta, false).await?;
        let kept: BTreeMap<String, u64> = kept.into_iter().map(|l| (l.name, l.size)).collect();
        // A sandbox whose agents never started has no conversation; one
        // stopped is started for the capture.
        let started = w
            .agents
            .iter()
            .any(|a| a.launched && LogKind::of(&a.harness).is_some());
        let vm = match started {
            true => self.msb_for(&w)?.state(&id.sandbox_name()).await?,
            false => crate::sandbox::VmState::Missing,
        };
        if started && vm != crate::sandbox::VmState::Missing {
            meta.not_kept = self.capture_logs(&w, &kept, deleted).await?;
        }
        let reports = self.captures.reports.lock().unwrap().clone();
        for a in &mut meta.agents {
            a.final_report = reports.get(&(id.clone(), a.index)).cloned();
        }
        self.transcript_put(&meta, deleted).await?;
        Ok(())
    }

    /// What is known of `w` for its transcript, scrubbed of secrets.
    fn transcript_meta(&self, w: &Workspace) -> Meta {
        let known: Vec<Vec<u8>> = self
            .held_credentials(w)
            .unwrap_or_default()
            .into_iter()
            .map(|c| c.value.into_bytes())
            .collect();
        let said = |s: &str| clean(s, &known, MAX_SAID);
        let branches = self
            .branches
            .lock()
            .unwrap()
            .get(&w.id)
            .cloned()
            .unwrap_or_default();
        let artifacts = self
            .artifacts
            .list(&Principal::Owner, &Default::default())
            .into_iter()
            .filter(|a| a.workspace == w.id)
            .map(|a| proto::ArtifactRef {
                id: a.id,
                title: a.title,
            })
            .collect();
        Meta {
            workspace: w.id.clone(),
            name: said(&w.name),
            owner: w.owner().map(str::to_owned),
            machine: self.identity.public().to_string(),
            machine_name: self.name(),
            projects: w
                .projects
                .iter()
                .map(|p| proto::Project {
                    name: p.name.clone(),
                    repo: match &p.source {
                        dine_proto::ProjectSource::Git { url, .. } => {
                            repo_address(url).map(|u| said(&u))
                        }
                        dine_proto::ProjectSource::Empty { .. } => None,
                    },
                    branch: branches.get(&p.name).map(|b| said(b)),
                })
                .collect(),
            credentials: w.policy.credentials.clone(),
            agents: w
                .agents
                .iter()
                .map(|a| proto::Agent {
                    index: a.index,
                    harness: match &a.harness {
                        dine_proto::Harness::Claude => "claude".into(),
                        dine_proto::Harness::Codex => "codex".into(),
                        dine_proto::Harness::Preset { id } => id.clone(),
                        dine_proto::Harness::Command { .. } => "command".into(),
                    },
                    title: said(&super::notify::title_of(w, a)),
                    prompt: a.prompt.as_deref().map(said),
                    started_by: a.started_by.clone(),
                    session_id: a.session_id.clone(),
                    messages: a
                        .inbox
                        .iter()
                        .map(|m| dine_proto::AgentMessage {
                            text: said(&m.text),
                            ..m.clone()
                        })
                        .collect(),
                    final_report: None,
                    no_log: LogKind::of(&a.harness).is_none(),
                })
                .collect(),
            artifacts,
            not_kept: Vec::new(),
        }
    }

    /// Reads, scrubs and sends what is new of `w`'s agents' logs.
    async fn capture_logs(
        &self,
        w: &Workspace,
        kept: &BTreeMap<String, u64>,
        last: bool,
    ) -> anyhow::Result<Vec<String>> {
        let _reading = self.captures.reading.lock().await;
        // What the transcript holds, log by log, to keep it in its limit:
        // a log that would take it over is left out and named.
        let mut sizes = kept.clone();
        let mut not_kept = Vec::new();
        let fits = |sizes: &BTreeMap<String, u64>, name: &str, size: u64| {
            sizes
                .iter()
                .filter(|(n, _)| *n != name)
                .map(|(_, s)| s)
                .sum::<u64>()
                + size
                <= max_transcript()
        };
        let msb = self.msb_for(w)?;
        let name = w.id.sandbox_name();
        let known: Vec<Vec<u8>> = self
            .held_credentials(w)
            .unwrap_or_default()
            .into_iter()
            .map(|c| c.value.into_bytes())
            .collect();
        let fp = fingerprint(&known);
        let now = super::now_ms();
        let codex_agents = w
            .agents
            .iter()
            .filter(|a| LogKind::of(&a.harness) == Some(LogKind::Codex))
            .count();

        // Each agent's files, and how each is read.
        let mut plans: Vec<Plan> = Vec::new();
        for a in &w.agents {
            let Some(kind) = LogKind::of(&a.harness) else {
                continue;
            };
            let folder = format!("{GUEST_HOME}/{}", kind.folder(&a.cwd)?);
            let listed =
                exec_bytes(&msb, &name, &["sh", "-c", LIST, "sh", &folder], max_list()).await?;
            let mut files: Vec<Plan> = parse_list(&listed)
                .into_iter()
                .filter(|(_, p)| kind.takes(p, &a.session_id))
                .map(|(size, path)| Plan {
                    agent: a.index,
                    kind,
                    folder: folder.clone(),
                    name: format!("{}/{}/{path}", a.index, kind.word()),
                    chat: kind.chat_from(&path),
                    path,
                    size,
                    append_from: None,
                })
                .filter(|p| proto::log_name(&p.name))
                .collect();
            files.sort_by(|x, y| x.path.cmp(&y.path));
            let sent = self.captures.sent.lock().unwrap().clone();
            let chat_name = format!("{}/chat.jsonl", a.index);
            let appendable = |p: &Plan| {
                let s = sent.get(&(w.id.clone(), p.name.clone()))?;
                (s.known == fp
                    && s.capped_ms.is_none()
                    && kept.get(&p.name) == Some(&s.stored)
                    && p.size >= s.raw
                    && s.stored + (p.size - s.raw) <= max_log())
                .then(|| s.clone())
            };
            // The chat is added to only while every log it is made from is.
            let chat_sent = sent.get(&(w.id.clone(), chat_name.clone()));
            let chat_ok = chat_sent
                .is_some_and(|s| s.known == fp && kept.get(&chat_name) == Some(&s.stored))
                && files
                    .iter()
                    .filter(|p| p.chat)
                    .all(|p| appendable(p).is_some());
            for p in &mut files {
                p.append_from = match p.chat && !chat_ok {
                    true => None,
                    false => appendable(p),
                };
                // A cut log is read whole again only so often.
                let capped = sent
                    .get(&(w.id.clone(), p.name.clone()))
                    .and_then(|s| s.capped_ms)
                    .is_some_and(|t| now.saturating_sub(t) < CAPPED_EVERY_MS);
                if capped && !last && !p.chat {
                    p.size = u64::MAX;
                }
            }
            files.retain(|p| p.size != u64::MAX);
            plans.extend(files);
        }

        // One read for every range of every file.
        let mut by_folder: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for p in &plans {
            let ranges = by_folder.entry(p.folder.clone()).or_default();
            let mut push = |from: u64, len: u64| {
                ranges.extend([p.path.clone(), from.to_string(), len.to_string()]);
            };
            match &p.append_from {
                Some(s) if p.size == s.raw => {}
                Some(s) => push(s.raw, p.size - s.raw),
                None if p.size <= max_log() => push(0, p.size),
                None => {
                    push(0, head_size());
                    let tail = max_log() - head_size();
                    push(p.size - tail, tail);
                }
            }
        }
        let mut reads: HashMap<(String, String), Vec<Read>> = HashMap::new();
        for (folder, args) in by_folder {
            if args.is_empty() {
                continue;
            }
            let mut argv = vec!["sh", "-c", READ, "sh", folder.as_str()];
            argv.extend(args.iter().map(String::as_str));
            let out = exec_bytes(&msb, &name, &argv, MAX_READ).await?;
            for (path, r) in parse_read(&out)? {
                reads.entry((folder.clone(), path)).or_default().push(r);
            }
        }

        // Scrubbed, sent, and the chat made from them.
        let mut chats: BTreeMap<u32, (Vec<u8>, bool)> = BTreeMap::new();
        for p in plans {
            let got = reads
                .remove(&(p.folder.clone(), p.path.clone()))
                .unwrap_or_default();
            let (raw, consumed, capped) = match (&p.append_from, got.as_slice()) {
                (Some(s), []) => (Vec::new(), s.raw, false),
                (Some(_), [r]) => {
                    let lines = whole_lines(&r.bytes);
                    (lines.to_vec(), r.from + lines.len() as u64, false)
                }
                (None, [r]) => {
                    let lines = whole_lines(&r.bytes);
                    (lines.to_vec(), lines.len() as u64, false)
                }
                (None, [h, t]) => {
                    let joined =
                        tx::head_and_tail(&h.bytes, whole_lines(&t.bytes), p.size, max_log());
                    (joined, p.size, true)
                }
                _ => continue,
            };
            // Codex keeps every session's rollouts in one folder: with more
            // than one Codex agent, a rollout is the one whose folder it names.
            if p.kind == LogKind::Codex && codex_agents > 1 && p.append_from.is_none() {
                let first = raw.split(|&b| b == b'\n').next().unwrap_or_default();
                let cwd = w
                    .agents
                    .iter()
                    .find(|a| a.index == p.agent)
                    .map(|a| a.cwd.as_str());
                if tx::codex_cwd(first).as_deref() != cwd {
                    continue;
                }
            }
            let known2 = known.clone();
            let kind = p.kind;
            let make_chat = p.chat;
            let (clean, chat) = tokio::task::spawn_blocking(move || {
                let clean = tx::cap(tx::scrub_log(&raw, &known2), head_size(), max_log());
                let chat = match make_chat {
                    true => tx::chat_lines(kind, &clean),
                    false => Vec::new(),
                };
                (clean, chat)
            })
            .await?;
            let append = p.append_from.clone();
            let after = append.as_ref().map_or(0, |s| s.stored) + clean.len() as u64;
            if !fits(&sizes, &p.name, after) {
                not_kept.push(format!("{}: over the transcript's limit", p.name));
                continue;
            }
            sizes.insert(p.name.clone(), after);
            let stored = match &append {
                Some(s) => {
                    self.transcript_send(&w.id, &p.name, s.stored, &clean, false)
                        .await?;
                    s.stored + clean.len() as u64
                }
                None => {
                    self.transcript_send(&w.id, &p.name, 0, &clean, true)
                        .await?;
                    clean.len() as u64
                }
            };
            self.captures.sent.lock().unwrap().insert(
                (w.id.clone(), p.name.clone()),
                Sent {
                    raw: consumed,
                    stored,
                    known: fp,
                    capped_ms: capped.then_some(now),
                },
            );
            if p.chat {
                let e = chats
                    .entry(p.agent)
                    .or_insert((Vec::new(), append.is_some()));
                e.0.extend(chat);
                e.1 &= append.is_some();
            }
        }
        for (agent, (chat, append)) in chats {
            let chat_name = format!("{agent}/chat.jsonl");
            if let Some(r) = tx::final_report(&chat) {
                self.captures
                    .reports
                    .lock()
                    .unwrap()
                    .insert((w.id.clone(), agent), clean(&r, &[], MAX_SAID));
            }
            let key = (w.id.clone(), chat_name.clone());
            let prev = self.captures.sent.lock().unwrap().get(&key).cloned();
            let after = match (append, &prev) {
                (true, Some(s)) => s.stored + chat.len() as u64,
                _ => (chat.len() as u64).min(max_log()),
            };
            if !fits(&sizes, &chat_name, after) {
                not_kept.push(format!("{chat_name}: over the transcript's limit"));
                continue;
            }
            sizes.insert(chat_name.clone(), after);
            let stored = match (append, prev) {
                (true, Some(s)) if s.stored + chat.len() as u64 <= max_log() => {
                    self.transcript_send(&w.id, &chat_name, s.stored, &chat, false)
                        .await?;
                    s.stored + chat.len() as u64
                }
                _ => {
                    let chat = tx::cap(chat, head_size(), max_log());
                    self.transcript_send(&w.id, &chat_name, 0, &chat, true)
                        .await?;
                    chat.len() as u64
                }
            };
            self.captures.sent.lock().unwrap().insert(
                key,
                Sent {
                    raw: 0,
                    stored,
                    known: fp,
                    capped_ms: None,
                },
            );
        }
        Ok(not_kept)
    }

    /// Stores `meta` on the control plane (this machine's own database
    /// when it is it); returns the logs kept.
    async fn transcript_put(&self, meta: &Meta, deleted: bool) -> anyhow::Result<Vec<Log>> {
        let json = serde_json::to_string(meta)?;
        if self.is_control_plane() {
            let machine = self.identity.public().to_string();
            return self.cp_transcript_put(&meta.workspace, &json, deleted, &machine);
        }
        match self
            .ask_cp_ok(&Request::CpTranscriptPut {
                workspace: meta.workspace.clone(),
                meta: Secret(json),
                deleted,
            })
            .await?
        {
            Response::TranscriptLogs { logs } => Ok(logs),
            r => anyhow::bail!("unexpected answer {r:?}"),
        }
    }

    /// Sends `bytes` as log `name`: added at `at`, or with `replace` as a
    /// new copy of it, in pieces.
    async fn transcript_send(
        &self,
        id: &WorkspaceId,
        name: &str,
        at: u64,
        bytes: &[u8],
        replace: bool,
    ) -> anyhow::Result<()> {
        if !replace && bytes.is_empty() {
            return Ok(());
        }
        let pieces: Vec<&[u8]> = match bytes.is_empty() {
            true => vec![&[]],
            false => bytes.chunks(proto::PIECE).collect(),
        };
        let mut off = at;
        let n = pieces.len();
        for (i, piece) in pieces.into_iter().enumerate() {
            let req = Request::CpTranscriptLog {
                workspace: id.clone(),
                name: name.to_owned(),
                at: off,
                data: Secret(BASE64.encode(piece)),
                replace,
                last: i + 1 == n,
            };
            if self.is_control_plane() {
                let machine = self.identity.public().to_string();
                self.cp_transcript_log(req, &machine)?;
            } else {
                self.ask_cp_ok(&req).await?;
            }
            off += piece.len() as u64;
        }
        Ok(())
    }

    /// Marks `id`'s transcript deleted, keeping what earlier captures
    /// stored: its sandbox goes without a last capture.
    pub(super) async fn transcript_mark_deleted(&self, id: &WorkspaceId) {
        let Some(w) = self.get(id) else { return };
        let mut meta = self.transcript_meta(&w);
        let reports = self.captures.reports.lock().unwrap().clone();
        for a in &mut meta.agents {
            a.final_report = reports.get(&(id.clone(), a.index)).cloned();
        }
        if let Err(e) = self.transcript_put(&meta, true).await {
            tracing::warn!("marking the transcript of {id} deleted: {e:#}");
        }
    }

    /// Forgets what was sent of `id`'s logs: its sandbox is gone.
    pub(super) fn transcript_forget(&self, id: &WorkspaceId) {
        self.captures.forget(id);
    }

    // On the control plane.

    fn transcripts_db(&self) -> anyhow::Result<&crate::state::Db> {
        self.db
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("{} is not the fleet's control plane", self.name()))
    }

    /// `CpTranscriptPut`, from `machine`.
    pub(super) fn cp_transcript_put(
        &self,
        id: &WorkspaceId,
        json: &str,
        deleted: bool,
        machine: &str,
    ) -> anyhow::Result<Vec<Log>> {
        anyhow::ensure!(
            json.len() <= MAX_META,
            "a transcript's facts over {MAX_META} bytes"
        );
        let mut meta: Meta = serde_json::from_str(json)?;
        anyhow::ensure!(
            &meta.workspace == id,
            "the transcript names another workspace"
        );
        // A worker keeps only an agent's latest messages: those it no
        // longer holds stay as last stored.
        let db = self.transcripts_db()?;
        if let Some(old) = db.transcript(&id.to_string())?
            && let Ok(old) = serde_json::from_slice::<Meta>(&old.meta)
        {
            for a in &mut meta.agents {
                let Some(o) = old.agents.iter().find(|o| o.index == a.index) else {
                    continue;
                };
                let have: std::collections::BTreeSet<u64> =
                    a.messages.iter().map(|m| m.id).collect();
                a.messages
                    .extend(o.messages.iter().filter(|m| !have.contains(&m.id)).cloned());
                a.messages.sort_by_key(|m| m.id);
                let drop = a.messages.len().saturating_sub(MAX_MESSAGES);
                a.messages.drain(..drop);
            }
        }
        let json = serde_json::to_vec(&meta)?;
        let logs = db.transcript_put(
            &id.to_string(),
            meta.owner.as_deref(),
            machine,
            &json,
            deleted,
            super::now_ms(),
        )?;
        Ok(logs
            .into_iter()
            .map(|(name, size)| Log { name, size })
            .collect())
    }

    /// `CpTranscriptLog`, from `machine`.
    pub(super) fn cp_transcript_log(
        &self,
        req: Request,
        machine: &str,
    ) -> anyhow::Result<Response> {
        let Request::CpTranscriptLog {
            workspace,
            name,
            at,
            data,
            replace,
            last,
        } = req
        else {
            anyhow::bail!("not a transcript log");
        };
        anyhow::ensure!(proto::log_name(&name), "{name:?} is not a log's name");
        let data = BASE64.decode(data.0.as_bytes())?;
        let floor = env_u64("DINE_TRANSCRIPT_DISK_FLOOR_MIB").unwrap_or(DISK_FLOOR_MIB);
        if let Some((_, free)) = crate::disk::space(&self.data_dir)
            && free < floor
        {
            anyhow::bail!(
                "the transcript store is full: the control plane has {free} MiB of disk free and keeps {floor} MiB"
            );
        }
        anyhow::ensure!(
            data.len() <= proto::PIECE,
            "a piece over {} bytes",
            proto::PIECE
        );
        self.transcripts_db()?
            .transcript_piece(crate::state::TranscriptWrite {
                workspace: &workspace.to_string(),
                machine,
                name: &name,
                at,
                data: &data,
                replace,
                last,
                max_log: max_log(),
                max_transcript: max_transcript(),
                max_total: env_u64("DINE_TRANSCRIPT_TOTAL").unwrap_or(proto::DEFAULT_TOTAL),
            })?;
        Ok(Response::Ok)
    }

    fn transcript_of(&self, row: crate::state::TranscriptRow) -> anyhow::Result<Transcript> {
        Ok(Transcript {
            meta: serde_json::from_slice(&row.meta)?,
            created_ms: row.created_ms,
            updated_ms: row.updated_ms,
            deleted_ms: row.deleted_ms,
            logs: row
                .logs
                .into_iter()
                .map(|(name, size)| Log { name, size })
                .collect(),
        })
    }

    /// The transcript of `id`, when `p` may see it.
    fn transcript_seen(
        &self,
        p: &Principal,
        id: &WorkspaceId,
    ) -> anyhow::Result<crate::state::TranscriptRow> {
        let users = self.profile().users;
        self.transcripts_db()?
            .transcript(&id.to_string())?
            .filter(|r| p.sees_owner(&users, r.owner.as_deref()))
            .ok_or_else(|| anyhow::anyhow!("no transcript of {id}"))
    }

    pub(super) fn transcript_list(
        &self,
        p: &Principal,
        query: Option<String>,
        before: Option<(u64, WorkspaceId)>,
    ) -> anyhow::Result<Response> {
        let query = query.unwrap_or_default();
        anyhow::ensure!(
            query.len() <= proto::MAX_QUERY,
            "the search is longer than {} bytes",
            proto::MAX_QUERY
        );
        let users = self.profile().users;
        let (mut transcripts, mut bytes, mut more) = (Vec::new(), 0, false);
        for row in self.transcripts_db()?.transcripts()? {
            // Newest first, by time then workspace: past the last one sent.
            let at = (row.updated_ms, row.workspace.clone());
            if before
                .as_ref()
                .is_some_and(|(u, w)| at >= (*u, w.to_string()))
            {
                continue;
            }
            if !p.sees_owner(&users, row.owner.as_deref()) {
                continue;
            }
            let t = self.transcript_of(row)?;
            if !t.matches(&query) {
                continue;
            }
            let size = serde_json::to_vec(&t)?.len();
            if !transcripts.is_empty() && bytes + size > list_bytes() {
                more = true;
                break;
            }
            bytes += size;
            transcripts.push(t);
        }
        Ok(Response::Transcripts { transcripts, more })
    }

    pub(super) fn transcript_get(
        &self,
        p: &Principal,
        id: &WorkspaceId,
    ) -> anyhow::Result<Response> {
        let row = self.transcript_seen(p, id)?;
        Ok(Response::Transcript {
            transcript: self.transcript_of(row)?,
        })
    }

    pub(super) fn transcript_read(
        &self,
        p: &Principal,
        id: &WorkspaceId,
        name: &str,
        offset: u64,
    ) -> anyhow::Result<Response> {
        anyhow::ensure!(proto::log_name(name), "{name:?} is not a log's name");
        self.transcript_seen(p, id)?;
        let (data, size) = self
            .transcripts_db()?
            .transcript_read(&id.to_string(), name, offset, proto::PIECE)?
            .ok_or_else(|| anyhow::anyhow!("the transcript of {id} keeps no {name}"))?;
        Ok(Response::TranscriptBytes {
            data: BASE64.encode(&data),
            size,
        })
    }

    pub(super) fn transcript_delete(
        &self,
        p: &Principal,
        id: &WorkspaceId,
    ) -> anyhow::Result<Response> {
        self.transcript_seen(p, id)?;
        self.transcripts_db()?.transcript_delete(&id.to_string())?;
        Ok(Response::Ok)
    }
}

impl Daemon {
    /// At start: each workspace with no stored log yet (made before
    /// transcripts existed, or whose captures all failed) is captured once,
    /// one at a time. A stopped or paused one is started for it and stopped
    /// again; its agents are not started. What fails is tried again at the
    /// next start.
    pub(super) async fn transcript_backfill(self: Arc<Self>) {
        let wait = env_u64("DINE_TRANSCRIPT_BACKFILL_MS").unwrap_or(60_000);
        tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
        let ids: Vec<WorkspaceId> = self.workspaces.lock().unwrap().keys().cloned().collect();
        let (mut done, mut failed) = (0, 0);
        for id in ids {
            match self.backfill_one(&id).await {
                Ok(true) => done += 1,
                Ok(false) => {}
                Err(e) => {
                    failed += 1;
                    tracing::warn!("transcript of {id} at start: {e:#}");
                }
            }
        }
        if done + failed > 0 {
            tracing::info!(
                "captured the transcripts of {done} workspaces at start; {failed} failed and are tried again at the next start"
            );
        }
    }

    /// Whether it captured `id`'s transcript.
    async fn backfill_one(&self, id: &WorkspaceId) -> anyhow::Result<bool> {
        let Some(w) = self.get(id) else {
            return Ok(false);
        };
        if !w
            .agents
            .iter()
            .any(|a| a.launched && LogKind::of(&a.harness).is_some())
        {
            return Ok(false);
        }
        let kept = self
            .transcript_put(&self.transcript_meta(&w), false)
            .await?;
        if !kept.is_empty() {
            return Ok(false);
        }
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let w = self.require(id)?;
        if matches!(
            w.state,
            dine_proto::SandboxState::Creating | dine_proto::SandboxState::Failed
        ) {
            return Ok(false);
        }
        let msb = self.msb_for(&w)?;
        let was = msb.state(&id.sandbox_name()).await?;
        if was == crate::sandbox::VmState::Missing {
            return Ok(false);
        }
        let r = self.transcript_capture(id, false).await;
        if was != crate::sandbox::VmState::Running
            && let Err(e) = msb.stop(&id.sandbox_name()).await
        {
            tracing::warn!("stopping {id} again after its transcript: {e:#}");
        }
        r.map(|()| true)
    }
}

#[cfg(test)]
mod tests {
    use super::repo_address;

    #[test]
    fn a_repository_s_address_keeps_no_user_query_or_fragment() {
        for (url, want) in [
            (
                "https://alice:pw@github.com/example/widget.git",
                "https://github.com/example/widget.git",
            ),
            (
                "https://gitlab.example.com/g/r?private_token=x#top",
                "https://gitlab.example.com/g/r",
            ),
            (
                "git@github.com:example/widget.git",
                "github.com:example/widget.git",
            ),
        ] {
            assert_eq!(repo_address(url).as_deref(), Some(want), "{url}");
        }
    }
}
