//! Notifications on a running machine: notices from agents, sandboxes,
//! schedules and machines go through `route` into the outbox, and one task
//! delivers them: the bell, Web Push, and email (sent by the machine that
//! holds the SMTP password; the others hand it their emails).

use super::{Daemon, now, now_ms};
use crate::authz::{Principal, authorize};
use crate::client::Client;
use crate::fsutil::write_private;
use crate::model::Workspace;
use crate::net;
use crate::notify::email::{self, Envelope};
use crate::notify::message::{self, Asked, Gate};
use crate::notify::outbox::{Batch, Entry, Outbox};
use crate::notify::watch::{Change, Expiries, Expiry, Presence, Pressure};
use crate::notify::{Audience, Delivery, inbox::Inbox, route, smtp};
use crate::push::{self, Message, Subscription, VapidKey};
use dine_proto::delegate::Caller;
use dine_proto::notify::{
    Channel, Choice, EventKind, Mail, Notice, OWNER, Settings, Smtp, valid_address,
};
use dine_proto::profile::ProfileChange;
use dine_proto::{AgentId, AgentStatus, Harness, MachineInfo, Request, Response};
use iroh::PublicKey;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_SUBSCRIPTIONS: usize = 64;
/// Notices that arrive together go out together: the delivery task waits
/// this long after being woken.
const SETTLE: Duration = Duration::from_secs(2);
const MEMORY_EVERY: Duration = Duration::from_secs(60);
/// How often connections' token end dates are looked at.
const EXPIRY_EVERY: Duration = Duration::from_secs(3600);
/// How often GitHub feeds are fetched for notifications when no app shows
/// them: about 10 of GitHub's 5000 points an hour each time.
const GITHUB_EVERY: Duration = Duration::from_secs(5 * 60);
const MAX_PASSWORD: usize = 1024;
/// How long `dine notify` waits to say what happened to its message.
const MESSAGE_WAIT: Duration = Duration::from_secs(20);

pub use crate::notify::RateLimit;

pub(super) struct PushState {
    vapid: VapidKey,
    subs: Vec<(Subscription, Option<PublicKey>)>,
    /// Whose settings each subscription follows, by endpoint. Missing: the
    /// owner's (subscriptions made before people had settings).
    subjects: BTreeMap<String, String>,
    /// `push.sealed`, sealed with the data directory's other secrets
    /// (`state::Sealed`): the signing key and the subscriptions' auth
    /// secrets would let a copy of the data directory send the owner pushes.
    path: PathBuf,
    sealed: crate::state::Sealed,
    /// `push.json`, where an older dine kept the same in the clear. Kept up
    /// to date until `retire_legacy`, so an older build put back by a
    /// failed update still finds it.
    legacy: Option<PathBuf>,
}

/// The sealed push state, in the data directory.
pub(super) const PUSH_FILE: &str = "push.sealed";
/// Where an older dine kept it in the clear.
const LEGACY_PUSH_FILE: &str = "push.json";

#[derive(Serialize, Deserialize)]
struct PushFile {
    vapid: String,
    subs: Vec<(Subscription, Option<String>)>,
    #[serde(default)]
    subjects: BTreeMap<String, String>,
}

impl PushState {
    /// `legacy_ok`: `push.json` may be taken (the machine never sealed its
    /// push key: `KeySource::bound_marker` is not there yet).
    pub(super) fn load(data: &Path, sealed: &crate::state::Sealed, legacy_ok: bool) -> PushState {
        let path = data.join(PUSH_FILE);
        let legacy = data.join(LEGACY_PUSH_FILE);
        let bytes = match sealed.read(&path) {
            Ok(Some(b)) => Some(b),
            // Never written sealed yet: what an older dine kept, if any.
            Ok(None) if legacy_ok => std::fs::read(&legacy).ok(),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!("{e:#}; making a new push key (browsers subscribe again)");
                None
            }
        };
        let file: Option<PushFile> = bytes.and_then(|b| serde_json::from_slice(&b).ok());
        let legacy = (legacy_ok && legacy.exists()).then_some(legacy);
        let restored =
            file.and_then(|f| Some((VapidKey::from_b64(&f.vapid).ok()?, f.subs, f.subjects)));
        let state = match restored {
            Some((vapid, subs, subjects)) => PushState {
                vapid,
                subs: subs
                    .into_iter()
                    .map(|(s, c)| (s, c.and_then(|c| c.parse().ok())))
                    .collect(),
                subjects,
                path,
                sealed: sealed.clone(),
                legacy,
            },
            None => PushState {
                vapid: VapidKey::generate(),
                subs: Vec::new(),
                subjects: BTreeMap::new(),
                path,
                sealed: sealed.clone(),
                legacy,
            },
        };
        let _ = state.save();
        state
    }

    fn save(&self) -> anyhow::Result<()> {
        let file = PushFile {
            vapid: self.vapid.to_b64(),
            subs: self
                .subs
                .iter()
                .map(|(s, c)| (s.clone(), c.map(|c| c.to_string())))
                .collect(),
            subjects: self.subjects.clone(),
        };
        let bytes = serde_json::to_vec(&file)?;
        self.sealed.write(&self.path, &bytes)?;
        if let Some(legacy) = &self.legacy {
            write_private(legacy, &bytes)?;
        }
        Ok(())
    }

    /// Whether a copy in the clear is still kept up to date.
    pub(super) fn has_legacy(&self) -> bool {
        self.legacy.is_some()
    }

    /// Removes the copy an older dine kept in the clear, once this build has
    /// outlived an update's health check (`state::seal_after`).
    pub(super) fn retire_legacy(&mut self) {
        if let Some(legacy) = self.legacy.take() {
            match std::fs::remove_file(&legacy) {
                Ok(()) => {
                    tracing::info!("removed {}: the push key is sealed now", legacy.display())
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("removing {}: {e}", legacy.display()),
            }
        }
    }

    pub(super) fn private_b64(&self) -> String {
        self.vapid.to_b64()
    }

    /// A machine joining a fleet takes the fleet's VAPID key, so one browser
    /// subscription works with every machine.
    pub(super) fn adopt(&mut self, private_b64: &str) -> anyhow::Result<()> {
        self.vapid = VapidKey::from_b64(private_b64)?;
        self.subs.clear();
        self.subjects.clear();
        self.save()
    }

    pub(super) fn retain_clients(&mut self, keep: impl Fn(&PublicKey) -> bool) {
        let before = self.subs.len();
        self.subs.retain(|(_, c)| c.as_ref().is_none_or(&keep));
        if self.subs.len() != before {
            self.forget_orphans();
            let _ = self.save();
        }
    }

    fn forget_orphans(&mut self) {
        let live: Vec<String> = self.subs.iter().map(|(s, _)| s.endpoint.clone()).collect();
        self.subjects.retain(|e, _| live.contains(e));
    }

    fn of(&self, subject: &str) -> Vec<Subscription> {
        self.subs
            .iter()
            .filter(|(s, _)| {
                self.subjects.get(&s.endpoint).map_or(OWNER, String::as_str) == subject
            })
            .map(|(s, _)| s.clone())
            .collect()
    }
}

