//! Credentials granted with approval (`Policy::ask`): an agent asks for
//! one use (`dine mail send`), the owner's bell rings with exactly what
//! would be done, the owner approves or declines it in the app, and only
//! an approved action is done, with the credential the sandbox never
//! holds. A sandbox on the control plane asks there; one on a worker asks
//! through its worker, and the control plane, which holds the credential
//! and the grant ledger, keeps the request and does it. Built like phone
//! calls (`daemon::calls`).

use super::{Daemon, now_ms};
use crate::approvals::Requester;
use crate::authz::Principal;
use crate::notify::Audience;
use crate::vault::Credential;
use dine_proto::approvals::{Action, Approval, Mail, State};
use dine_proto::delegate::Caller;
use dine_proto::notify::EventKind;
use dine_proto::{Request, Response, WorkspaceId};
use std::sync::Arc;

/// Why nothing can be sent: no credential granted with approval can.
const NONE_GRANTED: &str = "no credential that can send email is granted to this sandbox with approval: ask your user to connect Google with Gmail send access and grant it with dine cred grant SANDBOX NAME --ask";

/// Whether credential `c` can send email: a Google connection holding a
/// scope Gmail sends with.
fn sends_mail(c: &Credential) -> bool {
    c.connection
        .as_ref()
        .is_some_and(|x| x.provider == "google")
        && c.oauth.as_ref().is_some_and(|o| {
            o.scopes
                .iter()
                .any(|s| crate::gmail::SEND_SCOPES.contains(&s.as_str()))
        })
}

/// Whether credential `c` is a Slack connection.
fn posts_to_slack(c: &Credential) -> bool {
    c.connection.as_ref().is_some_and(|x| x.provider == "slack")
}

/// The number a Twilio connection sends texts from: the first that could
/// when it was connected.
fn sms_from(c: &Credential) -> Option<&str> {
    let conn = c.connection.as_ref().filter(|x| x.provider == "twilio")?;
    conn.zones.first().map(|z| z.id.as_str())
}

/// Whether credential `c` can do `a`.
fn able(a: &Action, c: &Credential) -> bool {
    match a {
        Action::MailSend(_) => sends_mail(c),
        Action::SlackPost(_) => posts_to_slack(c),
        Action::SmsSend(_) => sms_from(c).is_some(),
    }
}

/// Whether credential `c` can do anything dinery asks for with approval.
fn grantable(c: &Credential) -> bool {
    sends_mail(c) || posts_to_slack(c) || sms_from(c).is_some()
}

/// Who `a` is done as with `c`, as the owner is shown it: the account,
/// and for a text the number it goes from.
fn account_of(a: &Action, c: &Credential) -> String {
    let account = c
        .connection
        .as_ref()
        .map(|x| x.account.clone())
        .unwrap_or_default();
    match (a, sms_from(c)) {
        (Action::SmsSend(_), Some(from)) => format!("{from} ({account})"),
        _ => account,
    }
}

/// Why `a` cannot be asked for: nothing granted with approval does it.
fn none_granted(a: &Action) -> String {
    match a {
        Action::MailSend(_) => NONE_GRANTED.to_owned(),
        Action::SmsSend(_) => "no Twilio connection is granted to this sandbox with approval: ask your user to connect Twilio and grant it with dine cred grant SANDBOX NAME --ask".to_owned(),
        Action::SlackPost(_) => "no Slack connection is granted to this sandbox with approval: ask your user to connect Slack with a token that may post (chat:write) and grant it with dine cred grant SANDBOX NAME --ask".to_owned(),
    }
}

