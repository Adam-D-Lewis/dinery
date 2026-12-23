//! Actions agents ask their sandbox's owner to approve, one use at a time
//! (`dine_proto::approvals`), kept on this machine as `<id>.json`. An
//! action waits for the owner of the sandbox that asked: only an approval
//! moves it on (`State::Approved`), once. The daemon does what is approved
//! (`daemon::approvals`); nothing here talks to a provider.

use crate::artifacts::Users;
use crate::authz::Principal;
use crate::calls::{decider, valid_id};
use crate::fsutil::write_private;
use dine_proto::approvals::{APPROVAL_WAIT_MS, Action, Approval, KEEP_MS, MAX_LISTED, State};
use dine_proto::{AgentId, WorkspaceId};
use std::path::PathBuf;
use std::sync::Mutex;

/// Actions one sandbox may have waiting for approval at once.
pub const MAX_WAITING: usize = 5;
/// Actions the sandboxes of one worker may have waiting at once, all
/// together: a worker cannot flood its owner through many sandboxes.
pub const MAX_WAITING_PER_MACHINE: usize = 20;
/// Texts that may be approved on this machine per day (UTC): a text can
/// cost money, and may go abroad or to a premium number.
pub const MAX_TEXTS_PER_DAY: usize = 25;
const DAY_MS: u64 = 86_400_000;

/// The sandbox that asks, as its own machine knows it.
pub struct Requester {
    pub workspace: WorkspaceId,
    pub born: Option<String>,
    pub agent: Option<AgentId>,
    pub agent_title: String,
    pub owner: Option<String>,
    /// The worker it runs on (its key), when the control plane keeps it.
    pub machine: Option<String>,
}