/// Everything the notification task keeps, apart from push subscriptions.
/// The SMTP password's name among the database's secrets.
pub const SMTP_SECRET: &str = "smtp-password";

pub(super) struct Notifier {
    outbox: Mutex<Outbox>,
    inbox: Mutex<Inbox>,
    presence: Mutex<Presence>,
    presence_path: PathBuf,
    pressure: Mutex<Pressure>,
    /// Which tokens' end dates were told of.
    expiries: Mutex<Expiries>,
    expiries_path: PathBuf,
    /// The SMTP password, sealed in the control plane's database (which
    /// sends the email), apart from the credentials sandboxes may be granted.
    db: Option<Arc<crate::state::Db>>,
    wake: tokio::sync::Notify,
    /// What each sandbox may send with `dine notify`.
    messages: Mutex<Gate>,
    /// Tells two messages of one millisecond apart.
    seq: std::sync::atomic::AtomicU64,
}

impl Notifier {
    pub(super) fn open(data: &Path, db: Option<Arc<crate::state::Db>>) -> Notifier {
        let presence_path = data.join("notify-presence.json");
        let expiries_path = data.join("notify-expiries.json");
        Notifier {
            outbox: Mutex::new(Outbox::open(&data.join("notify-outbox.json"))),
            inbox: Mutex::new(Inbox::open(&data.join("notify-inbox.json"))),
            presence: Mutex::new(
                std::fs::read(&presence_path)
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or_default(),
            ),
            presence_path,
            pressure: Mutex::default(),
            expiries: Mutex::new(
                std::fs::read(&expiries_path)
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or_default(),
            ),
            expiries_path,
            db,
            wake: tokio::sync::Notify::new(),
            messages: Mutex::default(),
            seq: Default::default(),
        }
    }

    fn password(&self) -> Option<String> {
        self.db.as_ref()?.secret_get(SMTP_SECRET).ok().flatten()
    }

    fn set_password(&self, pw: Option<&str>) -> anyhow::Result<()> {
        let db = self.db.as_ref().ok_or_else(|| {
            anyhow::anyhow!("mail settings are kept on the fleet's control plane")
        })?;
        match pw {
            Some(pw) => db.secret_put(SMTP_SECRET, pw)?,
            None => db.secret_remove(SMTP_SECRET)?,
        }
        Ok(())
    }
}

/// What a status change is worth telling, if anything.
pub fn announcement(old: AgentStatus, new: AgentStatus) -> Option<EventKind> {
    match (old, new) {
        (_, AgentStatus::NeedsInput) if old != new => Some(EventKind::NeedsInput),
        (AgentStatus::Working, AgentStatus::Idle) => Some(EventKind::Finished),
        (o, AgentStatus::Exited { code }) if !matches!(o, AgentStatus::Exited { .. }) => {
            Some(match code {
                0 => EventKind::Finished,
                _ => EventKind::AgentFailed,
            })
        }
        _ => None,
    }
}

/// `announcement` for an agent running `harness`: a shell announces nothing.
pub fn announcement_for(
    harness: &Harness,
    old: AgentStatus,
    new: AgentStatus,
) -> Option<EventKind> {
    if harness.is_shell() {
        return None;
    }
    announcement(old, new)
}

/// Whose notification settings a principal changes and reads.
pub(super) fn subject_of(p: &Principal) -> anyhow::Result<String> {
    match p {
        Principal::User { email, .. } => Ok(email.clone()),
        Principal::Owner | Principal::Client(_) | Principal::LanOpen => Ok(OWNER.to_owned()),
        _ => anyhow::bail!("not allowed"),
    }
}

/// The app's page of run `run` of schedule `schedule` (a workflow's runs
/// have their own pages).
fn run_link(schedule: &str, run: &str) -> String {
    match dine_proto::agents::def_of_run_key(schedule) {
        Some(def) => format!("/agents/{def}/runs/{run}"),
        None => format!("/schedules/{schedule}/runs/{run}"),
    }
}

