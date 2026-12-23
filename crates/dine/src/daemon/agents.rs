//! Custom agents: definitions kept with the schedules (so every machine has
//! them), and starts that use exactly a definition's settings. A start's
//! final answer is kept as a run under `agents::run_key(id)`, watched by
//! the scheduler like a scheduled run, so it gets a run page and a notice.

use super::{Daemon, now_ms};
use crate::authz::Principal;
use dine_proto::agents::{self, AgentDef, CredFacts, def_of_run_key, run_key};
use dine_proto::schedule::{Keep, Run, RunStatus, Schedule, Target, When};
use dine_proto::share::Access;
use dine_proto::{AgentId, Request, Response};
use std::sync::Arc;

impl Daemon {
    /// What `p` may do with `d`: their own and what is shared with them,
    /// and the built-ins (which belong to nobody: saving one makes it the
    /// saver's).
    pub(super) fn def_access(&self, p: &Principal, d: &AgentDef) -> Access {
        if d.builtin {
            return Access::Edit;
        }
        self.item_access(p, d.owner.as_deref(), &d.shared)
    }

    /// Whether `p` owns `d`.
    fn owns_def(&self, p: &Principal, d: &AgentDef) -> bool {
        self.owns_item(p, d.owner.as_deref())
    }

    /// The credentials `p` gets when they start something the person
    /// `owner` (an email; `None`: the fleet owner) saved with `ids`: their
    /// own of the same names. Each must exist, or the start is refused.
    pub(super) fn own_credentials(
        &self,
        what: &str,
        ids: &[String],
        owner: Option<&str>,
        p: &Principal,
        known: &[crate::vault::Credential],
    ) -> anyhow::Result<Vec<String>> {
        let theirs = self.scope_of(&self.owner_principal(owner));
        let mine = self.scope_of(p);
        let mut out = Vec::new();
        for id in ids {
            let shown = theirs.shown(id);
            let found = [mine.stored_name(&shown).ok(), Some(shown.clone())]
                .into_iter()
                .flatten()
                .find(|c| mine.sees(c) && known.iter().any(|k| &k.name == c));
            match found {
                Some(c) => out.push(c),
                None => anyhow::bail!(
                    "{what} needs a credential named {shown} of your own: add it in Settings, Credentials, or ask its owner to let its runs use its own"
                ),
            }
        }
        Ok(out)
    }

    /// Whether run `r` of something `owner` saved is `p`'s: whoever
    /// started it by hand, else that owner's.
    pub(super) fn owns_run(&self, p: &Principal, r: &Run, owner: Option<&str>) -> bool {
        self.owns_item(p, r.started_by.as_deref().or(owner))
    }

    /// The definition `id` as people see it (a built-in until saved).
    pub(super) fn agent_def(&self, id: &str) -> Option<AgentDef> {
        let stored = self.schedules.lock().unwrap().agents.clone();
        agents::visible(&stored).into_iter().find(|d| d.id == id)
    }

