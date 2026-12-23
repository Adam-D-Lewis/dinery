//! Phone calls agents ask for (`dine call`), kept on this machine as
//! `<id>.json` after the sandbox is deleted. A call waits for the owner of
//! the sandbox that asked for it: only an approval moves it on to be
//! dialled (`State::Dialing`), and only within the owner's limits. The
//! daemon dials what is approved (`daemon::calls`); nothing here talks to
//! a provider.

use crate::artifacts::Users;
use crate::authz::Principal;
use crate::fsutil::write_private;
use dine_proto::calls::{
    APPROVAL_WAIT_MS, Ask, Call, Limits, MAX_GOAL, MAX_NAME, State, normalize_number,
};
use dine_proto::{AgentId, WorkspaceId};
use std::path::PathBuf;
use std::sync::Mutex;

/// Where the limits and numbers are kept: never a call's name.
const SETTINGS: &str = "settings.json";

/// What the machine keeps of its calling set-up, besides the key (which is
/// sealed in its database, `daemon::calls`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Kept {
    #[serde(default)]
    pub limits: Limits,
    /// The provider's numbers, E.164, as it listed them when connected.
    #[serde(default)]
    pub numbers: Vec<String>,
}

/// Calls one sandbox may have waiting for approval at once.
pub const MAX_WAITING: usize = 3;
const DAY_MS: u64 = 86_400_000;

/// The sandbox that asks, as its own machine knows it.
pub struct Requester {
    pub workspace: WorkspaceId,
    pub agent: Option<AgentId>,
    pub agent_title: String,
    pub owner: Option<String>,
}