/// What an agent is called in a notice, as the app lists it.
/// The agent of `w` that asked, by its session (`$DINE_SESSION`), else its
/// first. The session only picks among the sandbox's own agents.
pub(super) fn asking_agent(w: &Workspace, from: Option<String>) -> Option<&crate::model::Agent> {
    from.and_then(|f| f.parse::<AgentId>().ok())
        .filter(|a| a.workspace == w.id)
        .and_then(|a| w.agents.iter().find(|x| x.index == a.index))
        .or(w.agents.first())
}

pub(super) fn title_of(w: &Workspace, a: &crate::model::Agent) -> String {
    if let Some(name) = &a.name {
        return name.clone();
    }
    let projects: Vec<&str> = w.projects.iter().map(|p| p.name.as_str()).collect();
    crate::notify::agent_title(a.prompt.as_deref(), &projects, &w.name)
}

impl Daemon {
    /// Saves a notice for everyone it concerns; the delivery task takes it from there.
    pub(super) fn notice(&self, n: Notice, audience: Audience) {
        let profile = self.profile();
        self.deliver_later(
            n.clone(),
            route(&audience, n.kind, &profile.users, &profile.notify),
        );
    }

    /// Saves one notice's deliveries in the outbox and wakes the delivery task.
    fn deliver_later(&self, n: Notice, deliveries: Vec<Delivery>) {
        let at = now_ms();
        let entries: Vec<Entry> = deliveries
            .into_iter()
            .map(|d| Entry::new(n.clone(), &d.subject, d.channel, d.address, at))
            .collect();
        if entries.is_empty() {
            return;
        }
        match self.notifier.outbox.lock().unwrap().add(entries, at) {
            Ok(0) => {}
            Ok(_) => self.notifier.wake.notify_one(),
            Err(e) => tracing::error!("saving a notification: {e}"),
        }
    }

    pub(super) fn notice_now(
        &self,
        id: String,
        kind: EventKind,
        title: String,
        text: String,
        link: String,
    ) -> Notice {
        Notice {
            id,
            kind,
            at_ms: now_ms(),
            machine: self.name(),
            title,
            text: email::scrub(&text),
            link,
            untrusted: false,
        }
    }

    /// A message from an agent: its text whole, as checked by `message::Gate`
    /// or cut by `message::body_of_answer`, never a scrubbed preview.
    fn message_now(&self, id: String, title: String, text: String, link: String) -> Notice {
        Notice {
            id,
            kind: EventKind::Message,
            at_ms: now_ms(),
            machine: self.name(),
            title,
            text,
            link,
            untrusted: false,
        }
    }

    fn agent_link(&self, agent: &AgentId) -> String {
        format!("/a/{}/{agent}", self.identity.public())
    }

    /// Called on every agent status change, with the time it took effect.
    pub(super) fn maybe_notify(
        &self,
        w: &Workspace,
        agent: &AgentId,
        old: AgentStatus,
        new: AgentStatus,
        since_ms: u64,
    ) {
        let Some(a) = w.agents.iter().find(|a| a.index == agent.index) else {
            return;
        };
        let Some(kind) = announcement_for(&a.harness, old, new) else {
            return;
        };
        if !self
            .notify_limit
            .lock()
            .unwrap()
            .allow(&agent.to_string(), std::time::Instant::now())
        {
            return;
        }
        let text = match new {
            AgentStatus::Exited { code } if code < 0 => {
                format!(
                    "Agent {agent} stopped: its terminal session vanished without an exit code."
                )
            }
            AgentStatus::Exited { code } => format!("Agent {agent} exited with code {code}."),
            _ => self
                .activity
                .lock()
                .unwrap()
                .get(agent)
                .cloned()
                .unwrap_or_else(|| format!("Agent {agent}.")),
        };
        let mut n = self.notice_now(
            format!("agent:{agent}:{}:{since_ms}", kind.slug()),
            kind,
            title_of(w, a),
            text,
            self.agent_link(agent),
        );
        // The text may be the agent's own last line.
        n.untrusted = w.bare.is_some();
        self.notice(n, Audience::of(a.started_by.as_deref()));
    }

    /// Something about this machine only an owner can set right, on every
    /// owner's bell. `what` tells kinds apart; each is said once per day.
    pub fn warn_owners(&self, what: &str, title: &str, text: &str) {
        let day = now_ms() / 86_400_000;
        let n = self.notice_now(
            format!("machine:{what}:{day}"),
            EventKind::NeedsInput,
            title.to_owned(),
            text.to_owned(),
            format!("/h/{}", self.identity.public()),
        );
        self.notice(n, Audience::Owners);
    }

    /// dine found that `agent` needs someone (it stalled, or dine stopped
    /// restarting it): the bell of whoever started it says why. `what`
    /// tells kinds apart in the notice's id.
    pub(super) fn agent_needs_you(&self, w: &Workspace, agent: &AgentId, why: &str, what: &str) {
        let Some(a) = w.agents.iter().find(|a| a.index == agent.index) else {
            return;
        };
        // A few a minute per agent, whatever its guest does.
        if !self
            .notify_limit
            .lock()
            .unwrap()
            .allow(&format!("{agent}:needs-you"), std::time::Instant::now())
        {
            return;
        }
        let n = self.notice_now(
            format!("agent:{agent}:{what}:{}", now_ms()),
            EventKind::NeedsInput,
            title_of(w, a),
            why.to_owned(),
            self.agent_link(agent),
        );
        self.notice(n, Audience::of(a.started_by.as_deref()));
    }