pub struct Store {
    dir: PathBuf,
    /// One change at a time: two answers at once cannot both approve.
    turn: Mutex<()>,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store {
            dir,
            turn: Mutex::new(()),
        }
    }

    /// Keeps an action `from` asks for with `credential` (acting as
    /// `account`), waiting for approval.
    pub fn ask(
        &self,
        from: &Requester,
        action: Action,
        credential: &str,
        account: &str,
        now_ms: u64,
    ) -> Result<Approval, String> {
        let action = action.checked()?;
        let _turn = self.turn.lock().unwrap();
        let pending: Vec<Approval> = self
            .all()
            .into_iter()
            .map(|a| expired(a, now_ms))
            .filter(|a| a.state == State::AwaitingApproval)
            .collect();
        if from.machine.is_some()
            && pending.iter().filter(|a| a.machine == from.machine).count()
                >= MAX_WAITING_PER_MACHINE
        {
            return Err(format!(
                "this machine's sandboxes already have {MAX_WAITING_PER_MACHINE} actions waiting for approval; wait for your user to answer them"
            ));
        }
        let waiting = pending
            .iter()
            .filter(|a| a.workspace == from.workspace && a.machine == from.machine)
            .count();
        if waiting >= MAX_WAITING {
            return Err(format!(
                "this sandbox already has {MAX_WAITING} actions waiting for approval; wait for your user to answer them"
            ));
        }
        let mut id = [0u8; 8];
        getrandom::fill(&mut id).map_err(|e| format!("no randomness: {e}"))?;
        let a = Approval {
            id: data_encoding::HEXLOWER.encode(&id),
            action,
            credential: credential.to_owned(),
            account: account.to_owned(),
            state: State::AwaitingApproval,
            created_ms: now_ms,
            workspace: from.workspace.clone(),
            machine: from.machine.clone(),
            born: from.born.clone(),
            agent: from.agent.clone(),
            agent_title: from.agent_title.clone(),
            owner: from.owner.clone(),
            decided_by: None,
            decided_ms: None,
            done_ms: None,
            result: None,
            error: None,
        };
        self.save(&a)?;
        Ok(a)
    }

    /// An action `p` may see.
    pub fn get(&self, p: &Principal, users: &Users, id: &str) -> Result<Approval, String> {
        self.meta(id)
            .filter(|a| p.sees_owner(users, a.owner.as_deref()))
            .ok_or_else(missing)
    }

    /// An action of sandbox `ws`, for the agent that waits on it.
    pub fn of_sandbox(&self, ws: &WorkspaceId, id: &str) -> Result<Approval, String> {
        self.meta(id)
            .filter(|a| &a.workspace == ws)
            .ok_or_else(missing)
    }

    /// The newest [`MAX_LISTED`] actions `p` may see, newest first.
    pub fn list(&self, p: &Principal, users: &Users) -> Vec<Approval> {
        let mut all: Vec<Approval> = self
            .all()
            .into_iter()
            .filter(|a| p.sees_owner(users, a.owner.as_deref()))
            .collect();
        all.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then(b.id.cmp(&a.id)));
        all.truncate(MAX_LISTED);
        all
    }

    /// The owner's answer, taken once, before the action expires.
    pub fn decide(
        &self,
        p: &Principal,
        users: &Users,
        id: &str,
        approve: bool,
        now_ms: u64,
    ) -> Result<Approval, String> {
        let who = decider(p)?;
        let _turn = self.turn.lock().unwrap();
        let a = self.get(p, users, id)?;
        let mut a = expired(a, now_ms);
        match a.state {
            State::AwaitingApproval => {}
            State::Expired => {
                self.save(&a)?;
                return Err(
                    "it waited too long for an answer and expired; the agent can ask again".into(),
                );
            }
            s => return Err(format!("it was already answered: it is {}", s.word())),
        }
        if approve && matches!(a.action, Action::SmsSend(_)) {
            let today = self
                .all()
                .into_iter()
                .filter(|o| matches!(o.action, Action::SmsSend(_)))
                .filter(|o| matches!(o.state, State::Approved | State::Done | State::Failed))
                .filter(|o| o.decided_ms.is_some_and(|d| d / DAY_MS == now_ms / DAY_MS))
                .count();
            if today >= MAX_TEXTS_PER_DAY {
                return Err(format!(
                    "{today} texts were approved today, the most a day allows; approve it tomorrow"
                ));
            }
        }
        a.state = match approve {
            true => State::Approved,
            false => State::Declined,
        };
        a.decided_by = Some(who);
        a.decided_ms = Some(now_ms);
        self.save(&a)?;
        Ok(a)
    }

    /// Changes a kept action (how doing it went).
    pub fn update(&self, id: &str, f: impl FnOnce(&mut Approval)) -> Result<Approval, String> {
        let _turn = self.turn.lock().unwrap();
        let mut a = self.meta(id).ok_or_else(missing)?;
        f(&mut a);
        self.save(&a)?;
        Ok(a)
    }

    /// Approved and not yet done: a restart cut them off.
    pub fn approved(&self) -> Vec<Approval> {
        self.all()
            .into_iter()
            .filter(|a| a.state == State::Approved)
            .collect()
    }

    /// Marks actions nobody answered in time as expired, and forgets
    /// finished ones asked for over [`KEEP_MS`] ago.
    pub fn expire(&self, now_ms: u64) {
        let _turn = self.turn.lock().unwrap();
        for a in self.all() {
            let a = expired(a, now_ms);
            if a.state.is_final() && now_ms.saturating_sub(a.created_ms) > KEEP_MS {
                let _ = std::fs::remove_file(self.path(&a.id));
            } else if a.state == State::Expired {
                let _ = self.save(&a);
            }
        }
    }

    fn save(&self, a: &Approval) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("keeping the action: {e}"))?;
        let bytes = serde_json::to_vec(a).expect("serialises");
        write_private(&self.path(&a.id), &bytes).map_err(|e| format!("keeping the action: {e}"))
    }

    fn all(&self) -> Vec<Approval> {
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

    fn meta(&self, id: &str) -> Option<Approval> {
        if !valid_id(id) {
            return None;
        }
        serde_json::from_slice(&std::fs::read(self.path(id)).ok()?).ok()
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }
}

fn expired(mut a: Approval, now_ms: u64) -> Approval {
    if a.state == State::AwaitingApproval && now_ms.saturating_sub(a.created_ms) > APPROVAL_WAIT_MS
    {
        a.state = State::Expired;
    }
    a
}

fn missing() -> String {
    "no such action".into()
}