pub struct Store {
    dir: PathBuf,
    /// One change at a time: two approvals at once cannot both pass the cap.
    turn: Mutex<()>,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store {
            dir,
            turn: Mutex::new(()),
        }
    }

    /// Keeps a call `from` asks for, waiting for approval.
    pub fn ask(&self, from: &Requester, a: Ask, now_ms: u64) -> Result<Call, String> {
        let ask = checked(a)?;
        let _turn = self.turn.lock().unwrap();
        let waiting = self
            .all()
            .into_iter()
            .map(|c| expired(c, now_ms))
            .filter(|c| c.workspace == from.workspace && c.state == State::AwaitingApproval)
            .count();
        if waiting >= MAX_WAITING {
            return Err(format!(
                "this sandbox already has {MAX_WAITING} calls waiting for approval; wait for your user to answer them"
            ));
        }
        let mut id = [0u8; 8];
        getrandom::fill(&mut id).map_err(|e| format!("no randomness: {e}"))?;
        let c = Call {
            id: id.iter().map(|b| format!("{b:02x}")).collect(),
            ask,
            state: State::AwaitingApproval,
            created_ms: now_ms,
            workspace: from.workspace.clone(),
            agent: from.agent.clone(),
            agent_title: from.agent_title.clone(),
            owner: from.owner.clone(),
            limits: None,
            decided_by: None,
            decided_ms: None,
            provider_id: None,
            transcript: vec![],
            outcome: None,
            ended_reason: None,
            recording_url: None,
            cost_milli_usd: None,
            started_ms: None,
            ended_ms: None,
        };
        self.save(&c)?;
        Ok(c)
    }

    /// A call `p` may see.
    pub fn get(&self, p: &Principal, users: &Users, id: &str) -> Result<Call, String> {
        self.meta(id)
            .filter(|c| p.sees_owner(users, c.owner.as_deref()))
            .ok_or_else(missing)
    }

    /// A call of the sandbox `ws`, for the agent that waits on it.
    pub fn of_sandbox(&self, ws: &WorkspaceId, id: &str) -> Result<Call, String> {
        self.meta(id)
            .filter(|c| &c.workspace == ws)
            .ok_or_else(missing)
    }

    /// Every call `p` may see, newest first.
    pub fn list(&self, p: &Principal, users: &Users) -> Vec<Call> {
        let mut all: Vec<Call> = self
            .all()
            .into_iter()
            .filter(|c| p.sees_owner(users, c.owner.as_deref()))
            .collect();
        all.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then(b.id.cmp(&a.id)));
        all
    }

    /// The owner's answer. An approval is refused, and the call left
    /// waiting, when the day's calls reached `limits`.
    pub fn decide(
        &self,
        p: &Principal,
        users: &Users,
        id: &str,
        approve: bool,
        limits: &Limits,
        now_ms: u64,
    ) -> Result<Call, String> {
        let who = decider(p)?;
        let _turn = self.turn.lock().unwrap();
        let c = self.get(p, users, id)?;
        let mut c = expired(c, now_ms);
        match c.state {
            State::AwaitingApproval => {}
            State::Expired => {
                self.save(&c)?;
                return Err(
                    "the call waited too long for an answer and expired; the agent can ask again"
                        .into(),
                );
            }
            s => return Err(format!("the call was already answered: it is {}", s.word())),
        }
        if approve {
            limits.validate()?;
            let today = now_ms / DAY_MS;
            let placed: Vec<Call> = self
                .all()
                .into_iter()
                .filter(|o| o.decided_ms.is_some_and(|d| d / DAY_MS == today))
                .filter(|o| o.state.is_live() || matches!(o.state, State::Ended | State::Failed))
                .collect();
            if placed.len() as u32 >= limits.per_day {
                return Err(format!(
                    "{} calls were placed today, the most your limits allow; raise Calls per day in Calls > Limits or approve it tomorrow",
                    placed.len()
                ));
            }
            let spent: u64 = placed.iter().filter_map(|o| o.cost_milli_usd).sum();
            if spent >= u64::from(limits.daily_spend_usd) * 1000 {
                return Err(format!(
                    "today's calls cost ${:.2}, at or over your daily limit of ${}",
                    spent as f64 / 1000.0,
                    limits.daily_spend_usd
                ));
            }
            c.state = State::Dialing;
            c.limits = Some(limits.clone());
        } else {
            c.state = State::Declined;
        }
        c.decided_by = Some(who);
        c.decided_ms = Some(now_ms);
        self.save(&c)?;
        Ok(c)
    }

    /// Changes a kept call (what the provider reports).
    pub fn update(&self, id: &str, f: impl FnOnce(&mut Call)) -> Result<Call, String> {
        let _turn = self.turn.lock().unwrap();
        let mut c = self.meta(id).ok_or_else(missing)?;
        f(&mut c);
        self.save(&c)?;
        Ok(c)
    }

    /// Calls approved but not yet over: after a restart, these are polled again.
    pub fn live(&self) -> Vec<Call> {
        self.all()
            .into_iter()
            .filter(|c| c.state.is_live())
            .collect()
    }

    /// Marks calls nobody answered in time as expired; returns them.
    pub fn expire(&self, now_ms: u64) -> Vec<Call> {
        let _turn = self.turn.lock().unwrap();
        let mut out = vec![];
        for c in self.all() {
            if c.state == State::AwaitingApproval {
                let e = expired(c, now_ms);
                if e.state == State::Expired && self.save(&e).is_ok() {
                    out.push(e);
                }
            }
        }
        out
    }

    /// The owner's limits and the provider's numbers, as last kept.
    pub fn settings(&self) -> Kept {
        std::fs::read(self.dir.join(SETTINGS))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn keep_settings(&self, k: &Kept) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("keeping the settings: {e}"))?;
        let bytes = serde_json::to_vec(k).expect("serialises");
        write_private(&self.dir.join(SETTINGS), &bytes)
            .map_err(|e| format!("keeping the settings: {e}"))
    }

    fn save(&self, c: &Call) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("keeping the call: {e}"))?;
        let bytes = serde_json::to_vec(c).expect("serialises");
        write_private(&self.path(&c.id), &bytes).map_err(|e| format!("keeping the call: {e}"))
    }

    fn all(&self) -> Vec<Call> {
        let Ok(dir) = std::fs::read_dir(&self.dir) else {
            return vec![];
        };
        dir.flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                self.meta(name.strip_suffix(".json")?)
            })
            .collect()
    }

    fn meta(&self, id: &str) -> Option<Call> {
        if !valid_id(id) {
            return None;
        }
        serde_json::from_slice(&std::fs::read(self.path(id)).ok()?).ok()
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }
}

/// Who answers, as a call or an approval (`crate::approvals`) records it: a
/// person, or the owner at the machine or one of the fleet's devices.
/// Nothing else answers for a person.
pub(crate) fn decider(p: &Principal) -> Result<String, String> {
    match p {
        Principal::User { email, .. } => Ok(email.clone()),
        Principal::Owner | Principal::Client(_) | Principal::LanOpen => {
            Ok(dine_proto::notify::OWNER.into())
        }
        _ => Err("only the sandbox's owner approves or declines it".into()),
    }
}

fn expired(mut c: Call, now_ms: u64) -> Call {
    if c.state == State::AwaitingApproval && now_ms.saturating_sub(c.created_ms) > APPROVAL_WAIT_MS
    {
        c.state = State::Expired;
    }
    c
}

/// The ask as kept: the number in E.164, every name one line.
fn checked(a: Ask) -> Result<Ask, String> {
    let to = normalize_number(&a.to).ok_or_else(|| {
        format!(
            "{:?} is not a phone number with its country code; write it as +44 20 7946 0123",
            a.to
        )
    })?;
    let line = |what: &str, s: &str| -> Result<String, String> {
        let s = s.trim();
        if s.is_empty() {
            return Err(format!("{what} is empty"));
        }
        if s.chars().count() > MAX_NAME || s.chars().any(char::is_control) {
            return Err(format!(
                "{what} must be one line of at most {MAX_NAME} characters"
            ));
        }
        Ok(s.to_owned())
    };
    let goal = a.goal.trim();
    if goal.is_empty() {
        return Err("the goal is empty: say what the call should achieve".into());
    }
    if goal.chars().count() > MAX_GOAL {
        return Err(format!("the goal is at most {MAX_GOAL} characters"));
    }
    let source = match a.source.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => Some(line("the source", s)?),
        _ => None,
    };
    Ok(Ask {
        to,
        business: line("the business", &a.business)?,
        on_behalf_of: line("the name the call is for", &a.on_behalf_of)?,
        goal: goal.to_owned(),
        source,
    })
}