/// The credential among `granted` (granted with approval) that does `a`:
/// `name`, or the only one able to.
fn pick(a: &Action, granted: Vec<Credential>, name: Option<&str>) -> anyhow::Result<Credential> {
    let able: Vec<Credential> = granted.into_iter().filter(|c| able(a, c)).collect();
    match (name, able.as_slice()) {
        (Some(n), _) => able.into_iter().find(|c| c.name == n).ok_or_else(|| {
            anyhow::anyhow!("{n} is not granted to this sandbox with approval to do that")
        }),
        (None, [one]) => Ok(one.clone()),
        (None, []) => anyhow::bail!(none_granted(a)),
        (None, several) => anyhow::bail!(
            "several credentials granted with approval can do that; pick one with --cred: {}",
            several
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

impl Daemon {
    /// Refuses granting `name` with approval to a sandbox of `owner` unless
    /// it can do something dinery asks for, and the person who approves its
    /// uses (the sandbox's owner) is the credential's own.
    pub(super) async fn may_grant_ask_to(
        &self,
        owner: Option<&str>,
        name: &str,
    ) -> anyhow::Result<()> {
        let c = self
            .known_credentials()
            .await?
            .into_iter()
            .find(|c| c.name == name)
            .ok_or_else(|| anyhow::anyhow!("no credential named {name}"))?;
        if !grantable(&c) {
            anyhow::bail!(
                "{name} cannot be granted with approval: only a Google connection that can send email (dine mail send), a Slack connection (dine slack post) or a Twilio connection (dine sms) can"
            );
        }
        let approver = match owner {
            None => self.device_scope(),
            Some(_) => self.scope_of(&self.owner_principal(owner)),
        };
        if !approver.sees(name) {
            anyhow::bail!(
                "{name} is not the credential of the person who owns this sandbox, who would approve each use: grant it with approval only to their own sandboxes"
            );
        }
        Ok(())
    }

    fn approval_link(id: &str) -> String {
        format!("/approvals/{id}")
    }

    /// A sandbox asks to send an email (`dine mail send`).
    pub(super) async fn mail_ask(
        &self,
        caller: &Caller,
        mail: Mail,
        credential: Option<String>,
        from: Option<String>,
    ) -> anyhow::Result<Response> {
        self.sandbox_ask(caller, Action::MailSend(mail), credential, from)
            .await
    }

    /// A sandbox asks for `action`: kept here for a sandbox of the control
    /// plane, else passed on to it. Nothing is done here.
    pub(super) async fn sandbox_ask(
        &self,
        caller: &Caller,
        action: Action,
        credential: Option<String>,
        from: Option<String>,
    ) -> anyhow::Result<Response> {
        let w = self
            .get(&caller.workspace)
            .ok_or_else(|| anyhow::anyhow!("this sandbox is being removed"))?;
        if w.bare.is_some() {
            anyhow::bail!("a bare agent cannot ask for that");
        }
        if w.policy.ask.is_empty() {
            anyhow::bail!(none_granted(&action));
        }
        // Checked before it travels: what is kept is what is shown.
        let action = action.checked().map_err(anyhow::Error::msg)?;
        let agent = super::notify::asking_agent(&w, from);
        let from = Requester {
            workspace: w.id.clone(),
            born: w.born.clone(),
            agent: agent.map(|a| w.agent_id(a)),
            agent_title: agent.map_or_else(|| w.name.clone(), |a| super::notify::title_of(&w, a)),
            owner: w.owner().map(str::to_owned),
            machine: None,
        };
        if !self.is_control_plane() {
            return self
                .ask_cp_ok(&Request::CpApprovalAsk {
                    workspace: from.workspace,
                    born: from.born,
                    action,
                    credential,
                    agent: from.agent,
                    agent_title: from.agent_title,
                })
                .await;
        }
        let granted: Vec<Credential> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| w.policy.ask.contains(&c.name))
            .collect();
        self.keep_ask(from, action, granted, credential.as_deref())
    }

    /// On the control plane: a worker passes on what a sandbox there asks.
    /// The grant ledger, not the worker, says what it holds with approval
    /// and whose it is.
    pub(super) fn cp_approval_ask(
        &self,
        mut from: Requester,
        action: Action,
        credential: Option<String>,
    ) -> anyhow::Result<Response> {
        let machine = from.machine.clone().unwrap_or_default();
        let row = self
            .grant_row(&machine, &from.workspace)?
            .filter(|r| !r.ask.is_empty())
            .ok_or_else(|| anyhow::anyhow!(none_granted(&action)))?;
        if row.born.is_some() && row.born != from.born {
            anyhow::bail!("that sandbox is not the one granted it");
        }
        // The agent that asked is one of that sandbox's, as its machine says.
        if from
            .agent
            .as_ref()
            .is_some_and(|a| a.workspace != from.workspace)
        {
            anyhow::bail!("that agent is not of that sandbox");
        }
        from.owner = row.person.clone();
        // A worker's words, shown to the owner: one short line of what it
        // reads as, nothing hidden.
        from.agent_title = from
            .agent_title
            .chars()
            .filter(|c| !c.is_control() && !dine_proto::approvals::hides(*c))
            .take(120)
            .collect();
        let granted: Vec<Credential> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| row.ask.contains(&c.name))
            .collect();
        let action = action.checked().map_err(anyhow::Error::msg)?;
        self.keep_ask(from, action, granted, credential.as_deref())
    }

    /// Keeps a request with the credential of `granted` that does it, and
    /// rings its owner's bell.
    fn keep_ask(
        &self,
        from: Requester,
        action: Action,
        granted: Vec<Credential>,
        credential: Option<&str>,
    ) -> anyhow::Result<Response> {
        let c = pick(&action, granted, credential)?;
        let account = account_of(&action, &c);
        let a = self
            .approvals
            .ask(&from, action, &c.name, &account, now_ms())
            .map_err(anyhow::Error::msg)?;
        tracing::info!(
            "{} asks to use {} with approval ({})",
            a.workspace,
            c.name,
            a.id
        );
        let (title, text) = asked_words(&a);
        let n = self.notice_now(
            format!("approval:{}:ask", a.id),
            EventKind::NeedsInput,
            title,
            text,
            Self::approval_link(&a.id),
        );
        self.notice(n, Audience::of(a.owner.as_deref()));
        let url = format!("{}{}", self.link_base(), Self::approval_link(&a.id));
        Ok(Response::ApprovalAsked { approval: a, url })
    }

    /// One of the asking sandbox's requests: here, or on the control plane
    /// for a sandbox of a worker.
    pub(super) async fn sandbox_approval(
        &self,
        caller: &Caller,
        id: &str,
    ) -> anyhow::Result<Response> {
        let born = self.get(&caller.workspace).and_then(|w| w.born);
        if !self.is_control_plane() {
            return self
                .ask_cp_ok(&Request::CpApprovalGet {
                    workspace: caller.workspace.clone(),
                    born,
                    id: id.to_owned(),
                })
                .await;
        }
        self.approvals.expire(now_ms());
        let approval = self
            .approvals
            .of_sandbox(&caller.workspace, id)
            .ok()
            .filter(|a| a.machine.is_none() && a.born == born)
            .ok_or_else(|| anyhow::anyhow!("no such action"))?;
        Ok(Response::Approval { approval })
    }

    /// On the control plane: one of worker `machine`'s sandbox's requests.
    pub(super) fn cp_approval_get(
        &self,
        machine: &str,
        workspace: &WorkspaceId,
        born: Option<&str>,
        id: &str,
    ) -> anyhow::Result<Response> {
        self.approvals.expire(now_ms());
        let approval = self
            .approvals
            .of_sandbox(workspace, id)
            .ok()
            .filter(|a| a.machine.as_deref() == Some(machine) && a.born.as_deref() == born)
            .ok_or_else(|| anyhow::anyhow!("no such action"))?;
        Ok(Response::Approval { approval })
    }

    pub(super) fn approval_list(&self, p: &Principal) -> Response {
        self.approvals.expire(now_ms());
        Response::Approvals {
            approvals: self.approvals.list(p, &self.profile().users),
        }
    }

    /// The owner's answer. An approval is done at once, in the background.
    pub(super) fn approval_decide(
        self: &Arc<Self>,
        id: &str,
        approve: bool,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let approval = self
            .approvals
            .decide(p, &self.profile().users, id, approve, now_ms())
            .map_err(anyhow::Error::msg)?;
        tracing::info!(
            "action {id} {} by {}",
            approval.state.word(),
            approval.decided_by.as_deref().unwrap_or("?")
        );
        if approval.state == State::Approved {
            let d = self.clone();
            let id = approval.id.clone();
            tokio::spawn(async move { d.do_approved(&id).await });
        }
        Ok(Response::Approval { approval })
    }

    /// Does an approved action, once, and tells its owner how it went.
    async fn do_approved(self: &Arc<Self>, id: &str) {
        let Ok(a) = self.approvals.update(id, |_| {}) else {
            return;
        };
        let r = self.perform(&a).await;
        let done = self.approvals.update(id, |a| {
            a.done_ms = Some(now_ms());
            match r {
                Ok(result) => {
                    a.state = State::Done;
                    a.result = Some(result);
                }
                Err(e) => {
                    a.state = State::Failed;
                    a.error = Some(format!("{e:#}"));
                }
            }
        });
        match done {
            Ok(a) => self.approval_ended(&a),
            Err(e) => tracing::error!("recording how action {id} went: {e}"),
        }
    }

    /// Whether the sandbox that asked still holds `a`'s credential with
    /// approval, as it was made: this machine's own sandbox, or the grant
    /// ledger's row of a worker's.
    fn still_granted(&self, a: &Approval) -> anyhow::Result<()> {
        let (holds, born) = match &a.machine {
            None => {
                let w = self
                    .get(&a.workspace)
                    .ok_or_else(|| anyhow::anyhow!("the sandbox that asked is gone"))?;
                (w.policy.ask.contains(&a.credential), w.born)
            }
            Some(m) => {
                // A machine that left the fleet asks for nothing any more.
                if !self.other_machines().iter().any(|x| &x.id == m) {
                    anyhow::bail!("the machine the sandbox ran on left the fleet");
                }
                let r = self
                    .grant_row(m, &a.workspace)?
                    .ok_or_else(|| anyhow::anyhow!("the sandbox that asked is gone"))?;
                // A worker too old to say how its sandbox was made says
                // nothing: the request was taken from that same row.
                (r.ask.contains(&a.credential), r.born.or(a.born.clone()))
            }
        };
        if born != a.born {
            anyhow::bail!("the sandbox that asked was removed; this one only has its id");
        }
        if !holds {
            anyhow::bail!(
                "{} is no longer granted to the sandbox with approval",
                a.credential
            );
        }
        Ok(())
    }

    /// The action itself, with the credential, only while the sandbox that
    /// asked still holds it with approval.
    async fn perform(&self, a: &Approval) -> anyhow::Result<String> {
        self.still_granted(a)?;
        // An access token that lasts through the request.
        if self.is_control_plane() {
            self.refresh_oauth(Some(std::slice::from_ref(&a.credential)))
                .await;
        }
        let c = self
            .vault
            .list()?
            .into_iter()
            .find(|c| c.name == a.credential)
            .ok_or_else(|| anyhow::anyhow!("{} was removed", a.credential))?;
        // The account the owner saw: a credential put in its place under
        // the same name since is another one.
        if account_of(&a.action, &c) != a.account {
            anyhow::bail!(
                "{} is no longer {}'s connection; nothing was done",
                a.credential,
                a.account
            );
        }
        if !able(&a.action, &c) {
            anyhow::bail!("{} can no longer do that", a.credential);
        }
        match &a.action {
            Action::MailSend(m) => crate::gmail::send(&self.oauth_http, &c.value, m).await,
            Action::SlackPost(m) => {
                let team = c
                    .connection
                    .as_ref()
                    .and_then(|x| x.accounts.first())
                    .map(|a| a.id.clone())
                    .unwrap_or_default();
                crate::slack::post(&self.oauth_http, &c.value, &team, m).await
            }
            Action::SmsSend(m) => {
                let from = sms_from(&c).unwrap_or_default();
                crate::twilio::send(&self.oauth_http, &c.value, from, m).await
            }
        }
    }

    fn approval_ended(&self, a: &Approval) {
        let (title, text) = ended_words(a);
        let n = self.notice_now(
            format!("approval:{}:done", a.id),
            EventKind::Message,
            title,
            text,
            Self::approval_link(&a.id),
        );
        self.notice(n, Audience::of(a.owner.as_deref()));
    }

    /// Actions a restart cut off after their approval: whether they were
    /// done is not known, so none is done again.
    pub(super) fn resume_approvals(&self) {
        for a in self.approvals.approved() {
            let r = self.approvals.update(&a.id, |a| {
                a.state = State::Failed;
                a.done_ms = Some(now_ms());
                a.error = Some(
                    "dined restarted while doing it: it may or may not have been done, so it is not done again; check before asking again".into(),
                );
            });
            if let Ok(a) = r {
                self.approval_ended(&a);
            }
        }
    }
}

/// The owner's bell for a new request: short, the request in full is on
/// its page, which is what the owner approves.
fn asked_words(a: &Approval) -> (String, String) {
    match &a.action {
        Action::MailSend(m) => {
            let cc = match m.cc.is_empty() {
                true => String::new(),
                false => format!(", cc {}", m.cc.join(", ")),
            };
            (
                format!("Approve an email to {}?", m.to.join(", ")),
                format!(
                    "{} asks to send an email as {} to {}{cc}, subject \"{}\". Read it in full before you approve it; nothing is sent until you do.",
                    a.agent_title,
                    a.account,
                    m.to.join(", "),
                    m.subject
                ),
            )
        }
        Action::SmsSend(m) => (
            format!("Approve a text to {}?", m.to),
            format!(
                "{} asks to text {} from {}. Read it before you approve it; nothing is sent until you do.",
                a.agent_title, m.to, a.account
            ),
        ),
        Action::SlackPost(m) => (
            format!("Approve a Slack message to {}?", m.channel),
            format!(
                "{} asks to post to {} on Slack as {}. Read it in full before you approve it; nothing is posted until you do.",
                a.agent_title, m.channel, a.account
            ),
        ),
    }
}

/// The owner's bell once it was done, or could not be.
fn ended_words(a: &Approval) -> (String, String) {
    let done = a.state == State::Done;
    let why = || a.error.clone().unwrap_or_else(|| a.state.word().into());
    match &a.action {
        Action::MailSend(m) => match done {
            true => (
                format!("Sent: {}", m.subject),
                format!("Sent as {} to {}.", a.account, m.to.join(", ")),
            ),
            false => (format!("Not sent: {}", m.subject), why()),
        },
        Action::SmsSend(m) => match done {
            true => (
                format!("Texted {}", m.to),
                format!("Sent from {}.", a.account),
            ),
            false => (format!("Not texted {}", m.to), why()),
        },
        Action::SlackPost(m) => match done {
            true => (
                format!("Posted to {} on Slack", m.channel),
                format!("Posted as {}.", a.account),
            ),
            false => (format!("Not posted to {}", m.channel), why()),
        },
    }
}