    /// A message the sandbox `caller` sends its owner with `dine notify`.
    /// It names no recipient: it goes to whoever owns the sandbox.
    pub(super) async fn agent_message(
        &self,
        caller: &Caller,
        title: Option<String>,
        text: String,
        asked: Asked,
        from: Option<String>,
    ) -> anyhow::Result<Response> {
        let w = self
            .get(&caller.workspace)
            .ok_or_else(|| anyhow::anyhow!("this sandbox is being removed"))?;
        if w.bare.is_some_and(|b| !b.notify) {
            anyhow::bail!(dine_proto::bare::NO_NOTIFY);
        }
        let m = self
            .notifier
            .messages
            .lock()
            .unwrap()
            .admit(
                &w.id.to_string(),
                title.as_deref(),
                &text,
                std::time::Instant::now(),
            )
            .map_err(anyhow::Error::msg)?;
        let agent = asking_agent(&w, from);
        let title = m
            .title
            .unwrap_or_else(|| agent.map_or_else(|| w.name.clone(), |a| title_of(&w, a)));
        let link = self
            .run_link_of(&w.id)
            .or_else(|| agent.map(|a| self.agent_link(&w.agent_id(a))))
            .unwrap_or_else(|| format!("/h/{}", self.identity.public()));
        let at = now_ms();
        let seq = self
            .notifier
            .seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = format!("message:{}:{at}:{seq}", w.id);
        let mut n = self.message_now(id.clone(), title, m.text, link);
        n.untrusted = w.bare.is_some();
        let profile = self.profile();
        let ds = message::deliveries(w.owner(), asked, &profile.users, &profile.notify);
        self.deliver_later(n, ds);
        Ok(Response::Notified {
            lines: self.message_report(&id, asked).await,
        })
    }

