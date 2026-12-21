//! The orchestrator chat's record (docs/design/orchestrator.md): the
//! owner's messages, the orchestrator's, and its proposals. A proposal is
//! handed out once, on approval, for the owner's app to send; nothing here
//! acts on one.

use crate::fsutil::write_private;
use dine_proto::chat::{
    ChatItem, Decision, MAX_ANSWER, MAX_PENDING, MAX_PROMPT, MAX_TEXT, MAX_WHY, PROPOSAL_TTL_MS,
    Proposal, Speaker,
};
use dine_proto::{ProjectSource, WorkspaceId};
use std::path::Path;

/// Items kept; older messages go first, a waiting proposal never.
pub const MAX_ITEMS: usize = 1000;
/// Repositories one proposed agent may start with.
const MAX_PROJECTS: usize = 8;
/// Credentials one proposed agent may be given.
const MAX_CREDENTIALS: usize = 16;

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Log {
    #[serde(default)]
    items: Vec<ChatItem>,
    #[serde(default)]
    rev: u64,
    #[serde(default)]
    next_id: u64,
}

impl Log {
    /// The chat's revision: it grows with every change.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// Every item changed after revision `rev`, oldest first.
    pub fn since(&self, rev: u64) -> Vec<ChatItem> {
        self.items.iter().filter(|i| i.rev > rev).cloned().collect()
    }

    /// Adds a message; returns its id.
    pub fn post(&mut self, from: Speaker, text: &str, now: u64) -> Result<u64, String> {
        let text = clean(text);
        if text.trim().is_empty() {
            return Err("the message is empty".into());
        }
        if text.len() > MAX_TEXT {
            return Err(format!("the message is longer than {MAX_TEXT} bytes"));
        }
        Ok(self.push(from, text, None, now))
    }

    /// Adds a proposal from the orchestrator in sandbox `own`, waiting for
    /// the owner; returns its id.
    pub fn propose(
        &mut self,
        p: Proposal,
        why: &str,
        own: &WorkspaceId,
        now: u64,
    ) -> Result<u64, String> {
        self.expire(now);
        let why = clean(why);
        if why.len() > MAX_WHY {
            return Err(format!("the reason is longer than {MAX_WHY} bytes"));
        }
        if p.workspace() == Some(own) {
            return Err("you cannot ask for anything about your own sandbox".into());
        }
        check(&p)?;
        let waiting = self
            .items
            .iter()
            .filter(|i| i.decision == Some(Decision::Pending))
            .count();
        if waiting >= MAX_PENDING {
            return Err(format!(
                "{waiting} proposals already wait for the owner; wait until they answer"
            ));
        }
        Ok(self.push(Speaker::Orchestrator, why, Some(p), now))
    }

    /// The owner's answer to proposal `id`: the proposal to send when
    /// approved, `None` when declined. Only a waiting proposal is answered,
    /// so each is handed out at most once.
    pub fn decide(&mut self, id: u64, approve: bool, now: u64) -> Result<Option<Proposal>, String> {
        self.expire(now);
        let rev = self.rev + 1;
        let item = self
            .items
            .iter_mut()
            .find(|i| i.id == id && i.proposal.is_some())
            .ok_or("no such proposal")?;
        match item.decision {
            Some(Decision::Pending) => {}
            Some(Decision::Expired) => return Err("this proposal expired".into()),
            _ => return Err("this proposal was answered already".into()),
        }
        item.decision = Some(match approve {
            true => Decision::Approved { at_ms: now },
            false => Decision::Declined { at_ms: now },
        });
        item.rev = rev;
        self.rev = rev;
        Ok(approve.then(|| item.proposal.clone()).flatten())
    }

    /// What the request an approved proposal sent answered.
    pub fn outcome(&mut self, id: u64, ok: bool, text: &str, now: u64) -> Result<(), String> {
        let rev = self.rev + 1;
        let item = self
            .items
            .iter_mut()
            .find(|i| i.id == id && i.proposal.is_some())
            .ok_or("no such proposal")?;
        if !matches!(item.decision, Some(Decision::Approved { .. })) {
            return Err("only an approved proposal has an outcome".into());
        }
        let mut text = clean(text);
        text.truncate(floor(&text, MAX_WHY));
        item.decision = Some(Decision::Done {
            at_ms: now,
            ok,
            text,
        });
        item.rev = rev;
        self.rev = rev;
        Ok(())
    }

