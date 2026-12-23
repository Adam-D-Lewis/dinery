//! Messages for agents (`dine send`, the app, and dine's own notes): kept
//! in the agent's record until it is ready, then typed into its terminal.
//! An agent whose prompt hook tells what it took (`Proof::Prompt`) has a
//! message read only once it submitted that text, and gets it typed in
//! again until then; any other has it read when its turn starts. Typing
//! straight into a terminal loses what arrives while the agent works or
//! dined restarts; this does not.

use super::Daemon;
use crate::messages::{
    MAX_ATTEMPTS, holds_only, in_turn, left_in_box, mark_read, next, proves, push, ready_for,
    shows_typed, taken,
};
use crate::presets::{Input, InputBox, Paste};
use crate::sandbox::As;
use dine_proto::term::{TermDecoder, TermFrame};
use dine_proto::{AgentId, AgentMessage, AgentStatus, AttachHello, Attempt, SandboxState};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How often waiting messages are looked at.
const EVERY: Duration = Duration::from_secs(1);
/// The longest one delivery may take.
const DELIVER_MAX: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Deliveries {
    /// Agents a message is being typed into now.
    busy: std::collections::HashSet<AgentId>,
    /// Agents that did not take input when last looked at, and when to
    /// look again: each look is a command run in the sandbox.
    later: std::collections::HashMap<AgentId, u64>,
}

/// How long dined waits to look again at an agent that took no input.
const LOOK_AGAIN_MS: u64 = 3_000;

impl Daemon {
    /// Queues `text` for `agent`, not before `not_before_ms`.
    pub(super) fn queue_message(
        &self,
        agent: &AgentId,
        text: &str,
        from: &str,
        not_before_ms: Option<u64>,
    ) -> anyhow::Result<u64> {
        self.queue(agent, text, from, not_before_ms, false)
    }

    /// `queue_message`; with `now`, typed in at once even while it works.
    pub(super) fn queue(
        &self,
        agent: &AgentId,
        text: &str,
        from: &str,
        not_before_ms: Option<u64>,
        now_too: bool,
    ) -> anyhow::Result<u64> {
        self.queue_with(agent, text, from, not_before_ms, now_too, false)
    }

