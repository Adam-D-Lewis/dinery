//! Credentials granted with approval (`Policy::ask`) on a running machine:
//! an agent asks for one use (`dine mail send`), the owner's bell rings
//! with exactly what would be done, the owner approves or declines it in
//! the app, and only an approved action is done, here, with the credential
//! the sandbox never holds. Built like phone calls (`daemon::calls`).

use super::{Daemon, now_ms};
use crate::approvals::Requester;
use crate::authz::Principal;
use crate::notify::Audience;
use crate::vault::Credential;
use dine_proto::Response;
use dine_proto::approvals::{Action, Approval, Mail, State};
use dine_proto::delegate::Caller;
use dine_proto::notify::EventKind;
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

impl Daemon {
    /// Refuses granting `name` with approval to sandbox `w` unless it can
    /// do something dinery asks for (send email), and the person who
    /// approves its uses (the sandbox's owner) is the credential's own.
    pub(super) fn may_grant_ask(
        &self,
        w: &crate::model::Workspace,
        name: &str,
    ) -> anyhow::Result<()> {
        let c = self
            .vault
            .list()?
            .into_iter()
            .find(|c| c.name == name)
            .ok_or_else(|| anyhow::anyhow!("no credential named {name}"))?;
        if !sends_mail(&c) {
            anyhow::bail!(
                "{name} cannot be granted with approval: only a Google connection that can send email can, for now (dine mail send)"
            );
        }
        let approver = match w.owner() {
            None => self.device_scope(),
            Some(_) => self.scope_of(&self.owner_principal(w.owner())),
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

    /// The credential sandbox `w` is granted with approval that sends
    /// email: `name`, or the only one.
    fn mail_sender(
        &self,
        w: &crate::model::Workspace,
        name: Option<&str>,
    ) -> anyhow::Result<Credential> {
        let senders: Vec<Credential> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| w.policy.ask.contains(&c.name) && sends_mail(c))
            .collect();
        match (name, senders.as_slice()) {
            (Some(n), _) => senders.into_iter().find(|c| c.name == n).ok_or_else(|| {
                anyhow::anyhow!("{n} is not granted to this sandbox with approval to send email")
            }),
            (None, [one]) => Ok(one.clone()),
            (None, []) if !self.is_control_plane() => anyhow::bail!(
                "{NONE_GRANTED}. Granting with approval works for sandboxes on the fleet's control plane only, for now"
            ),
            (None, []) => anyhow::bail!(NONE_GRANTED),
            (None, several) => anyhow::bail!(
                "several credentials granted with approval can send email; pick one with --cred: {}",
                several
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// A sandbox asks to send an email (`dine mail send`): kept, and the
    /// owner's bell rings with all of it. Nothing is sent here.
    pub(super) fn mail_ask(
        &self,
        caller: &Caller,
        mail: Mail,
        credential: Option<String>,
        from: Option<String>,
    ) -> anyhow::Result<Response> {
        let w = self
            .get(&caller.workspace)
            .ok_or_else(|| anyhow::anyhow!("this sandbox is being removed"))?;
        if w.bare.is_some() {
            anyhow::bail!("a bare agent cannot ask to send email");
        }
        let c = self.mail_sender(&w, credential.as_deref())?;
        let account = c
            .connection
            .as_ref()
            .map(|x| x.account.clone())
            .unwrap_or_default();
        let agent = super::notify::asking_agent(&w, from);
        let requester = Requester {
            workspace: w.id.clone(),
            born: w.born.clone(),
            agent: agent.map(|a| w.agent_id(a)),
            agent_title: agent.map_or_else(|| w.name.clone(), |a| super::notify::title_of(&w, a)),
            owner: w.owner().map(str::to_owned),
        };
        let a = self
            .approvals
            .ask(
                &requester,
                Action::MailSend(mail),
                &c.name,
                &account,
                now_ms(),
            )
            .map_err(anyhow::Error::msg)?;
        tracing::info!("{} asks to send an email with {} ({})", w.id, c.name, a.id);
        let Action::MailSend(m) = &a.action;
        let cc = match m.cc.is_empty() {
            true => String::new(),
            false => format!(", cc {}", m.cc.join(", ")),
        };
        // A short notice: the email in full is on its page, which is what
        // the owner approves.
        let n = self.notice_now(
            format!("approval:{}:ask", a.id),
            EventKind::NeedsInput,
            format!("Approve an email to {}?", m.to.join(", ")),
            format!(
                "{} asks to send an email as {account} to {}{cc}, subject \"{}\". Read it in full before you approve it; nothing is sent until you do.",
                a.agent_title,
                m.to.join(", "),
                m.subject
            ),
            Self::approval_link(&a.id),
        );
        self.notice(n, Audience::of(a.owner.as_deref()));
        let url = format!("{}{}", self.link_base(), Self::approval_link(&a.id));
        Ok(Response::ApprovalAsked { approval: a, url })
    }

    /// One of the asking sandbox's actions.
    pub(super) fn sandbox_approval(&self, caller: &Caller, id: &str) -> anyhow::Result<Response> {
        self.approvals.expire(now_ms());
        let approval = self
            .approvals
            .of_sandbox(&caller.workspace, id)
            .map_err(anyhow::Error::msg)?;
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

    /// The action itself, with the credential, only while the sandbox that
    /// asked still holds it with approval.
    async fn perform(&self, a: &Approval) -> anyhow::Result<String> {
        let w = self
            .get(&a.workspace)
            .ok_or_else(|| anyhow::anyhow!("the sandbox that asked is gone"))?;
        if w.born != a.born {
            anyhow::bail!("the sandbox that asked was removed; this one only has its id");
        }
        if !w.policy.ask.contains(&a.credential) {
            anyhow::bail!(
                "{} is no longer granted to the sandbox with approval",
                a.credential
            );
        }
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
        if c.connection.as_ref().map(|x| x.account.as_str()) != Some(a.account.as_str()) {
            anyhow::bail!(
                "{} is no longer {}'s connection; nothing was sent",
                a.credential,
                a.account
            );
        }
        match &a.action {
            Action::MailSend(m) => {
                if !sends_mail(&c) {
                    anyhow::bail!("{} can no longer send email", a.credential);
                }
                crate::gmail::send(&self.oauth_http, &c.value, m).await
            }
        }
    }

    fn approval_ended(&self, a: &Approval) {
        let Action::MailSend(m) = &a.action;
        let (title, text) = match a.state {
            State::Done => (
                format!("Sent: {}", m.subject),
                format!("Sent as {} to {}.", a.account, m.to.join(", ")),
            ),
            _ => (
                format!("Not sent: {}", m.subject),
                a.error.clone().unwrap_or_else(|| a.state.word().into()),
            ),
        };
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