    /// Waits until each delivery of notice `id` was tried once (or a few
    /// seconds pass), and says what happened on each channel.
    async fn message_report(&self, id: &str, asked: Asked) -> Vec<String> {
        let until = std::time::Instant::now() + MESSAGE_WAIT;
        loop {
            let (lines, settled) = {
                let o = self.notifier.outbox.lock().unwrap();
                let mine: Vec<_> = o
                    .entries()
                    .iter()
                    .filter(|e| e.notice.id == id)
                    .map(|e| (e.channel, &e.state, e.attempts))
                    .collect();
                let settled = mine.iter().all(|(_, s, tries)| {
                    *tries > 0 || !matches!(s, crate::notify::outbox::State::Pending)
                });
                (message::report(&mine, self.sends_mail(), asked), settled)
            };
            if settled || std::time::Instant::now() >= until {
                return lines;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// The page of the scheduled or workflow run whose agent works in
    /// sandbox `ws`, the newest if several.
    fn run_link_of(&self, ws: &dine_proto::WorkspaceId) -> Option<String> {
        let (schedule, run) = self.run_of(ws)?;
        Some(run_link(&schedule, &run))
    }

    /// The scheduled or workflow run (its schedule key and id) the sandbox
    /// `ws` was started for, the latest if several.
    pub(super) fn run_of(&self, ws: &dine_proto::WorkspaceId) -> Option<(String, String)> {
        let g = self.schedules.lock().unwrap();
        let run = g
            .runs
            .iter()
            .filter(|r| r.agent.as_ref().is_some_and(|a| a.workspace == *ws))
            .max_by_key(|r| r.created_ms)?;
        Some((run.schedule.clone(), run.id.clone()))
    }

    /// Called when a sandbox enters the failed state.
    pub(super) fn sandbox_failed(&self, w: &Workspace, why: Option<&str>) {
        // A sandbox whose agents were all deleted links to its machine.
        let (title, link) = match w.agents.first() {
            Some(a) => (title_of(w, a), self.agent_link(&w.agent_id(a))),
            None => {
                let projects: Vec<&str> = w.projects.iter().map(|p| p.name.as_str()).collect();
                (
                    crate::notify::agent_title(None, &projects, &w.name),
                    format!("/h/{}", self.identity.public()),
                )
            }
        };
        let n = self.notice_now(
            format!("sandbox:{}:failed:{}", w.id, now_ms()),
            EventKind::SandboxFailed,
            title,
            why.unwrap_or("It stopped with an error.").to_owned(),
            link,
        );
        self.notice(n, Audience::of(w.owner()));
    }

    /// Called when a scheduled run ends. A skipped run says nothing.
    pub(super) fn run_ended(
        &self,
        s: &dine_proto::schedule::Schedule,
        run: &dine_proto::schedule::Run,
        status: dine_proto::schedule::RunStatus,
        message: Option<&str>,
        output: Option<&str>,
    ) {
        use dine_proto::schedule::RunStatus;
        let def = s
            .target
            .agent_def
            .as_deref()
            .and_then(|id| self.agent_def(id));
        let reports = def.as_ref().is_some_and(|d| d.notify);
        let Some(kind) = message::run_result(status, reports) else {
            return;
        };
        let title = match (&def, s.name.is_empty()) {
            // A custom agent's own words for "done", e.g. "Email digest ready".
            (Some(d), _) if status == RunStatus::Succeeded => d.done_title(),
            (_, true) => "Scheduled run".to_owned(),
            (_, false) => s.name.clone(),
        };
        let link = run_link(&s.id, &run.id);
        let id = format!("run:{}:{}", run.id, kind.slug());
        // Told to whoever started it by hand, else the schedule's owner.
        let to = match run.started_by.as_deref() {
            Some(OWNER) => None,
            Some(email) => Some(email),
            None => s.owner.as_deref(),
        };
        // A bare run's answer and output are the agent's own words.
        let untrusted = run
            .agent
            .as_ref()
            .and_then(|a| self.get(&a.workspace))
            .is_some_and(|w| w.bare.is_some());
        if kind == EventKind::Message {
            // The workflow reports: its whole answer is the message.
            let text = output.filter(|o| !o.trim().is_empty()).map_or_else(
                || "It finished without an answer.".to_owned(),
                message::body_of_answer,
            );
            let mut n = self.message_now(id, title, text, link);
            n.untrusted = untrusted;
            return self.notice(n, Audience::of(to));
        }
        let mut text = message.unwrap_or_default().to_owned();
        if status == RunStatus::TimedOut && text.is_empty() {
            text = "It timed out.".into();
        }
        // The preview keeps the end, so the reason goes last.
        if let Some(o) = output.filter(|o| !o.trim().is_empty()) {
            text = format!("{}\n{text}", email::scrub(o));
        }
        let mut n = self.notice_now(id, kind, title, text, link);
        n.untrusted = untrusted;
        self.notice(n, Audience::of(to));
    }

    /// Called after each try to reach another machine of the fleet.
    pub(super) fn machine_seen(&self, m: &MachineInfo, answered: bool) {
        let change = {
            let mut p = self.notifier.presence.lock().unwrap();
            let c = match answered {
                true => p.answered(&m.id, now_ms()),
                false => p.missed(&m.id, now_ms()),
            };
            if c.is_some()
                && let Err(e) = serde_json::to_vec(&*p)
                    .map_err(std::io::Error::other)
                    .and_then(|b| write_private(&self.notifier.presence_path, &b))
            {
                tracing::error!("saving which machines answer: {e}");
            }
            c
        };
        let Some(change) = change else {
            return;
        };
        let mut fleet: Vec<String> = self.other_machines().into_iter().map(|m| m.id).collect();
        fleet.push(self.identity.public().to_string());
        if crate::notify::watch::reporter(&fleet, &m.id)
            != Some(&self.identity.public().to_string())
        {
            return;
        }
        let (kind, since, text) = match change {
            Change::Offline { since_ms } => (
                EventKind::MachineOffline,
                since_ms,
                format!(
                    "{} has not answered {} since it last did.",
                    m.name,
                    self.name()
                ),
            ),
            Change::Back { since_ms } => (
                EventKind::MachineBack,
                since_ms,
                format!("{} answers {} again.", m.name, self.name()),
            ),
        };
        let mut n = self.notice_now(
            format!("machine:{}:{}:{since}", m.id, kind.slug()),
            kind,
            m.name.clone(),
            text,
            format!("/h/{}", m.id),
        );
        n.machine = m.name.clone();
        self.notice(n, Audience::Owners);
    }

    /// Checks this machine's memory every minute.
    async fn memory_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(MEMORY_EVERY).await;
            let pct = tokio::task::spawn_blocking(|| {
                let g = crate::usage::group(
                    Path::new("/sys/fs/cgroup"),
                    &std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default(),
                );
                let mem = crate::resize::host_memory();
                crate::notify::watch::memory_used_pct(g, mem)
            })
            .await
            .ok()
            .flatten();
            let Some(pct) = pct else { continue };
            let at = now_ms();
            if self.notifier.pressure.lock().unwrap().observe(pct, at) {
                let me = self.identity.public().to_string();
                let n = self.notice_now(
                    format!("memory:{me}:{at}"),
                    EventKind::MemoryPressure,
                    self.name(),
                    format!(
                        "{pct}% of its memory is in use. Stop or shrink a sandbox to make room."
                    ),
                    format!("/h/{me}"),
                );
                self.notice(n, Audience::Owners);
            }
        }
    }

    pub(super) fn start_notify_tasks(self: &Arc<Self>) {
        tokio::spawn(self.clone().deliver_loop());
        tokio::spawn(self.clone().memory_loop());
        tokio::spawn(self.clone().github_loop());
        tokio::spawn(self.clone().expiry_loop());
    }

    /// Looks at connections' token end dates now and every hour.
    async fn expiry_loop(self: Arc<Self>) {
        let mut tick = tokio::time::interval(EXPIRY_EVERY);
        loop {
            tick.tick().await;
            self.tell_expiries(now());
        }
    }

    /// Tells each connection's person a week before its token expires, and
    /// when it has: once per token and end date, across restarts. The
    /// control plane does it, which holds the vault.
    fn tell_expiries(&self, now: u64) {
        let Ok(vault) = self.vault.list() else {
            return;
        };
        let tokens: Vec<(String, u64)> = vault
            .iter()
            .filter_map(|c| Some((c.name.clone(), c.connection.as_ref()?.expires?)))
            .collect();
        let due = {
            let mut e = self.notifier.expiries.lock().unwrap();
            let before = e.clone();
            let due = e.due(&tokens, now);
            if *e != before
                && let Err(err) = serde_json::to_vec(&*e)
                    .map_err(std::io::Error::other)
                    .and_then(|b| write_private(&self.notifier.expiries_path, &b))
            {
                tracing::error!("saving which token end dates were told of: {err}");
            }
            due
        };
        for (name, ends, what) in due {
            let Some(c) = vault.iter().find(|c| c.name == name) else {
                continue;
            };
            let (Some(audience), Some(info)) = (
                self.cred_audience(&name),
                super::connectors::connection_info(c),
            ) else {
                continue;
            };
            let service = dine_proto::connectors::token_provider(&info.provider)
                .map_or(info.provider.as_str(), |p| p.name.as_str());
            let date = crate::connect::date(ends);
            let (slug, text) = match what {
                Expiry::Soon => (
                    "soon",
                    format!(
                        "Its token expires on {date}. Make a new one in {service} and connect it in Settings > Connectors before then, so agents keep working."
                    ),
                ),
                Expiry::Expired => (
                    "expired",
                    format!(
                        "Its token expired on {date}, so agents can no longer use it. Make a new one in {service} and connect it again in Settings > Connectors."
                    ),
                ),
            };
            let n = self.notice_now(
                format!("connection-expiry:{name}:{ends}:{slug}"),
                EventKind::ConnectionExpired,
                info.label,
                text,
                format!("/settings/connectors?machine={}", self.identity.public()),
            );
            self.notice(n, audience);
        }
    }

    /// Who hears about credential `cred`: the person it belongs to,
    /// or the owners for one of the machine's own; nobody when its person
    /// was taken off the list.
    pub(super) fn cred_audience(&self, cred: &str) -> Option<Audience> {
        if !crate::scope::is_tagged(cred) {
            return Some(Audience::Owners);
        }
        let users = self.profile().users;
        users
            .keys()
            .find(|e| cred.starts_with(&crate::scope::tag(e)))
            .map(|email| Audience::Person(email.clone()))
    }

    /// Fetches each GitHub feed every few minutes while anyone wants "GitHub:
    /// needs you", and turns what newly needs a person into notices. A feed
    /// the app is showing is fresher already, and is not asked again.
    async fn github_loop(self: Arc<Self>) {
        let mut news = self.pulls.news();
        let mut tick = tokio::time::interval(GITHUB_EVERY);
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let profile = self.profile();
                    let Ok(creds) = self.github_creds(&Principal::Owner) else { continue };
                    let wanted = creds.iter().any(|(c, _)| {
                        self.cred_audience(&c.name).is_some_and(|a| {
                            !route(&a, EventKind::GithubNeedsYou, &profile.users, &profile.notify).is_empty()
                        })
                    });
                    if wanted && let Err(e) = self.github_feeds(false, &Principal::Owner).await {
                        tracing::warn!("GitHub feeds: {e}");
                    }
                }
                n = news.recv() => match n {
                    Ok(n) => self.github_news(n),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                },
            }
        }
    }

    fn github_news(&self, n: crate::pulls::News) {
        let Some(audience) = self.cred_audience(&n.cred) else {
            return;
        };
        for it in n.items {
            let link = match it.kind {
                dine_proto::pulls::Kind::Pull => format!("/github/pr/{}/{}", it.repo, it.number),
                dine_proto::pulls::Kind::Issue => "/github/needs-you".to_owned(),
            };
            let why: Vec<&str> = it.reasons.iter().map(|r| r.label()).collect();
            let notice = self.notice_now(
                format!(
                    "github:{}:{}#{}:{}",
                    n.login, it.repo, it.number, it.updated
                ),
                EventKind::GithubNeedsYou,
                format!("{}#{} {}", it.repo, it.number, it.title),
                format!("{}.", why.join(", ")),
                link,
            );
            self.notice(notice, audience.clone());
        }
    }

    /// Connection `c`'s provider refused its refresh token: its person is
    /// asked to reconnect it, once per stored token.
    pub(super) fn connection_expired(&self, c: &crate::vault::Credential) {
        let Some(audience) = self.cred_audience(&c.name) else {
            return;
        };
        let Some(info) = super::connectors::connection_info(c) else {
            return;
        };
        let n = self.notice_now(
            format!("connection:{}:{}", c.name, self.vault.added(&c.name)),
            EventKind::ConnectionExpired,
            info.label,
            "Its provider no longer accepts it (revoked, or expired). Reconnect it so agents can use it again.".into(),
            format!("/settings/connectors?machine={}", self.identity.public()),
        );
        self.notice(n, audience);
    }

    fn smtp(&self) -> Option<Smtp> {
        self.profile().notify.smtp
    }

    /// Whether this machine sends the fleet's email.
    fn sends_mail(&self) -> bool {
        self.smtp()
            .is_some_and(|s| s.machine == self.identity.public().to_string())
    }

    /// Delivers what is due, then sleeps until something new or the next due time.
    async fn deliver_loop(self: Arc<Self>) {
        loop {
            let sends = self.sends_mail();
            let due = self.notifier.outbox.lock().unwrap().due(now_ms(), sends);
            for b in due {
                let keys = b.keys();
                let result = self.deliver(b).await;
                let mut o = self.notifier.outbox.lock().unwrap();
                let saved = match result {
                    Ok(()) => o.sent(&keys, now_ms()),
                    Err((why, permanent)) => {
                        tracing::warn!("notification not delivered: {why}");
                        o.failed(&keys, &why, permanent, now_ms())
                    }
                };
                if let Err(e) = saved {
                    tracing::error!("saving the outbox: {e}");
                }
            }
            let next = self
                .notifier
                .outbox
                .lock()
                .unwrap()
                .next_due_ms(now_ms(), self.sends_mail());
            let wait = next.map_or(Duration::from_secs(3600), |t| {
                Duration::from_millis(t.saturating_sub(now_ms()).max(500))
            });
            if tokio::time::timeout(wait, self.notifier.wake.notified())
                .await
                .is_ok()
            {
                tokio::time::sleep(SETTLE).await;
            }
        }
    }

    /// One batch. An error says why, and whether trying again is pointless.
    async fn deliver(self: &Arc<Self>, b: Batch) -> Result<(), (String, bool)> {
        match b {
            Batch::One(e) => match e.channel {
                Channel::InApp => {
                    let e = *e;
                    let r = self
                        .notifier
                        .inbox
                        .lock()
                        .unwrap()
                        .add(&e.subject, e.notice);
                    self.changed();
                    r.map_err(|e| (e.to_string(), false))
                }
                Channel::Push => self.push_to(&e.subject, &e.notice).await,
                Channel::Email => Err(("email is sent in batches".into(), true)),
            },
            Batch::Mail { address, entries } => {
                let notices: Vec<Notice> = entries.into_iter().map(|e| e.notice).collect();
                self.mail(&address, &notices, None).await.map_err(|e| {
                    let permanent = e.permanent();
                    (e.to_string(), permanent)
                })
            }
            Batch::Relay(entries) => self.relay(entries).await,
        }
    }

    async fn mail(
        &self,
        to: &str,
        notices: &[Notice],
        subject: Option<&str>,
    ) -> Result<(), smtp::SmtpError> {
        let Some(s) = self.smtp() else {
            return Err(smtp::SmtpError::Garbled("no mail server is set".into()));
        };
        let password = self.notifier.password();
        let app_url = self.link_base();
        let message = email::compose(
            notices,
            &Envelope {
                from: &s.from,
                to,
                app_url: &app_url,
                date: jiff::Timestamp::now(),
                subject,
            },
        );
        let to = to.to_owned();
        tokio::task::spawn_blocking(move || {
            let login = match (s.username.is_empty(), &password) {
                (true, _) => None,
                (false, Some(p)) => Some(smtp::Login {
                    username: &s.username,
                    password: p,
                }),
                (false, None) => {
                    return Err(smtp::SmtpError::Refused {
                        code: 530,
                        text: "this machine holds no SMTP password; enter it in Settings, Notifications".into(),
                    });
                }
            };
            smtp::send(
                &smtp::Server {
                    host: &s.host,
                    port: s.port,
                    security: s.security,
                    login,
                },
                &s.from,
                &to,
                &message,
            )
        })
        .await
        .map_err(|e| smtp::SmtpError::Garbled(e.to_string()))?
    }

    /// Hands emails to the machine that sends them.
    async fn relay(&self, entries: Vec<Entry>) -> Result<(), (String, bool)> {
        let Some(s) = self.smtp() else {
            return Err(("no mail server is set".into(), true));
        };
        let Some(m) = self
            .other_machines()
            .into_iter()
            .find(|m| m.id == s.machine)
        else {
            return Err((
                "the machine that sends email is not in the fleet".into(),
                false,
            ));
        };
        let mails: Vec<Mail> = entries
            .into_iter()
            .filter_map(|e| {
                Some(Mail {
                    to: e.address?,
                    subject: e.subject,
                    notice: e.notice,
                })
            })
            .collect();
        let go = async {
            let conn = self.dial(&m, net::FLEET_ALPN).await?;
            let r = Client::from_stream(net::open_stream(&conn).await?)
                .request(&Request::NotifyRelay { mails })
                .await;
            conn.close(0u32.into(), b"relayed");
            r
        };
        match tokio::time::timeout(Duration::from_secs(20), go).await {
            Ok(Ok(Response::Ok)) => Ok(()),
            Ok(Ok(Response::Error { message })) => Err((message, false)),
            Ok(Ok(other)) => Err((format!("unexpected reply {other:?}"), false)),
            Ok(Err(e)) => Err((format!("{} did not take the emails: {e:#}", m.name), false)),
            Err(_) => Err((format!("{} did not answer", m.name), false)),
        }
    }

    async fn push_to(self: &Arc<Self>, subject: &str, n: &Notice) -> Result<(), (String, bool)> {
        let (subs, vapid) = {
            let p = self.push.lock().unwrap();
            (p.of(subject), p.private_b64())
        };
        if subs.is_empty() {
            return Ok(());
        }
        let msg = Message {
            title: n.headline().chars().take(80).collect(),
            body: n
                .text
                .lines()
                .next()
                .map_or_else(|| format!("On {}.", n.machine), str::to_owned)
                .chars()
                .take(160)
                .collect(),
            machine: self.identity.public().to_string(),
            agent: n.link.clone(),
            link: n.link.clone(),
        };
        let vapid = VapidKey::from_b64(&vapid).expect("stored VAPID key is valid");
        let http = push::http_client().map_err(|e| (format!("push client: {e:#}"), false))?;
        let mut failed = None;
        for sub in subs {
            match push::send(&http, &vapid, &sub, &msg, now()).await {
                // The browser dropped this subscription: forget it.
                Ok(404 | 410) => {
                    let mut p = self.push.lock().unwrap();
                    p.subs.retain(|(s, _)| s.endpoint != sub.endpoint);
                    p.forget_orphans();
                    let _ = p.save();
                }
                Ok(status) if !(200..300).contains(&status) => {
                    failed = Some(format!("the push service answered {status}"));
                }
                Ok(_) => {}
                Err(e) => failed = Some(format!("push: {e:#}")),
            }
        }
        failed.map_or(Ok(()), |f| Err((f, false)))
    }

    pub(super) fn push_key(&self, client: Option<PublicKey>) -> Response {
        let p = self.push.lock().unwrap();
        let subscriptions = p.subs.iter().filter(|(_, c)| *c == client).count();
        Response::PushKey {
            key: p.vapid.public_b64(),
            subscriptions,
        }
    }

    pub(super) fn push_subscribe(
        &self,
        sub: Subscription,
        client: Option<PublicKey>,
        who: &Principal,
    ) -> anyhow::Result<Response> {
        if !push::valid_endpoint(&sub.endpoint) {
            anyhow::bail!("{} is not a push service dine sends to", sub.endpoint);
        }
        let subject = subject_of(who)?;
        let mut p = self.push.lock().unwrap();
        p.subs.retain(|(s, _)| s.endpoint != sub.endpoint);
        if p.subs.len() >= MAX_SUBSCRIPTIONS {
            anyhow::bail!("too many push subscriptions on this machine");
        }
        p.subjects.insert(sub.endpoint.clone(), subject);
        p.subs.push((sub, client));
        p.save()?;
        Ok(Response::Ok)
    }

    pub(super) fn push_unsubscribe(&self, endpoint: &str) -> anyhow::Result<Response> {
        let mut p = self.push.lock().unwrap();
        p.subs.retain(|(s, _)| s.endpoint != endpoint);
        p.forget_orphans();
        p.save()?;
        Ok(Response::Ok)
    }

    fn settings(&self, p: &Principal) -> anyhow::Result<Settings> {
        let subject = subject_of(p)?;
        let notify = self.profile().notify;
        let prefs = notify.prefs(&subject);
        let owner = subject == OWNER;
        let smtp_editable = authorize(
            p,
            &Request::SmtpSet {
                smtp: None,
                password: None,
            },
            now(),
        );
        Ok(Settings {
            address: match owner {
                true => prefs.address.clone(),
                false => Some(subject.clone()),
            },
            address_editable: owner,
            events: EventKind::ALL
                .into_iter()
                .map(|kind| Choice {
                    kind,
                    label: kind.label().to_owned(),
                    channels: prefs.channels(kind),
                })
                .collect(),
            // The mail server is the owner's to see and set.
            smtp: notify.smtp.filter(|_| smtp_editable),
            password_here: self.notifier.password().is_some(),
            smtp_editable,
            subject,
        })
    }

    pub(super) async fn handle_notify(
        self: &Arc<Self>,
        req: Request,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        match req {
            Request::NotifyGet => {}
            Request::NotifySet { mut prefs } => {
                let subject = subject_of(p)?;
                if subject != OWNER {
                    prefs.address = None;
                }
                self.profile_update(ProfileChange::SetNotify { subject, prefs })?;
            }
            Request::SmtpSet { smtp, password } => self.smtp_set(smtp, password)?,
            Request::SmtpTest => self.smtp_test(p).await?,
            Request::Inbox => {
                return Ok(Response::Inbox {
                    items: self.notifier.inbox.lock().unwrap().items(&subject_of(p)?),
                });
            }
            Request::InboxRead { ids } => {
                self.notifier
                    .inbox
                    .lock()
                    .unwrap()
                    .read(&subject_of(p)?, &ids)?;
                self.changed();
                return Ok(Response::Ok);
            }
            Request::NotifyRelay { mails } => {
                self.take_relayed(mails)?;
                return Ok(Response::Ok);
            }
            _ => unreachable!("only notification requests come here"),
        }
        Ok(Response::Notify {
            settings: self.settings(p)?,
        })
    }

    fn smtp_set(
        self: &Arc<Self>,
        smtp: Option<Smtp>,
        password: Option<String>,
    ) -> anyhow::Result<()> {
        let Some(mut s) = smtp else {
            self.profile_update(ProfileChange::SetSmtp { smtp: None })?;
            self.notifier.set_password(None)?;
            return Ok(());
        };
        s.machine = self.identity.public().to_string();
        s.host = s.host.trim().to_ascii_lowercase();
        s.from = s.from.trim().to_owned();
        s.username = s.username.trim().to_owned();
        s.validate().map_err(anyhow::Error::msg)?;
        match password.filter(|p| !p.is_empty()) {
            Some(pw) => {
                if pw.len() > MAX_PASSWORD || pw.contains(['\r', '\n', '\0']) {
                    anyhow::bail!("the password is too long or has a line break");
                }
                self.notifier.set_password(Some(&pw))?;
            }
            None if !s.username.is_empty() && self.notifier.password().is_none() => {
                anyhow::bail!(
                    "enter the password too: it is kept on {} only, which sends the email",
                    self.name()
                );
            }
            None => {}
        }
        self.profile_update(ProfileChange::SetSmtp { smtp: Some(s) })?;
        self.notifier.wake.notify_one();
        Ok(())
    }

    async fn smtp_test(&self, p: &Principal) -> anyhow::Result<()> {
        let Some(s) = self.smtp() else {
            anyhow::bail!("set the mail server first");
        };
        if !self.sends_mail() {
            let name = self
                .other_machines()
                .into_iter()
                .find(|m| m.id == s.machine)
                .map_or(s.machine.clone(), |m| m.name);
            anyhow::bail!("ask {name}: it holds the password and sends the email");
        }
        let Some(to) = self.settings(p)?.address else {
            anyhow::bail!("give your email address first");
        };
        let n = self.notice_now(
            format!("test:{}", now_ms()),
            EventKind::NeedsInput,
            "Your agent".into(),
            format!(
                "Email from {} works. This is how dine tells you an agent needs you.",
                self.name()
            ),
            "/settings/notifications".into(),
        );
        let subject = format!("[dine] Test email from {}", self.name());
        self.mail(&to, &[n], Some(&subject)).await?;
        Ok(())
    }

    fn take_relayed(&self, mails: Vec<Mail>) -> anyhow::Result<()> {
        if !self.sends_mail() {
            anyhow::bail!("this machine does not send email");
        }
        // Only to people of the fleet: a machine cannot mail anyone else
        // through the owner's server.
        let profile = self.profile();
        let known = |to: &str| {
            profile.users.contains_key(to)
                || profile.notify.prefs(OWNER).address.as_deref() == Some(to)
        };
        let at = now_ms();
        let entries: Vec<Entry> = mails
            .into_iter()
            .filter(|m| valid_address(&m.to) && known(&m.to))
            .map(|m| Entry::new(m.notice, &m.subject, Channel::Email, Some(m.to), at))
            .collect();
        if self.notifier.outbox.lock().unwrap().add(entries, at)? > 0 {
            self.notifier.wake.notify_one();
        }
        Ok(())
    }
}