    fn queue_with(
        &self,
        agent: &AgentId,
        text: &str,
        from: &str,
        not_before_ms: Option<u64>,
        now_too: bool,
        idle_only: bool,
    ) -> anyhow::Result<u64> {
        let w = self.require(&agent.workspace)?;
        let a = w
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .ok_or_else(|| anyhow::anyhow!("no agent {agent}"))?;
        if a.stopped {
            anyhow::bail!("{agent} was stopped; start it again first");
        }
        let now = super::now_ms();
        let mut queued = Err("no agent".to_string());
        self.update(&agent.workspace, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                queued = push(&mut a.inbox, text, from, now, not_before_ms, now_too);
                // Marked under the same lock, before any delivery sees it.
                if let (Ok(id), true) = (&queued, idle_only)
                    && let Some(m) = a.inbox.iter_mut().find(|m| m.id == *id)
                {
                    m.idle_only = true;
                }
            }
        });
        let id = queued.map_err(anyhow::Error::msg)?;
        tracing::info!("{agent}: message {id} from {from} queued");
        Ok(id)
    }

    /// `queue_message`; with `idle_only`, typed in only while the agent is
    /// idle, never while it waits for input (an orchestrator's message).
    pub(super) fn queue_from(
        &self,
        agent: &AgentId,
        text: &str,
        from: &str,
        idle_only: bool,
    ) -> anyhow::Result<u64> {
        self.queue_with(agent, text, from, None, false, idle_only)
    }

    pub(super) fn agent_messages(&self, agent: &AgentId) -> anyhow::Result<Vec<AgentMessage>> {
        let w = self.require(&agent.workspace)?;
        w.agents
            .iter()
            .find(|a| a.index == agent.index)
            .map(|a| a.inbox.clone())
            .ok_or_else(|| anyhow::anyhow!("no agent {agent}"))
    }

    pub(super) async fn messages_loop(self: Arc<Self>) {
        let every = std::env::var("DINE_MESSAGES_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(EVERY, Duration::from_millis);
        loop {
            tokio::time::sleep(every).await;
            if !self.draining() {
                self.deliver_messages();
            }
        }
    }

    /// Marks what was read, and starts typing each ready agent's next
    /// message.
    fn deliver_messages(self: &Arc<Self>) {
        let now = super::now_ms();
        let waiting: Vec<crate::model::Workspace> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.agents.iter().any(|a| !a.inbox.is_empty()))
            .cloned()
            .collect();
        for w in waiting {
            for a in w.agents.iter().filter(|a| !a.inbox.is_empty()) {
                let agent = w.agent_id(a);
                let mut inbox = a.inbox.clone();
                if mark_read(&mut inbox, &a.turns) {
                    self.update(&w.id, |w| {
                        if let Some(b) = w.agents.iter_mut().find(|b| b.index == agent.index) {
                            mark_read(&mut b.inbox, &b.turns);
                        }
                    });
                    tracing::info!("{agent}: took its message");
                }
                let can = w.state == SandboxState::Running
                    && !self.pausing(&w.id)
                    && !a.stopped
                    && !matches!(a.status, AgentStatus::Exited { .. })
                    // A stalled agent is not stopped by dine: what its
                    // owner sends with `now` reaches it.
                    && a.unseen_since.is_none();
                let ready = ready_for(&inbox, a.status, a.since, now);
                let preset = a.harness.preset_id().and_then(crate::presets::find);
                // One that loses the proof of what is typed while it works
                // is typed into only idle.
                let in_turn = in_turn(a.status, a.since, &a.turns)
                    && preset.is_none_or(|p| p.types_mid_turn());
                // How long it has been idle, for a message to be typed in
                // again: never into a question it waits on, which the
                // message was not sent to answer.
                let idle_ms = match ready && a.status == AgentStatus::Idle {
                    true => a.since.map_or(u64::MAX, |s| now.saturating_sub(s)),
                    false => 0,
                };
                let asks = a.status == AgentStatus::NeedsInput;
                let Some(id) = next(&inbox, now, ready, in_turn, idle_ms, asks).filter(|_| can)
                else {
                    continue;
                };
                {
                    let mut d = self.deliveries.lock().unwrap();
                    if d.later.get(&agent).is_some_and(|t| now < *t)
                        || !d.busy.insert(agent.clone())
                    {
                        continue;
                    }
                    d.later.remove(&agent);
                }
                let Some(m) = inbox.iter().find(|m| m.id == id) else {
                    self.deliveries.lock().unwrap().busy.remove(&agent);
                    continue;
                };
                // What a pause ended of its work, told with this message.
                let told = a.ended_by_pause.clone();
                let text = crate::pause::told_of_ended(&told, &m.text);
                // Waiting for its person, the agent shows a question this
                // message may answer: no box to look for, and no prompt
                // hook to tell that it took it.
                let how = How {
                    proof: !asks
                        && a.proof_config >= crate::presets::PROOF_CONFIG
                        && preset.is_some_and(|p| {
                            p.proves(&text, a.prompt_hook_seen)
                                && !log_shared(&w, a, p)
                                && !(p.log_skips_repeats() && repeats(&inbox, m))
                        }),
                    input: preset.map(|p| p.input).filter(|_| !asks),
                    left: left_in_box(&inbox),
                    paste: preset.map_or(Paste::Whole, |p| p.paste),
                    again: m
                        .attempts
                        .iter()
                        .any(|t| t.hash == dine_proto::prompt_hash(&text)),
                    enter_only_last: m.attempts.last().is_some_and(|t| t.enter_only),
                };
                let (d, w) = (self.clone(), w.clone());
                tokio::spawn(async move {
                    d.type_in(&w, &agent, id, &text, told, how).await;
                    d.deliveries.lock().unwrap().busy.remove(&agent);
                });
            }
        }
    }

    /// Types message `id` (as `text`) into `agent`'s terminal once.
    async fn type_in(
        self: &Arc<Self>,
        w: &crate::model::Workspace,
        agent: &AgentId,
        id: u64,
        text: &str,
        told: Vec<String>,
        how: How,
    ) {
        // Typed in before: what the program took meanwhile first. A prompt
        // it submitted while dined was away is kept by its session and told
        // to a watcher as it attaches; dined's own watcher may not have heard
        // it yet (a dined just started again). Before, the message was typed
        // in again at once, and the agent got it twice.
        if self.typed_before(agent, id) {
            if let Err(e) = self.hear_kept_proofs(w, agent).await {
                tracing::debug!("{agent}: message {id} waits: its session's proofs: {e:#}");
                return;
            }
            if self.read(agent, id) {
                return;
            }
        }
        // A status after typing began is the agent taking it.
        let at = super::now_ms();
        let attempt = attempt_id();
        // Kept before the first key goes in: a dined that dies while it
        // types knows, once back, that this was typed and how to prove it.
        let begin = |proofs: bool, enter_only: bool| {
            let proof = proofs && how.proof;
            self.update(&agent.workspace, |w| {
                let Some(b) = w.agents.iter_mut().find(|b| b.index == agent.index) else {
                    return;
                };
                if let Some(m) = b.inbox.iter_mut().find(|m| m.id == id) {
                    m.delivered_ms = Some(at);
                    m.answer_due = true;
                    m.proof = proof;
                    m.attempts.push(Attempt {
                        id: attempt.clone(),
                        hash: dine_proto::prompt_hash(text),
                        at_ms: at,
                        told: told.clone(),
                        entered: false,
                        enter_only,
                    });
                    if proof && m.attempts.len() >= MAX_ATTEMPTS {
                        tracing::warn!(
                            "{agent}: message {id} typed in for the last time ({MAX_ATTEMPTS}); not taken, it stays unread"
                        );
                    }
                }
                // Told once it is typed in, or with a proof, once taken.
                if !proof {
                    b.ended_by_pause.retain(|e| !told.contains(e));
                }
            });
            proof.then(|| attempt.clone())
        };
        let typed =
            tokio::time::timeout(DELIVER_MAX, self.type_message(w, agent, text, &how, begin)).await;
        match typed {
            Ok(Ok(Typed::NotReady(why))) => {
                tracing::debug!("{agent}: message {id} waits: {why}");
                let again = super::now_ms() + LOOK_AGAIN_MS;
                self.deliveries
                    .lock()
                    .unwrap()
                    .later
                    .insert(agent.clone(), again);
                return;
            }
            Ok(Ok(Typed::NotEntered)) => {
                tracing::warn!(
                    "{agent}: message {id} did not show in its input box; not entered, typed in again later"
                );
                return;
            }
            Ok(Ok(Typed::Entered)) => {}
            Ok(Err(e)) => {
                tracing::warn!("{agent}: delivering message {id}: {e:#}");
                return;
            }
            Err(_) => {
                tracing::warn!("{agent}: delivering message {id} took over {DELIVER_MAX:?}");
                return;
            }
        }
        note_delivered(self, agent, id, at, &attempt);
        tracing::info!("{agent}: message {id} delivered");
    }

    /// The session says the agent's program submitted a prompt: the message
    /// it proves taken is read.
    pub(super) fn on_took(&self, agent: &AgentId, took: &dine_proto::Took) {
        let now = super::now_ms();
        // The guest sends these: one naming more attempts than a session
        // keeps is no session's, and the record is written only for one
        // that reads a message, never for each of a flood.
        if took.attempts.len() > TOOK_ATTEMPTS {
            return;
        }
        // Only this agent's own hook stands for it: another program run in
        // its session (an agent as its tool) reports under its own name.
        let ours = self
            .workspaces
            .lock()
            .unwrap()
            .get(&agent.workspace)
            .is_some_and(|w| {
                w.agents
                    .iter()
                    .find(|b| b.index == agent.index)
                    .and_then(|b| b.harness.preset_id())
                    .and_then(crate::presets::find)
                    .is_some_and(|p| took.by.as_deref() == Some(p.reporter().as_str()))
            });
        if !ours {
            return;
        }
        self.note_prompt_hook(agent);
        let reads = self
            .workspaces
            .lock()
            .unwrap()
            .get(&agent.workspace)
            .is_some_and(|w| {
                w.agents
                    .iter()
                    .find(|b| b.index == agent.index)
                    .is_some_and(|b| proves(&b.inbox, took))
            });
        if !reads {
            return;
        }
        let mut read = None;
        self.update(&agent.workspace, |w| {
            let Some(b) = w.agents.iter_mut().find(|b| b.index == agent.index) else {
                return;
            };
            read = taken(&mut b.inbox, took, now);
            let Some(m) = read.and_then(|id| b.inbox.iter().find(|m| m.id == id)) else {
                return;
            };
            let told: Vec<String> = m
                .attempts
                .iter()
                .filter(|a| a.hash == took.hash)
                .flat_map(|a| a.told.clone())
                .collect();
            b.ended_by_pause.retain(|e| !told.contains(e));
        });
        if let Some(id) = read {
            tracing::info!("{agent}: took message {id}");
        }
    }

    /// Whether message `id` of `agent` was typed in before (it has an attempt).
    fn typed_before(&self, agent: &AgentId, id: u64) -> bool {
        self.message(agent, id, |m| !m.attempts.is_empty())
    }

    /// Whether message `id` of `agent` is read.
    fn read(&self, agent: &AgentId, id: u64) -> bool {
        self.message(agent, id, |m| m.read_ms.is_some())
    }

    fn message(&self, agent: &AgentId, id: u64, f: impl Fn(&AgentMessage) -> bool) -> bool {
        self.get(&agent.workspace).is_some_and(|w| {
            w.agents
                .iter()
                .find(|b| b.index == agent.index)
                .and_then(|b| b.inbox.iter().find(|m| m.id == id))
                .is_some_and(f)
        })
    }

    /// Hears every prompt `agent`'s session kept (`TermFrame::Took`), as a
    /// watcher does on attach, each applied (`on_took`): the session tells
    /// them all before its first status.
    async fn hear_kept_proofs(
        &self,
        w: &crate::model::Workspace,
        agent: &AgentId,
    ) -> anyhow::Result<()> {
        let mut child = self
            .msb_for(w)?
            .exec_stream(
                &w.id.sandbox_name(),
                As::Agent,
                &["dine-guest", "session", "attach", &agent.to_string()],
            )
            .await?;
        let mut stdin = child.stdin.take().expect("piped");
        let mut stdout = child.stdout.take().expect("piped");
        let hello = AttachHello {
            interactive: false,
            cols: 0,
            rows: 0,
            activity: false,
            proofs: true,
            from: None,
        };
        let heard = async {
            stdin.write_all(&TermFrame::Hello(hello).encode()).await?;
            let (mut dec, mut buf) = (TermDecoder::default(), [0u8; 4096]);
            loop {
                while let Some(f) = dec.next_frame()? {
                    match f {
                        TermFrame::Took(t) => self.on_took(agent, &t),
                        TermFrame::Status(_) | TermFrame::Exit(_) => return Ok(()),
                        _ => {}
                    }
                }
                let n = stdout.read(&mut buf).await?;
                anyhow::ensure!(n > 0, "its session ended before its status");
                dec.push(&buf[..n]);
            }
        };
        let r = tokio::time::timeout(ANSWER, heard).await;
        let _ = child.kill().await;
        r.map_err(|_| anyhow::anyhow!("its session did not answer within {ANSWER:?}"))?
    }

    /// The agent's prompt hook works: it reported a prompt. Kept, so a
    /// message to an agent whose hook may be missing (`Hook::OnceSeen`)
    /// waits for its proof from then on.
    fn note_prompt_hook(&self, agent: &AgentId) {
        let seen = self
            .workspaces
            .lock()
            .unwrap()
            .get(&agent.workspace)
            .is_none_or(|w| {
                w.agents
                    .iter()
                    .find(|b| b.index == agent.index)
                    .is_none_or(|b| b.prompt_hook_seen)
            });
        if !seen {
            self.update(&agent.workspace, |w| {
                if let Some(b) = w.agents.iter_mut().find(|b| b.index == agent.index) {
                    b.prompt_hook_seen = true;
                }
            });
        }
    }

    /// Types `text` into `agent`'s terminal as a paste, then Enter, as a
    /// typist attached to its session. Through a session that keeps proofs
    /// (a dine-guest that has them), with `input` looked at on its screen:
    /// typed only into an empty input box, and Enter only once the text
    /// shows in it. `begin` runs before the first key, told whether the
    /// session keeps proofs; the attempt it returns goes to the session
    /// first.
    async fn type_message(
        &self,
        w: &crate::model::Workspace,
        agent: &AgentId,
        text: &str,
        how: &How,
        begin: impl FnOnce(bool, bool) -> Option<String>,
    ) -> anyhow::Result<Typed> {
        let mut child = self
            .msb_for(w)?
            .exec_stream(
                &w.id.sandbox_name(),
                As::Agent,
                &["dine-guest", "session", "attach", &agent.to_string()],
            )
            .await?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let typed = Typist::new(stdin, stdout).typing(text, how, begin).await;
        let _ = child.kill().await;
        typed
    }
}