    /// The owner spoke last: the orchestrator has said nothing since.
    pub fn answer_due(&self) -> bool {
        self.items
            .iter()
            .rev()
            .find(|i| i.from != Speaker::Dine)
            .is_some_and(|i| i.from == Speaker::Owner)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_private(path, &serde_json::to_vec(self)?)?;
        Ok(())
    }

    /// The log kept at `path`, or an empty one when there is none.
    pub fn load(path: &Path) -> anyhow::Result<Log> {
        match std::fs::read(path) {
            Ok(b) => Ok(serde_json::from_slice(&b)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Log::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn push(&mut self, from: Speaker, text: String, p: Option<Proposal>, now: u64) -> u64 {
        self.next_id += 1;
        self.rev += 1;
        let decision = p.is_some().then_some(Decision::Pending);
        self.items.push(ChatItem {
            id: self.next_id,
            rev: self.rev,
            at_ms: now,
            from,
            text,
            proposal: p,
            decision,
        });
        self.trim();
        self.next_id
    }

    /// Drops the oldest items past `MAX_ITEMS`, keeping waiting proposals.
    fn trim(&mut self) {
        let mut over = self.items.len().saturating_sub(MAX_ITEMS);
        self.items.retain(|i| {
            if over > 0 && i.decision != Some(Decision::Pending) {
                over -= 1;
                return false;
            }
            true
        });
    }

    /// Marks proposals nobody answered in time as expired.
    fn expire(&mut self, now: u64) {
        let mut rev = self.rev;
        for i in &mut self.items {
            if i.decision == Some(Decision::Pending)
                && now.saturating_sub(i.at_ms) > PROPOSAL_TTL_MS
            {
                rev += 1;
                i.decision = Some(Decision::Expired);
                i.rev = rev;
            }
        }
        self.rev = rev;
    }
}

/// Whether a proposal's fields are ones the app can show and send.
fn check(p: &Proposal) -> Result<(), String> {
    match p {
        Proposal::Remove { .. } => Ok(()),
        Proposal::Grant { credential, .. } => check_credential(credential),
        Proposal::Answer { text, .. } | Proposal::Send { text, .. } => {
            if text.trim().is_empty() || text.len() > MAX_ANSWER {
                return Err(format!("an answer is 1 to {MAX_ANSWER} bytes"));
            }
            Ok(())
        }
        Proposal::New {
            projects,
            prompt,
            credentials,
            machine,
            model,
            ..
        } => {
            if projects.len() > MAX_PROJECTS {
                return Err(format!("at most {MAX_PROJECTS} repositories"));
            }
            for s in projects {
                if let ProjectSource::Git { url, .. } = s {
                    // No user part: "https://github.com@evil.example/" reads as one host and goes to another.
                    let host = url
                        .strip_prefix("https://")
                        .map(|r| r.split('/').next().unwrap_or(""));
                    if host.is_none_or(|h| h.is_empty() || h.contains('@')) {
                        return Err(format!("{url} is not an https:// git URL"));
                    }
                }
            }
            if prompt.len() > MAX_PROMPT {
                return Err(format!("the prompt is longer than {MAX_PROMPT} bytes"));
            }
            if credentials.len() > MAX_CREDENTIALS {
                return Err(format!("at most {MAX_CREDENTIALS} credentials"));
            }
            credentials.iter().try_for_each(|c| check_credential(c))?;
            if let Some(m) = machine
                && (m.is_empty() || m.len() > 128 || m.chars().any(char::is_control))
            {
                return Err("that is not a machine's id or name".into());
            }
            if let Some(m) = model
                && (m.is_empty()
                    || m.len() > 200
                    || m.chars().any(|c| c.is_whitespace() || c.is_control()))
            {
                return Err("that is not a model's name (provider/model, see dine models)".into());
            }
            Ok(())
        }
    }
}

fn check_credential(c: &str) -> Result<(), String> {
    let ok = !c.is_empty()
        && c.len() <= 64
        && c.chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '@'));
    match ok {
        true => Ok(()),
        false => Err(format!("{c:?} is not a credential name")),
    }
}

/// `s` without control characters other than newlines and tabs.
fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

/// The largest char boundary of `s` at or below `max`.
fn floor(s: &str, max: usize) -> usize {
    let mut n = max.min(s.len());
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    n
}