fn missing() -> String {
    "no such call".into()
}

/// Ids are this machine's own: 16 lowercase hex characters, never a path.
pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Consecutive failed reads of a live call before dine stops following it.
const MAX_MISSES: u32 = 30;
/// After its time limit, how long a call is left to end by itself before
/// dine hangs up, and then before it stops following it.
const GRACE_MS: u64 = 60_000;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Places the approved call `id` with `vapi` (or, one placed before a
/// restart, follows it again), reading it back every `every` and keeping
/// what comes back; `changed` hears each new state or transcript line.
/// Returns the call as it ended. A call that is not approved is returned
/// untouched: nothing dials without an approval. An error only when the
/// call's record cannot be read or kept.
pub async fn place(
    store: &Store,
    vapi: &crate::vapi::Vapi,
    id: &str,
    every: std::time::Duration,
    changed: impl Fn(&Call),
) -> Result<Call, String> {
    let c = store.meta(id).ok_or_else(missing)?;
    let Some(limits) = c.limits.clone().filter(|_| c.state.is_live()) else {
        return Ok(c);
    };
    let fail = |why: String| {
        let c = store.update(id, |c| {
            c.state = State::Failed;
            c.ended_reason = Some(why);
            c.ended_ms = Some(now_ms());
        })?;
        changed(&c);
        Ok(c)
    };
    let provider_id = match c.provider_id.clone() {
        Some(p) => p,
        None => {
            let numbers = match vapi.numbers().await {
                Ok(n) => n,
                Err(e) => return fail(e.to_string()),
            };
            let Some(from) = crate::vapi::pick_number(&numbers, &c.ask.to) else {
                return fail("the Vapi account has no phone number to call from; import one in Vapi (Phone Numbers), see docs/calls.md".into());
            };
            let body = match crate::vapi::create_body(&c, &from.id) {
                Ok(b) => b,
                Err(e) => return fail(e),
            };
            match vapi.start(&body).await {
                Ok(p) => {
                    store.update(id, |c| {
                        c.provider_id = Some(p.clone());
                        c.started_ms = Some(now_ms());
                    })?;
                    p
                }
                Err(e) => return fail(e.to_string()),
            }
        }
    };
    let started = store
        .meta(id)
        .and_then(|c| c.started_ms)
        .unwrap_or_else(now_ms);
    let limit_ms = u64::from(limits.max_minutes) * 60_000;
    let mut misses = 0;
    let mut hung_up = false;
    let mut last = (c.state, c.transcript.len());
    loop {
        tokio::time::sleep(every).await;
        let over = now_ms().saturating_sub(started);
        let got = match vapi.get(&provider_id).await {
            Ok(v) => {
                misses = 0;
                crate::vapi::progress(&v)
            }
            Err(e) => {
                misses += 1;
                if misses >= MAX_MISSES || over > limit_ms + 2 * GRACE_MS {
                    return fail(format!("dine lost track of the call: {e}"));
                }
                continue;
            }
        };
        // Vapi hangs up at maxDurationSeconds; should it not, dine does.
        if !hung_up && over > limit_ms + GRACE_MS && !got.state.is_final() {
            hung_up = true;
            if let Some(url) = &got.control_url {
                let _ = vapi.end(url).await;
            }
        }
        if over > limit_ms + 2 * GRACE_MS && !got.state.is_final() {
            return fail("the call ran past its time limit and dine stopped following it".into());
        }
        let c = store.update(id, |c| apply(c, &got))?;
        if (c.state, c.transcript.len()) != last {
            last = (c.state, c.transcript.len());
            changed(&c);
        }
        if c.state.is_final() {
            return Ok(c);
        }
    }
}

/// What Vapi said, onto the kept call: a later read never forgets what an
/// earlier one had.
fn apply(c: &mut Call, p: &crate::vapi::Progress) {
    c.state = p.state;
    if p.transcript.len() >= c.transcript.len() {
        c.transcript = p.transcript.clone();
    }
    macro_rules! keep {
        ($($f:ident),*) => { $( if p.$f.is_some() { c.$f = p.$f.clone(); } )* };
    }
    keep!(
        outcome,
        ended_reason,
        recording_url,
        cost_milli_usd,
        started_ms,
        ended_ms
    );
    if p.state.is_final() && c.ended_ms.is_none() {
        c.ended_ms = Some(now_ms());
    }
}
