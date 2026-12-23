//! Phone calls (`crate::calls`) on a running machine: a sandbox asks, the
//! owner's bell rings with the number and the goal, the owner approves or
//! declines in the app, and an approved call is placed with Vapi
//! (`crate::vapi`) and followed until it ends. The Vapi key is sealed in
//! this machine's database and used only here: no sandbox ever holds it,
//! not even as a placeholder, so nothing dials without an approval.

use super::{Daemon, now_ms};
use crate::authz::Principal;
use crate::calls::{Kept, Requester};
use crate::notify::Audience;
use dine_proto::Response;
use dine_proto::calls::{Ask, Call, Settings, State};
use dine_proto::delegate::Caller;
use dine_proto::notify::EventKind;
use std::sync::Arc;
use std::time::Duration;

/// Where the Vapi key is sealed (`state::Db::secret_put`).
const KEY_SECRET: &str = "calls-vapi-key";
/// How often a live call is read back.
const POLL: Duration = Duration::from_secs(2);
const MAX_KEY: usize = 512;

impl Daemon {
    fn vapi_key(&self) -> Option<String> {
        self.db.as_ref()?.secret_get(KEY_SECRET).ok().flatten()
    }

    fn vapi(&self) -> anyhow::Result<crate::vapi::Vapi> {
        let key = self.vapi_key().ok_or_else(|| {
            anyhow::anyhow!(
                "phone calls are not set up on {}: the owner connects Vapi in Settings > Connectors > Phone calls (docs/calls.md)",
                self.name()
            )
        })?;
        Ok(self.vapi_with(key))
    }

    fn vapi_with(&self, key: String) -> crate::vapi::Vapi {
        // For tests: a stand-in for Vapi, set in dined's own environment,
        // which no sandbox reaches.
        let base = std::env::var("DINE_VAPI_API").unwrap_or_else(|_| crate::vapi::BASE.to_owned());
        crate::vapi::Vapi::new(self.oauth_http.clone(), base, key)
    }

    fn call_settings(&self, p: &Principal) -> Settings {
        let k = self.calls.settings();
        Settings {
            connected: self.vapi_key().is_some(),
            numbers: k.numbers,
            limits: k.limits,
            editable: crate::authz::authorize(
                p,
                &dine_proto::Request::CallDisconnect,
                super::now(),
            ),
        }
    }

    fn call_link(id: &str) -> String {
        format!("/calls/{id}")
    }

    /// A sandbox asks to call (`dine call`): kept, and the owner's bell
    /// rings. Nothing dials here.
    pub(super) fn call_ask(
        &self,
        caller: &Caller,
        ask: Ask,
        from: Option<String>,
    ) -> anyhow::Result<Response> {
        let w = self
            .get(&caller.workspace)
            .ok_or_else(|| anyhow::anyhow!("this sandbox is being removed"))?;
        if w.bare.is_some() {
            anyhow::bail!("a bare agent cannot ask for phone calls");
        }
        // Refused now, not after the owner approved.
        self.vapi()?;
        let agent = super::notify::asking_agent(&w, from);
        let requester = Requester {
            workspace: w.id.clone(),
            agent: agent.map(|a| w.agent_id(a)),
            agent_title: agent.map_or_else(|| w.name.clone(), |a| super::notify::title_of(&w, a)),
            owner: w.owner().map(str::to_owned),
        };
        let call = self
            .calls
            .ask(&requester, ask, now_ms())
            .map_err(anyhow::Error::msg)?;
        tracing::info!("{} asks to call {}", w.id, call.id);
        let a = &call.ask;
        let n = self.notice_now(
            format!("call:{}:ask", call.id),
            EventKind::NeedsInput,
            format!("Approve a call to {}?", a.business),
            format!(
                "{} asks to call {} on {}, on behalf of {}.\nGoal: {}\nNothing dials until you approve it.",
                call.agent_title, a.business, a.to, a.on_behalf_of, a.goal
            ),
            Self::call_link(&call.id),
        );
        self.notice(n, Audience::of(call.owner.as_deref()));
        let url = format!("{}{}", self.link_base(), Self::call_link(&call.id));
        Ok(Response::CallAsked { call, url })
    }

    /// One of the asking sandbox's calls.
    pub(super) fn sandbox_call(&self, caller: &Caller, id: &str) -> anyhow::Result<Response> {
        self.calls.expire(now_ms());
        let call = self
            .calls
            .of_sandbox(&caller.workspace, id)
            .map_err(anyhow::Error::msg)?;
        Ok(Response::Call { call })
    }

    pub(super) fn sandbox_calls(&self, caller: &Caller) -> Response {
        self.calls.expire(now_ms());
        let mut calls = self.calls.list(&Principal::Owner, &Default::default());
        calls.retain(|c| c.workspace == caller.workspace);
        Response::Calls {
            calls,
            settings: None,
        }
    }

    pub(super) fn call_list(&self, p: &Principal) -> Response {
        self.calls.expire(now_ms());
        Response::Calls {
            calls: self.calls.list(p, &self.profile().users),
            settings: Some(self.call_settings(p)),
        }
    }