    /// What the least-privilege rules need about the credentials `p` sees here.
    fn cred_facts(&self, p: &Principal) -> Vec<CredFacts> {
        let scope = self.scope_of(p);
        self.vault
            .list()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| scope.sees(&c.name))
            .map(|c| CredFacts {
                name: scope.shown(&c.name),
                sign_in: crate::presets::sign_in_envs().any(|e| e == c.env),
                scopes: c.oauth.as_ref().map(|o| o.scopes.clone()),
                hosts: c.hosts,
                id: c.name,
            })
            .collect()
    }

    pub(super) fn agent_def_list(&self, p: &Principal) -> anyhow::Result<Response> {
        let (stored, all_runs) = {
            let g = self.schedules.lock().unwrap();
            (g.agents.clone(), g.runs.clone())
        };
        let defs: Vec<AgentDef> = agents::visible(&stored)
            .into_iter()
            .filter(|d| self.def_access(p, d) != Access::None)
            .collect();
        let facts = self.cred_facts(p);
        let warnings = defs
            .iter()
            .map(|d| (d.id.clone(), agents::warnings(d, &facts)))
            .collect();
        let mut runs: Vec<Run> = all_runs
            .into_iter()
            // Each person's runs are their own.
            .filter(|r| {
                def_of_run_key(&r.schedule)
                    .and_then(|id| defs.iter().find(|d| d.id == id))
                    .is_some_and(|d| self.owns_run(p, r, d.owner.as_deref()))
            })
            .collect();
        runs.sort_by_key(|r| std::cmp::Reverse(r.created_ms));
        Ok(Response::AgentDefs {
            defs,
            warnings,
            runs,
        })
    }

    pub(super) fn agent_def_save(
        &self,
        mut d: AgentDef,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        // An older app sends an emoji: kept as the Lucide icon it means.
        d.icon = agents::icon_name(&d.icon);
        d.check().map_err(anyhow::Error::msg)?;
        // Checked as a sandbox would take them, so a start never fails on them.
        crate::policy::apply(
            &Default::default(),
            &dine_proto::PolicyChange::NetSet {
                network: d.network.clone(),
            },
        )?;
        let tune = crate::harness::Tune {
            model: d.model.as_deref(),
            instructions: Some(d.instructions.as_str()).filter(|i| !i.trim().is_empty()),
            effort: None,
        };
        crate::harness::check(&d.harness, d.prompt_for(None).as_deref(), &tune)?;
        if let Some(m) = &d.machine {
            let known = self.fleet.lock().unwrap().members().machines;
            if !known.keys().any(|k| k.to_string() == *m) {
                anyhow::bail!("no machine {m} in this fleet");
            }
        }
        let (now, email) = (now_ms(), p.email());
        d.shared =
            dine_proto::share::check(std::mem::take(&mut d.shared)).map_err(anyhow::Error::msg)?;
        let lend = d.lend_credentials;
        let edit_ok = |o: &AgentDef| self.def_access(p, o) == Access::Edit;
        let owns = |o: &AgentDef| o.builtin || self.owns_def(p, o);
        let builtin = agents::builtins().into_iter().find(|b| b.id == d.id);
        let oauth_here: Vec<String> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| c.oauth.is_some())
            .map(|c| c.name)
            .collect();
        self.schedule_edit(|g| {
            let old = g.agents.iter().find(|o| o.id == d.id).cloned().or(builtin);
            match &old {
                Some(o) if !o.deleted => {
                    if !edit_ok(o) {
                        anyhow::bail!("no custom agent {}", d.id);
                    }
                    // Who it is shared with, and what it lends, are its
                    // owner's to set.
                    // So is whether dine may type into its agents.
                    if !owns(o) {
                        d.shared = o.shared.clone();
                        d.lend_credentials = o.lend_credentials;
                        d.auto_nudge = o.auto_nudge;
                    } else {
                        d.lend_credentials = lend;
                    }
                    d.owner = match o.builtin {
                        true => email.clone(),
                        false => o.owner.clone(),
                    };
                    d.created_ms = o.created_ms;
                    d.updated_ms = now.max(o.updated_ms + 1);
                }
                // A new one, or one that was deleted and is made again.
                _ => {
                    d.owner = email;
                    d.created_ms = now;
                    d.updated_ms = now.max(old.as_ref().map_or(0, |o| o.updated_ms + 1));
                }
            }
            // What it still needs is dine's to say, never the client's: a
            // built-in waits until it holds an OAuth (Google) credential
            // this machine keeps.
            d.setup = match d.credentials.iter().any(|c| oauth_here.contains(c)) {
                true => None,
                false => old.and_then(|o| o.setup),
            };
            d.builtin = false;
            d.deleted = false;
            agents::merge_defs(&mut g.agents, std::slice::from_ref(&d));
            Ok(())
        })
    }

    pub(super) fn agent_def_remove(&self, id: &str, p: &Principal) -> anyhow::Result<Response> {
        let def = self
            .agent_def(id)
            .filter(|d| !d.builtin && self.def_access(p, d) == Access::Edit)
            .ok_or_else(|| anyhow::anyhow!("no custom agent {id}"))?;
        let now = now_ms();
        self.schedule_edit(|g| {
            let mut gone = def.clone();
            gone.deleted = true;
            gone.builtin = false;
            gone.updated_ms = now.max(def.updated_ms + 1);
            agents::merge_defs(&mut g.agents, &[gone]);
            Ok(())
        })
    }

    /// Starts `id` here with exactly its settings, and keeps the start as
    /// a run so its answer gets a page and a notice.
    pub(super) async fn agent_def_start(
        self: &Arc<Self>,
        id: &str,
        prompt: Option<String>,
        files: Vec<dine_proto::files::Attachment>,
        p: &Principal,
        here: &str,
    ) -> anyhow::Result<Response> {
        let def = self
            .agent_def(id)
            .filter(|d| self.def_access(p, d) != Access::None)
            .ok_or_else(|| anyhow::anyhow!("no custom agent {id}"))?;
        let started_by = Some(self.starter(p));
        let me = self.identity.public().to_string();
        // On the machine the definition names, else where it was asked to start.
        let target = def.machine.clone().unwrap_or_else(|| here.to_owned());
        if def.machine.as_ref().is_some_and(|m| m != here) {
            let name = self
                .find_machine(&target)
                .map_or_else(|_| target.clone(), |m| m.name);
            anyhow::bail!("{} runs on {name}; start it there", def.name);
        }
        let (agent, notes) = match target == me {
            true => {
                self.start_def(&def, prompt.as_deref(), files, p, None)
                    .await?
            }
            false => {
                // A run the worker boots and the control plane watches.
                let m = self.find_machine(&target)?;
                let stub = Run {
                    id: super::schedule::random_id(),
                    schedule: run_key(&def.id),
                    due: 0,
                    manual: true,
                    created_ms: now_ms(),
                    started_ms: None,
                    finished_ms: None,
                    status: RunStatus::Queued,
                    agent: None,
                    message: None,
                    answer: None,
                    output: None,
                    output_from: None,
                    machine: Some(target.clone()),
                    note: None,
                    updated_ms: now_ms(),
                    started_by: started_by.clone(),
                };
                let mut s = self
                    .def_schedule(std::slice::from_ref(&def), &stub)
                    .ok_or_else(|| anyhow::anyhow!("no custom agent {id}"))?;
                s.owner = p.email().or(s.owner);
                if let Some(pr) = &prompt {
                    s.target.prompt = pr.clone();
                }
                s.files = files.clone();
                let github = self.grant_offer(&target, &stub, &s, Some(&def)).await?;
                let req = Request::RunStart {
                    run: Box::new(stub),
                    schedule: Box::new(s),
                    def: Some(Box::new(def.clone())),
                    github,
                };
                match self.ask_peer_ok(&m, &req).await? {
                    Response::Created { agent, notes } => (agent, notes),
                    other => anyhow::bail!("unexpected reply {other:?}"),
                }
            }
        };
        let me = target;
        let now = now_ms();
        let run = Run {
            id: super::schedule::random_id(),
            schedule: run_key(&def.id),
            due: now / 1000,
            manual: true,
            created_ms: now,
            started_ms: Some(now),
            finished_ms: None,
            status: RunStatus::Running,
            agent: Some(agent.clone()),
            message: None,
            answer: None,
            output: None,
            output_from: None,
            machine: Some(me),
            note: None,
            updated_ms: now,
            started_by,
        };
        self.schedule_edit(|g| {
            g.runs.push(run);
            Ok(())
        })?;
        Ok(Response::Created { agent, notes })
    }

    /// The credentials `def`, which names `ids`, starts with for `p`, by
    /// vault name, and who lends them. Someone it is shared with starts it
    /// with their own, unless its owner lends its own.
    pub(super) fn def_credentials(
        &self,
        def: &AgentDef,
        ids: Vec<String>,
        p: &Principal,
        known: &[crate::vault::Credential],
    ) -> anyhow::Result<(Vec<String>, Option<super::lifecycle::Lent>)> {
        let owner = def.owner.as_deref();
        Ok(match def.builtin || self.owns_def(p, def) {
            true => (ids, None),
            false if def.lend_credentials => (
                self.lent(owner, &ids)?,
                Some(super::lifecycle::Lent {
                    owner: def.owner.clone(),
                }),
            ),
            false => (
                self.own_credentials(&def.name, &ids, owner, p, known)?,
                None,
            ),
        })
    }

    /// A new sandbox for `def` on this machine, as `agentdef::launch` says.
    pub(super) async fn start_def(
        self: &Arc<Self>,
        def: &AgentDef,
        prompt: Option<&str>,
        files: Vec<dine_proto::files::Attachment>,
        p: &Principal,
        proof: Option<dine_proto::control::GrantProof>,
    ) -> anyhow::Result<(AgentId, Vec<String>)> {
        let l = crate::agentdef::launch(def, prompt).map_err(anyhow::Error::msg)?;
        let known = self.known_credentials().await?;
        let (credentials, lent) = self.def_credentials(def, l.credentials, p, &known)?;
        let chrome = self.chrome_choose_all(&def.browser_profiles, p).await?;
        self.new_workspace(
            l.projects,
            l.spec,
            Some(credentials),
            p,
            &known,
            super::lifecycle::Extras {
                size: l.size,
                files,
                network: Some(l.network),
                model: l.model,
                instructions: l.instructions,
                no_delegate: l.no_delegate,
                // A definition that allows delegation allows children only.
                delegate: u8::from(!l.no_delegate),
                chrome,
                bare: l.bare,
                untrusted: l.untrusted,
                lent,
                proof,
                ..Default::default()
            },
        )
    }

    /// The schedule a definition's own start is watched as: never due by
    /// itself, its sandbox kept (someone started it to look at it), its
    /// notice for whoever started it.
    pub(super) fn def_schedule(&self, stored: &[AgentDef], run: &Run) -> Option<Schedule> {
        let id = def_of_run_key(&run.schedule)?;
        let def = agents::visible(stored).into_iter().find(|d| d.id == id)?;
        let me = self.identity.public().to_string();
        let owner = run
            .agent
            .as_ref()
            .and_then(|a| self.get(&a.workspace))
            .and_then(|w| w.agents.first().and_then(|a| a.started_by.clone()))
            .or(def.owner.clone());
        Some(Schedule {
            id: run.schedule.clone(),
            name: def.name.clone(),
            machine: run.machine.clone().unwrap_or(me),
            target: Target {
                repos: def.repos.clone(),
                harness: def.harness.clone(),
                prompt: def.prompt.clone(),
                credentials: Some(def.credentials.clone()),
                machine: def.machine.clone(),
                size: def.size,
                keep: Keep::All,
                network: Some(def.network.clone()),
                agent_def: Some(def.id.clone()),
                delegate: 0,
                browser_profiles: vec![],
                bare: def.bare,
                github: None,
            },
            when: When::At { at: 0 },
            tz: "UTC".into(),
            paused: true,
            idle_wait_secs: dine_proto::schedule::DEFAULT_IDLE_WAIT_SECS,
            created_ms: def.created_ms,
            updated_ms: def.updated_ms,
            deleted: false,
            owner,
            overlap: true,
            files: Vec::new(),
            shared: Vec::new(),
            lend_credentials: false,
            auto_nudge: def.auto_nudge,
        })
    }
}