/// The most attempts a session names with a prompt (its own `ATTEMPTS`
/// is 16).
const TOOK_ATTEMPTS: usize = 64;

/// How a message is typed in and known to be taken (`presets::Preset`).
struct How {
    /// Its agent's prompt hook tells what it took (`Proof::Prompt`).
    proof: bool,
    input: Option<Input>,
    /// What typings without their Enter may have left in the input box
    /// (`messages::left_in_box`).
    left: Vec<String>,
    paste: Paste,
    /// Typed in before, and not taken.
    again: bool,
    /// Its last typing was Enter alone.
    enter_only_last: bool,
}

/// What came of one typing.
enum Typed {
    /// Nothing typed: the agent does not take input now.
    NotReady(&'static str),
    /// Typed in, and Enter pressed.
    Entered,
    /// Typed in, but it never showed in the input box: no Enter.
    NotEntered,
}

/// A message was typed in and entered: it waits for its answer, unless a
/// turn ended while it was typed in.
fn note_delivered(d: &Daemon, agent: &AgentId, id: u64, at: u64, attempt: &str) {
    d.update(&agent.workspace, |w| {
        let Some(b) = w.agents.iter_mut().find(|b| b.index == agent.index) else {
            return;
        };
        let answered = b.turns.ended.is_some_and(|e| e > at);
        if let Some(m) = b.inbox.iter_mut().find(|m| m.id == id) {
            m.answer_due = !answered;
            if let Some(a) = m.attempts.iter_mut().find(|a| a.id == attempt) {
                a.entered = true;
            }
        }
    });
}

/// Whether another agent of `a`'s sandbox, of the same program in the same
/// folder, writes the same file of prompts `a`'s proof is read from: its
/// prompt could stand for `a`'s.
fn log_shared(
    w: &crate::model::Workspace,
    a: &crate::model::Agent,
    p: &crate::presets::Preset,
) -> bool {
    p.prompt_log().is_some()
        && w.agents
            .iter()
            .any(|b| b.index != a.index && !b.stopped && b.harness == a.harness && b.cwd == a.cwd)
}

/// Whether `m` has the text of the message typed in before it: an agent
/// whose file of prompts skips a repeat (Amp) records no proof of it.
fn repeats(inbox: &[AgentMessage], m: &AgentMessage) -> bool {
    inbox
        .iter()
        .filter(|o| o.id < m.id && o.delivered_ms.is_some())
        .max_by_key(|o| o.delivered_ms)
        .is_some_and(|o| dine_proto::prompt_hash(&o.text) == dine_proto::prompt_hash(&m.text))
}

/// Whether the first line an input box shows is what a typing without its
/// Enter left (`left`, the first lines of those typings): that line, cut
/// where the screen wraps it, or a paste Claude Code shows folded.
fn ours(first: &str, left: &[String]) -> bool {
    !left.is_empty()
        && (first.starts_with("[Pasted text #")
            || left
                .iter()
                .any(|l| !first.is_empty() && l.starts_with(first)))
}

/// A new attempt's id: 128 random bits, in hex.
fn attempt_id() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("the system's randomness");
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// How long a typist waits for the session to answer.
const ANSWER: Duration = Duration::from_secs(5);
/// How long a paste has to show in the input box before Enter.
const SHOWS: Duration = Duration::from_secs(3);

/// A typist attached to an agent's session (interactive, size 0 by 0, so
/// the terminal keeps the size its viewers have).
struct Typist<W> {
    stdin: W,
    frames: tokio::sync::mpsc::Receiver<TermFrame>,
}

impl<W: tokio::io::AsyncWrite + Unpin> Typist<W> {
    fn new(stdin: W, mut stdout: impl tokio::io::AsyncRead + Unpin + Send + 'static) -> Self {
        let (tx, frames) = tokio::sync::mpsc::channel(16);
        // Read all along, keeping only what a typist needs: a session holds
        // back its output from a client that falls behind.
        tokio::spawn(async move {
            let (mut dec, mut buf) = (TermDecoder::default(), vec![0u8; 32 * 1024]);
            loop {
                let n = match stdout.read(&mut buf).await {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                dec.push(&buf[..n]);
                while let Ok(Some(f)) = dec.next_frame() {
                    let keep = matches!(
                        f,
                        TermFrame::Proofs(_) | TermFrame::Status(_) | TermFrame::Screen(_)
                    );
                    if keep && tx.send(f).await.is_err() {
                        return;
                    }
                }
            }
        });
        Typist { stdin, frames }
    }

    async fn send(&mut self, frames: &[TermFrame]) -> anyhow::Result<()> {
        for f in frames {
            self.stdin.write_all(&f.encode()).await?;
        }
        Ok(self.stdin.flush().await?)
    }

    /// The next frame the session sends that `pick` takes, within `ANSWER`.
    async fn answer<T>(
        &mut self,
        mut pick: impl FnMut(TermFrame) -> Option<T>,
    ) -> anyhow::Result<T> {
        let deadline = tokio::time::Instant::now() + ANSWER;
        loop {
            let f = tokio::time::timeout_at(deadline, self.frames.recv())
                .await
                .map_err(|_| anyhow::anyhow!("its session did not answer"))?
                .ok_or_else(|| anyhow::anyhow!("its session closed the stream"))?;
            if let Some(t) = pick(f) {
                return Ok(t);
            }
        }
    }

    async fn screen(&mut self) -> anyhow::Result<String> {
        self.send(&[TermFrame::ScreenRequest]).await?;
        self.answer(|f| match f {
            TermFrame::Screen(s) => Some(s),
            _ => None,
        })
        .await
    }

    async fn input_box(
        &mut self,
        read: fn(&str) -> Option<InputBox>,
    ) -> anyhow::Result<Option<InputBox>> {
        Ok(read(&self.screen().await?))
    }

    async fn typing(
        mut self,
        text: &str,
        how: &How,
        begin: impl FnOnce(bool, bool) -> Option<String>,
    ) -> anyhow::Result<Typed> {
        let hello = AttachHello {
            interactive: true,
            cols: 0,
            rows: 0,
            activity: false,
            proofs: true,
            from: None,
        };
        self.send(&[TermFrame::Hello(hello)]).await?;
        // A session that keeps proofs says so before its first status.
        // Of a level that has everything dined relies on (`PROOFS_LEVEL`):
        // one of an earlier build keeps the turn rule.
        let mut proofs = false;
        self.answer(|f| match f {
            TermFrame::Proofs(level) => {
                proofs = level >= dine_proto::term::PROOFS_LEVEL;
                None
            }
            TermFrame::Status(_) => Some(()),
            _ => None,
        })
        .await?;
        let (read, clear) = match how.input {
            Some(Input::Box { read, clear }) if proofs => (Some(read), clear),
            _ => (None, &[][..]),
        };
        if let Some(read) = read {
            match self.input_box(read).await? {
                Some(InputBox::Empty) => {}
                // What an earlier typing left there, which never got its
                // Enter: cleared with the keys that clear the agent's box
                // (Esc twice in Claude Code), then typed afresh. Anyone
                // else's draft is left alone, as is all text in a box dine
                // knows no keys to clear.
                Some(InputBox::Holds(shown))
                    if !clear.is_empty()
                        && ours(shown.lines().next().unwrap_or_default(), &how.left) =>
                {
                    for key in clear {
                        self.send(&[TermFrame::Data(key.to_vec())]).await?;
                        tokio::time::sleep(Duration::from_millis(300)).await;
                    }
                    if self.input_box(read).await? != Some(InputBox::Empty) {
                        return Ok(Typed::NotReady("what an earlier typing left did not clear"));
                    }
                }
                Some(InputBox::Holds(_)) => {
                    return Ok(Typed::NotReady("its input box holds text"));
                }
                None => return Ok(Typed::NotReady("its screen shows no input box")),
            }
        }
        let text: String = text.chars().filter(|c| *c != '\x1b').collect();
        // Typed in before, by an agent whose box dine cannot read: if the
        // text still shows at the bottom of its screen, the paste went in
        // and only its Enter was lost (one typed while it still started):
        // Enter alone, or the text would be in its box twice. Never twice
        // in a row: the text shown may be one from before.
        let waiting = read.is_none()
            && how.again
            && !how.enter_only_last
            && shows_typed(&self.screen().await?, &text);
        let attempt = begin(proofs, waiting);
        if let Some(a) = attempt {
            self.send(&[TermFrame::Expect(a)]).await?;
        }
        if !waiting {
            for part in how.paste.split(&text) {
                let paste = format!("\x1b[200~{part}\x1b[201~");
                let frames: Vec<TermFrame> = TermFrame::data_frames(paste.as_bytes()).collect();
                self.send(&frames).await?;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            tokio::time::sleep(Duration::from_millis(450)).await;
        }
        if let Some(read) = read {
            let deadline = tokio::time::Instant::now() + SHOWS;
            // Only this paste: one typed before that showed late, or a
            // draft begun meanwhile, would go in with it.
            while !matches!(self.input_box(read).await?, Some(InputBox::Holds(shown)) if holds_only(&shown, &text))
            {
                if tokio::time::Instant::now() >= deadline {
                    return Ok(Typed::NotEntered);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        self.send(&[TermFrame::Data(b"\r".to_vec())]).await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        Ok(Typed::Entered)
    }
}