    /// The owner's answer. An approval dials at once, in the background.
    pub(super) fn call_decide(
        self: &Arc<Self>,
        id: &str,
        approve: bool,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if approve {
            self.vapi()?;
        }
        let limits = self.calls.settings().limits;
        let call = self
            .calls
            .decide(p, &self.profile().users, id, approve, &limits, now_ms())
            .map_err(anyhow::Error::msg)?;
        tracing::info!(
            "call {id} {} by {}",
            call.state.word(),
            call.decided_by.as_deref().unwrap_or("?")
        );
        if call.state == State::Dialing {
            self.follow_call(call.id.clone());
        }
        Ok(Response::Call { call })
    }

    /// Places (or follows again) an approved call until it ends, then
    /// tells its owner how it went.
    pub(super) fn follow_call(self: &Arc<Self>, id: String) {
        let d = self.clone();
        tokio::spawn(async move {
            let vapi = match d.vapi() {
                Ok(v) => v,
                // The key was removed after the approval.
                Err(e) => {
                    if let Ok(c) = d.calls.update(&id, |c| {
                        c.state = State::Failed;
                        c.ended_reason = Some(e.to_string());
                        c.ended_ms = Some(now_ms());
                    }) {
                        d.call_ended(&c);
                    }
                    return;
                }
            };
            match crate::calls::place(&d.calls, &vapi, &id, POLL, |_| {}).await {
                Ok(c) if c.state.is_final() => d.call_ended(&c),
                Ok(_) => {}
                Err(e) => tracing::warn!("call {id}: {e}"),
            }
        });
    }

    fn call_ended(&self, c: &Call) {
        let what = match &c.outcome {
            Some(o) => {
                let mut t = o.summary.clone();
                if o.payment_requested {
                    t.push_str("\nThey asked for payment details; none were given.");
                }
                if let Some(f) = &o.follow_up {
                    t.push_str(&format!("\nNext: {f}"));
                }
                t
            }
            None => c
                .ended_reason
                .clone()
                .unwrap_or_else(|| "No outcome was reported.".into()),
        };
        let n = self.notice_now(
            format!("call:{}:ended", c.id),
            EventKind::Message,
            format!("Call to {}: {}", c.ask.business, c.state.word()),
            what,
            Self::call_link(&c.id),
        );
        self.notice(n, Audience::of(c.owner.as_deref()));
    }

    /// Calls a restart cut off are followed again.
    pub(super) fn resume_calls(self: &Arc<Self>) {
        for c in self.calls.live() {
            self.follow_call(c.id);
        }
    }

    pub(super) async fn call_hang_up(&self, id: &str, p: &Principal) -> anyhow::Result<Response> {
        let call = self
            .calls
            .get(p, &self.profile().users, id)
            .map_err(anyhow::Error::msg)?;
        let (true, Some(pid)) = (call.state.is_live(), call.provider_id.as_deref()) else {
            anyhow::bail!("the call is not in progress");
        };
        let vapi = self.vapi()?;
        let got = crate::vapi::progress(&vapi.get(pid).await?);
        let url = got
            .control_url
            .ok_or_else(|| anyhow::anyhow!("Vapi gave no way to hang up this call"))?;
        vapi.end(&url).await?;
        Ok(Response::Call { call })
    }

    pub(super) fn call_limits_set(
        &self,
        limits: dine_proto::calls::Limits,
    ) -> anyhow::Result<Response> {
        limits.validate().map_err(anyhow::Error::msg)?;
        let k = Kept {
            limits,
            ..self.calls.settings()
        };
        self.calls.keep_settings(&k).map_err(anyhow::Error::msg)?;
        Ok(Response::Ok)
    }

    /// Keeps a Vapi key once Vapi accepts it and lists a number to call from.
    pub(super) async fn call_connect(&self, key: &str, p: &Principal) -> anyhow::Result<Response> {
        let key = key.trim();
        if key.is_empty() || key.len() > MAX_KEY || key.chars().any(|c| c.is_control() || c == ' ')
        {
            anyhow::bail!(
                "that is not a Vapi API key: copy the private key from Vapi's dashboard, API Keys"
            );
        }
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this machine keeps no secrets of its own"))?;
        let v = self.vapi_with(key.to_owned());
        let numbers = v.numbers().await?;
        if numbers.is_empty() {
            anyhow::bail!(
                "Vapi accepted the key, but the account has no phone number to call from: import a Twilio number in Vapi (Phone Numbers), then connect again (docs/calls.md)"
            );
        }
        db.secret_put(KEY_SECRET, key)?;
        let k = Kept {
            numbers: numbers.into_iter().map(|n| n.number).collect(),
            ..self.calls.settings()
        };
        self.calls.keep_settings(&k).map_err(anyhow::Error::msg)?;
        tracing::info!("connected Vapi for phone calls");
        Ok(self.call_list(p))
    }

    pub(super) fn call_disconnect(&self) -> anyhow::Result<Response> {
        if let Some(db) = &self.db {
            db.secret_remove(KEY_SECRET)?;
        }
        let k = Kept {
            numbers: vec![],
            ..self.calls.settings()
        };
        self.calls.keep_settings(&k).map_err(anyhow::Error::msg)?;
        Ok(Response::Ok)
    }
}
