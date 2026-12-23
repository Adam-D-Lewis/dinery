//! The grant ledger on the control plane (`crate::grants`), and what a
//! worker does to be granted: it hands on the proof a sandbox's grants came
//! with, and reports its sandboxes once after the upgrade.

use super::Daemon;
use crate::authz::Principal;
use crate::github_limit::Swap;
use crate::grants::{Allowance, Ledger, OFFER_MS, Offer};
use crate::vault::Credential;
use dine_proto::control::{GrantProof, ImportedGrant, Secret};
use dine_proto::schedule::{Run, Schedule};
use dine_proto::{Request, Response, WorkspaceId};
use std::collections::BTreeSet;
use std::sync::Arc;

tokio::task_local! {
    /// The proof the request being answered came with: a device's signature.
    pub(crate) static PROOF: Option<GrantProof>;
}

/// The proof of the request being answered, if it came signed.
pub(super) fn current_proof() -> Option<GrantProof> {
    PROOF.try_with(Clone::clone).ok().flatten()
}

/// Why a worker cannot grant from its own socket.
pub(super) const NEEDS_DEVICE: &str = "credentials and Chrome profiles reach a sandbox on a worker only when the app or a device of the fleet asks (or a schedule or workflow starts it): grant them from the app, start the agent on the control plane, or sign this machine's CLI in as a device with dine device key";

impl Daemon {
    /// On a worker, a signed request's signature checked as the control
    /// plane will check it, so a bad one is refused at once instead of
    /// failing the sandbox later: made for this machine, recently, by a
    /// device of the fleet. The control plane still decides. Returns who
    /// signed it, as `signer` says: a device of the fleet (or the person
    /// its sign-in gateway vouched for), none when unsigned or on the
    /// control plane.
    pub(crate) fn check_signed(&self, proof: &GrantProof) -> Result<Option<Principal>, String> {
        self.signer_of(proof)
    }

    /// On a worker, who signed the request being answered: the device of
    /// the fleet whose key signed it, or the person its sign-in gateway
    /// vouched for. The CLI signs with its device key (`dine device key`),
    /// so what it asks is judged here as the control plane will judge it:
    /// as that device's. None when the request came unsigned.
    pub(super) fn signer(&self) -> Option<Principal> {
        self.signer_of(&current_proof()?).ok().flatten()
    }

    fn signer_of(&self, proof: &GrantProof) -> Result<Option<Principal>, String> {
        let GrantProof::Signed { signature, request } = proof else {
            return Ok(None);
        };
        if self.is_control_plane() {
            return Ok(None);
        }
        let me = self.identity.public().to_string();
        let v = crate::grants::verify(signature, request, &me, super::now_ms())?;
        if !self.is_client(&v.key) {
            return Err(
                "signed by a key that is no device of the fleet: admit it with dine device add"
                    .into(),
            );
        }
        self.signed_principal(&v.key, v.as_user.as_deref())
            .map(Some)
    }

    /// Who a signature by `key` (a device of the fleet), for `as_user`,
    /// stands for. A plain device is the fleet owner's, and never speaks
    /// for a person; a sign-in gateway speaks only for the people signed in
    /// through it, and its own signature has the rights of the app on a
    /// LAN-open port, never a device's (it cannot let a device in or move
    /// anything only a device may).
    pub(crate) fn signed_principal(
        &self,
        key: &iroh::PublicKey,
        as_user: Option<&str>,
    ) -> Result<Principal, String> {
        let gateway = self.is_gateway(key);
        match as_user {
            None if gateway => Ok(Principal::LanOpen),
            None => Ok(Principal::Client(*key)),
            Some(_) if !gateway => Err("only a sign-in gateway signs for a person".into()),
            Some(email) => match self.profile().users.get(email) {
                Some(role) => Ok(Principal::User {
                    role: *role,
                    email: email.to_owned(),
                }),
                None => Err(format!("{email} may not sign in to this fleet")),
            },
        }
    }

    /// Reads, changes and saves the ledger, one change at a time.
    fn ledger_edit<T>(&self, f: impl FnOnce(&mut Ledger) -> T) -> anyhow::Result<T> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("{} is not the fleet's control plane", self.name()))?;
        let _one = self.ledger.lock().unwrap();
        let mut l: Ledger = db.doc_get(crate::grants::DOC)?.unwrap_or_default();
        let before = l.clone();
        let out = f(&mut l);
        if l != before {
            db.doc_put(crate::grants::DOC, &l)?;
        }
        Ok(out)
    }

    /// The ledger row of sandbox `w` on `machine`.
    pub(super) fn grant_row(
        &self,
        machine: &str,
        w: &WorkspaceId,
    ) -> anyhow::Result<Option<crate::grants::Row>> {
        self.ledger_edit(|l| l.row(machine, w).cloned())
    }

    /// Takes a signature's nonce, once: `false` when it was used already.
    pub(super) fn ledger_use_nonce(&self, nonce: &str) -> anyhow::Result<bool> {
        let now = super::now_ms();
        self.ledger_edit(|l| l.use_nonce(nonce, now))
    }

    /// On the control plane at start: the machines of the fleet now may
    /// each report their sandboxes' grants once.
    pub(super) fn begin_ledger(&self) {
        let me = self.identity.public().to_string();
        let machines: Vec<String> = self
            .other_machines()
            .into_iter()
            .map(|m| m.id)
            .filter(|m| *m != me)
            .collect();
        if let Err(e) = self.ledger_edit(|l| l.begin(machines)) {
            tracing::warn!("the grant ledger: {e:#}");
        }
    }

    /// `Request::GrantLedger`.
    pub(super) fn grant_ledger(&self) -> anyhow::Result<Response> {
        let l = self.ledger_edit(|l| l.clone())?;
        Ok(Response::GrantLedger {
            ledger: serde_json::to_value(l)?,
        })
    }

    /// `Request::CpGrantImport` from `machine`.
    pub(super) fn cp_grant_import(
        &self,
        machine: &str,
        grants: Vec<ImportedGrant>,
    ) -> anyhow::Result<Response> {
        let now = super::now_ms();
        self.ledger_edit(|l| {
            if !l.may_import.remove(machine) {
                return;
            }
            for g in grants {
                // Never widens what a sandbox was granted with a proof.
                if l.row(machine, &g.workspace).is_some() {
                    continue;
                }
                let row = l
                    .rows
                    .entry(machine.to_owned())
                    .or_default()
                    .entry(g.workspace.clone())
                    .or_default();
                row.credentials.extend(g.credentials.iter().cloned());
                row.chrome.extend(g.chrome);
                row.asked_by = "the worker, at the upgrade".into();
                row.at_ms = now;
                row.imported = true;
                l.log(
                    now,
                    machine,
                    Some(&g.workspace),
                    "imported",
                    &g.credentials,
                    "reported once by the worker at the upgrade",
                );
            }
        })?;
        Ok(Response::Ok)
    }

    /// The credentials a person may grant a new sandbox without naming
    /// them: their defaults, for the agent preset `preset` when known.
    fn default_bound(
        &self,
        who: &Principal,
        preset: Option<&str>,
    ) -> anyhow::Result<BTreeSet<String>> {
        let mine = self.vault_of(who)?;
        Ok(match preset.and_then(crate::presets::find) {
            Some(p) => crate::policy::default_credentials(&mine, &crate::presets::sign_ins(p))
                .granted
                .into_iter()
                .collect(),
            None => mine
                .into_iter()
                .filter(|c| c.granted_by_default() || c.connection.is_some())
                .filter(|c| !c.ask_only())
                .map(|c| c.name)
                .collect(),
        })
    }

    /// What a sandbox that names no credentials may hold: the defaults of
    /// `who`, with `github` in place of what it replaces. Of the GitHub App
    /// connections only the one the defaults pick: `default_bound` is wider,
    /// and a worker could claim one its sandbox was never to get.
    fn default_allowance(
        &self,
        who: &Principal,
        preset: Option<&str>,
        github: &Swap,
    ) -> anyhow::Result<BTreeSet<String>> {
        let mine = self.vault_of(who)?;
        let sign_ins = preset
            .and_then(crate::presets::find)
            .map(crate::presets::sign_ins)
            .unwrap_or_default();
        let picked = crate::policy::default_credentials(&mine, &sign_ins).granted;
        let is_app = |n: &String| {
            mine.iter()
                .any(|c| c.name == *n && crate::github_limit::is_app(c))
        };
        let bound = self.default_bound(who, preset)?;
        Ok(github
            .apply(
                bound
                    .into_iter()
                    .filter(|n| picked.contains(n) || !is_app(n)),
            )
            .into_iter()
            .collect())
    }

    /// No GitHub App connection of `who`, but those they set apart, which
    /// are given as they are.
    fn no_github_app(&self, who: &Principal) -> anyhow::Result<Swap> {
        Ok(Swap {
            drop: self
                .vault_of(who)?
                .into_iter()
                .filter(|c| crate::github_limit::is_app(c) && !crate::github_limit::is_exact(c))
                .map(|c| c.name)
                .collect(),
            ..Swap::default()
        })
    }

    /// The credential an agent of preset `preset` started by `who` signs
    /// in to its model with (`StartTune::sign_in`).
    fn sign_in_bound(
        &self,
        who: &Principal,
        preset: Option<&str>,
    ) -> anyhow::Result<BTreeSet<String>> {
        let Some(p) = preset.and_then(crate::presets::find) else {
            return Ok(BTreeSet::new());
        };
        let mine = self.vault_of(who)?;
        Ok(
            crate::policy::sign_in_credentials(&mine, &crate::presets::sign_ins(p))
                .into_iter()
                .collect(),
        )
    }

    /// The stored credentials `who` sees.
    fn vault_of(&self, who: &Principal) -> anyhow::Result<Vec<Credential>> {
        let scope = self.scope_of(who);
        Ok(self
            .vault
            .list()?
            .into_iter()
            .filter(|c| scope.sees(&c.name))
            .collect())
    }

    /// Chrome profile ids `names` are for `who`; unknown ones none.
    async fn chrome_ids(&self, names: &[String], who: &Principal) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for n in names {
            if let Ok(c) = self.chrome_choose_all(std::slice::from_ref(n), who).await {
                out.extend(c.into_iter().map(|c| c.profile));
            }
        }
        out
    }

    /// What a device signed for `machine`, and who that is, once they may
    /// ask it.
    fn signed_request(
        &self,
        machine: &str,
        signature: &dine_proto::control::Signature,
        request: &str,
    ) -> Result<(crate::grants::Verified, Principal), String> {
        let v = crate::grants::verify(signature, request, machine, super::now_ms())?;
        if !self.is_client(&v.key) {
            return Err("signed by a key that is no device of the fleet".into());
        }
        let p = self.signed_principal(&v.key, v.as_user.as_deref())?;
        if !crate::authz::authorize(&p, &v.request, super::now()) {
            return Err("the signer may not ask that".into());
        }
        Ok((v, p))
    }

    /// `Request::CpGithubParts`, on the control plane: for the sandbox
    /// `machine` is about to start as `proof` was signed.
    pub(super) async fn cp_github_parts(
        &self,
        machine: &str,
        proof: &GrantProof,
    ) -> anyhow::Result<Response> {
        let GrantProof::Signed { signature, request } = proof else {
            anyhow::bail!("only what a device signed says which repositories");
        };
        let (v, p) = self
            .signed_request(machine, signature, request)
            .map_err(anyhow::Error::msg)?;
        self.member_scope(&p, &v.request)
            .map_err(anyhow::Error::msg)?;
        let asked = super::github_app::Asked::of(&v.request)
            .ok_or_else(|| anyhow::anyhow!("that request starts no agent"))?;
        let swap = self.github_of_new(asked.elsewhere(), &p).await?;
        Ok(Response::GithubParts {
            add: swap.add,
            drop: swap.drop,
            notes: swap.notes,
        })
    }

    /// What a device's signed request lets a sandbox on `machine` hold,
    /// checked with the signer's own rights; and the signature's nonce.
    async fn signed_allowance(
        &self,
        machine: &str,
        signature: &dine_proto::control::Signature,
        request: &str,
    ) -> Result<(Allowance, String), String> {
        let (v, p) = self.signed_request(machine, signature, request)?;
        let scope = self.scope_of(&p);
        match &v.request {
            // The sandbox is on `machine`: the control plane has only its
            // ledger row, which says whose it is.
            Request::UpdatePolicy { workspace, change } => {
                let owner = self
                    .ledger_edit(|l| l.row(machine, workspace).map(|r| r.person.clone()))
                    .map_err(|e| format!("{e:#}"))?
                    .ok_or_else(|| format!("{workspace} on that machine holds no grant"))?;
                if !p.sees_owner(&self.profile().users, owner.as_deref()) {
                    return Err("that agent belongs to someone else".into());
                }
                if let dine_proto::PolicyChange::Grant { credential }
                | dine_proto::PolicyChange::GrantAsk { credential } = change
                {
                    self.may_lend(owner.as_deref(), credential, &scope.shown(credential))?;
                }
                if let dine_proto::PolicyChange::GrantAsk { credential } = change {
                    self.may_grant_ask_to(owner.as_deref(), credential)
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                }
            }
            r => self.member_scope(&p, r)?,
        }
        let mut a = Allowance {
            person: p.email(),
            asked_by: match &v.as_user {
                Some(e) => format!("{e} through the sign-in gateway {}", v.key.fmt_short()),
                None => format!("the device {}", v.key.fmt_short()),
            },
            ..Allowance::default()
        };
        // The parts of GitHub connections the worker was told of for this
        // same request (`cp_github_parts`), and not the whole ones.
        let github = match super::github_app::Asked::of(&v.request) {
            Some(asked) => match self.github_of_new(asked.elsewhere(), &p).await {
                Ok(s) => s,
                // The connection changed since the worker asked: none of it
                // for this sandbox, and all else that was signed for.
                Err(e) => {
                    tracing::warn!("a sandbox on {machine} starts without GitHub: {e:#}");
                    self.no_github_app(&p).map_err(|e| format!("{e:#}"))?
                }
            },
            None => Default::default(),
        };
        match v.request {
            Request::New {
                credentials,
                agent,
                browser_profiles,
                delegate,
                bare,
                tune,
                ..
            } => {
                let credentials = match bare {
                    Some(_) => Some(credentials.unwrap_or_default()),
                    None => credentials,
                };
                a.credentials = match credentials {
                    Some(l) => github
                        .apply(l.into_iter().filter(|c| scope.sees(c)))
                        .into_iter()
                        .collect(),
                    None => self
                        .default_allowance(&p, agent.harness.preset_id(), &github)
                        .map_err(|e| format!("{e:#}"))?,
                };
                if tune.sign_in && bare.is_none() {
                    a.credentials.extend(
                        self.sign_in_bound(&p, agent.harness.preset_id())
                            .map_err(|e| format!("{e:#}"))?,
                    );
                }
                a.chrome = self.chrome_ids(&browser_profiles, &p).await;
                a.delegate = delegate;
            }
            Request::UpdatePolicy { workspace, change } => {
                match change {
                    dine_proto::PolicyChange::Grant { credential } if scope.sees(&credential) => {
                        a.credentials.insert(credential);
                    }
                    dine_proto::PolicyChange::GrantAsk { credential }
                        if scope.sees(&credential) =>
                    {
                        a.ask.insert(credential);
                    }
                    _ => {}
                }
                a.workspace = Some(workspace);
            }
            Request::ChromeProfileSignIn { name, .. } => {
                a.chrome = self.chrome_ids(std::slice::from_ref(&name), &p).await;
            }
            Request::DbTest { name } => {
                let stored = match scope.sees(&name) {
                    true => Some(name),
                    false => scope.stored_name(&name).ok(),
                };
                a.credentials.extend(stored.filter(|s| scope.sees(s)));
            }
            _ => return Err("that request grants nothing".into()),
        }
        Ok((a, v.nonce))
    }

    /// On the control plane, before it has `machine` boot run `run`: the
    /// run's sandbox there may hold what the run is given, once. Returns
    /// the parts of GitHub connections it gets, for `Request::RunStart`; an
    /// error is why the run cannot start.
    pub(super) async fn grant_offer(
        &self,
        machine: &str,
        run: &Run,
        s: &Schedule,
        def: Option<&dine_proto::agents::AgentDef>,
    ) -> anyhow::Result<Swap> {
        if let (Some(id), None) = (&s.target.agent_def, def) {
            anyhow::bail!("the custom agent {id} was deleted");
        }
        let who = self.run_principal(run, s).map_err(anyhow::Error::msg)?;
        let github = self.github_of_run(s, &who, true).await?;
        let r = async {
            let known = self.vault.list()?;
            let t = &s.target;
            let mut a = Allowance {
                person: who.email(),
                asked_by: format!("the run {} of {}", run.id, s.name),
                delegate: t.delegate,
                ..Allowance::default()
            };
            let mut chrome = t.browser_profiles.clone();
            // Just what `boot_def_here` or `boot_here` gives it there.
            let (named, lent) = match def {
                Some(def) => {
                    let l = crate::agentdef::launch(def, Some(&t.prompt))
                        .map_err(anyhow::Error::msg)?;
                    chrome.extend(def.browser_profiles.iter().cloned());
                    a.delegate = a.delegate.max(u8::from(!l.no_delegate));
                    let (mut c, lent) = self.def_credentials(def, l.credentials, &who, &known)?;
                    if let Some(m) = &l.model {
                        c.extend(self.model_credential(m, &c, &who)?);
                    }
                    (Some(c), lent)
                }
                None => self.run_credentials(s, &who, &known)?,
            };
            a.credentials = match named {
                Some(c) => {
                    let scope = self.scope_of(&who);
                    let given = github.apply(c).into_iter();
                    given.filter(|c| lent.is_some() || scope.sees(c)).collect()
                }
                None if t.bare.is_some() => github.add.iter().cloned().collect(),
                None => self.default_allowance(&who, t.harness.preset_id(), &github)?,
            };
            a.chrome = self.chrome_ids(&chrome, &who).await;
            let now = super::now_ms();
            self.ledger_edit(|l| {
                l.offers.insert(
                    run.id.clone(),
                    Offer {
                        machine: machine.to_owned(),
                        allowance: a,
                        until_ms: now + OFFER_MS,
                    },
                );
            })?;
            anyhow::Ok(())
        }
        .await;
        if let Err(e) = r {
            tracing::warn!("opening the grants of run {}: {e:#}", run.id);
        }
        Ok(github)
    }

    /// The credential an agent of `who` on `model` gets for its provider
    /// besides `chosen`, as `new_workspace` adds it.
    fn model_credential(
        &self,
        model: &str,
        chosen: &[String],
        who: &Principal,
    ) -> anyhow::Result<Option<String>> {
        let cat = crate::models::catalogue(self.machine_settings().pi_models.as_deref(), &[]);
        match crate::models::find(&cat, model) {
            Some(p) => crate::models::credential_for(p, model, chosen, &self.vault_of(who)?),
            None => Ok(None),
        }
    }

    /// What `proof` lets a sandbox of `machine` hold, and the nonce it uses.
    async fn allowance(
        &self,
        machine: &str,
        proof: &GrantProof,
    ) -> Result<(Allowance, Option<String>), String> {
        match proof {
            GrantProof::Signed { signature, request } => self
                .signed_allowance(machine, signature, request)
                .await
                .map(|(a, n)| (a, Some(n))),
            GrantProof::Run { run } => {
                let now = super::now_ms();
                self.ledger_edit(|l| l.take_offer(run, machine, now))
                    .map_err(|e| format!("{e:#}"))?
                    .map(|a| (a, None))
                    .ok_or_else(|| {
                        format!("the control plane started no run {run} on this machine")
                    })
            }
            GrantProof::Delegated { parent } => {
                let row = self
                    .ledger_edit(|l| l.row(machine, parent).cloned())
                    .map_err(|e| format!("{e:#}"))?
                    .filter(|r| r.delegate > 0)
                    .ok_or_else(|| format!("{parent} may not start agents"))?;
                let who = self.owner_principal(row.person.as_deref());
                // Nothing a sandbox starts holds more than it does.
                let mut credentials = self
                    .default_bound(&who, None)
                    .map_err(|e| format!("{e:#}"))?;
                credentials.retain(|c| row.credentials.contains(c));
                Ok((
                    Allowance {
                        credentials,
                        person: row.person.clone(),
                        asked_by: format!("{parent}, a sandbox there that may start agents"),
                        delegate: row.delegate - 1,
                        ..Allowance::default()
                    },
                    None,
                ))
            }
        }
    }

    /// On the control plane: `CpCredentials` from `machine`. Without
    /// names, every credential with no value. With them, the values of
    /// those the ledger holds for `workspace` there, after `proofs` opened
    /// what they prove; with no workspace, only what `proofs` prove, once.
    pub(super) async fn cp_credentials(
        &self,
        machine: &str,
        names: Option<Vec<String>>,
        workspace: Option<WorkspaceId>,
        proofs: Vec<GrantProof>,
        removed: bool,
        asking: Asking,
    ) -> anyhow::Result<Response> {
        let all = self.vault.list()?;
        let Some(names) = names else {
            let out: Vec<Credential> = all
                .into_iter()
                .map(|c| Credential {
                    value: String::new(),
                    oauth: c.oauth.map(super::control::without_secrets),
                    ..c
                })
                .collect();
            return held(&out);
        };
        // A proof that does not open is logged as refused and skipped, never
        // the whole answer: the worker drops every proof it sent once
        // answered, so a refused one is not sent again, and the sandbox
        // still gets what the ledger grants it already. Failing here instead
        // left the proof on the sandbox, sent at every start, and refused at
        // every start: the sandbox never started again. Skipping hands out
        // nothing a worker could not get by sending no proof at all.
        let now = super::now_ms();
        let mut opened = Vec::new();
        for proof in &proofs {
            match self.allowance(machine, proof).await {
                Ok(a) => opened.push(a),
                Err(why) => {
                    self.ledger_edit(|l| {
                        l.log(now, machine, workspace.as_ref(), "refused", &names, &why)
                    })?;
                    tracing::warn!("refused a grant {machine} asked for: {why}");
                }
            }
        }
        let (granted, asks): (Vec<String>, Vec<String>) = self.ledger_edit(|l| {
            opened.retain(|(a, nonce)| {
                let why = match (nonce, &workspace, &a.workspace) {
                    (Some(n), ..) if !l.use_nonce(n, now) => {
                        "that signed request was used already".to_owned()
                    }
                    (_, Some(w), Some(bound)) if w != bound => {
                        format!("that request was for {bound}")
                    }
                    _ => return true,
                };
                l.log(now, machine, workspace.as_ref(), "refused", &names, &why);
                tracing::warn!("refused a grant {machine} asked for: {why}");
                false
            });
            let mut asks = Vec::new();
            let out: Vec<String> = match &workspace {
                // A removed sandbox: every grant of it ends. A revoke of
                // its last credential narrows below, keeping its profiles.
                Some(w) if removed => {
                    l.close(machine, w, now);
                    Vec::new()
                }
                Some(w) => {
                    l.born_as(machine, w, asking.born.as_deref(), now);
                    for (a, _) in &opened {
                        l.open_asking(machine, w, &names, &asking.ask, a, now);
                    }
                    l.narrow(machine, w, &names, now);
                    l.narrow_asking(machine, w, &asking.ask, now);
                    l.born_as(machine, w, asking.born.as_deref(), now);
                    let row = l.row(machine, w).cloned().unwrap_or_default();
                    asks = row.ask.iter().cloned().collect();
                    names
                        .iter()
                        .filter(|n| row.credentials.contains(*n))
                        .cloned()
                        .collect()
                }
                // A one-off, such as a database login test: only what was proved.
                None => names
                    .iter()
                    .filter(|n| opened.iter().any(|(a, _)| a.credentials.contains(*n)))
                    .cloned()
                    .collect(),
            };
            let refused: Vec<String> = names.iter().filter(|n| !out.contains(n)).cloned().collect();
            if !refused.is_empty() {
                l.log_changed(
                    now,
                    machine,
                    workspace.as_ref(),
                    "refused",
                    &refused,
                    "not granted to that sandbox on that machine",
                );
            }
            if !out.is_empty() {
                l.log_changed(
                    now,
                    machine,
                    workspace.as_ref(),
                    "handed",
                    &out,
                    "values sent to the machine",
                );
            }
            (out, asks)
        })?;
        // A sandbox about to boot gets tokens that last. One that starts now
        // may be the first to hold a connection in a while. One its provider
        // refused is not asked for again: that takes reconnecting.
        if !granted.is_empty() {
            self.mint_clouds(Some(&granted)).await;
            if !opened.is_empty() {
                let renewable: Vec<String> = self
                    .vault
                    .list()?
                    .into_iter()
                    .filter(|c| granted.contains(&c.name))
                    .filter(|c| c.oauth.as_ref().is_some_and(|o| !o.refused))
                    .map(|c| c.name)
                    .collect();
                self.refresh_oauth(Some(&renewable)).await;
            }
        }
        let out: Vec<Credential> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| granted.contains(&c.name))
            // Never handed out, whatever the ledger says: it is done here.
            .filter(|c| !c.ask_only())
            .map(crate::vault::for_worker)
            .map(|c| Credential {
                oauth: c.oauth.map(super::control::without_secrets),
                ..c
            })
            .collect();
        let mut r = held(&out)?;
        if let Response::HeldCredentials { ask, .. } = &mut r {
            *ask = asks;
        }
        Ok(r)
    }

    /// On the control plane: each sandbox on another machine granted
    /// `credential`, as "sandbox on machine". None elsewhere: a worker's
    /// own are its own sandboxes.
    pub(super) fn ledger_holders(&self, credential: &str) -> anyhow::Result<Vec<String>> {
        if !self.is_control_plane() {
            return Ok(Vec::new());
        }
        let names: std::collections::HashMap<String, String> = self
            .other_machines()
            .into_iter()
            .map(|m| (m.id, m.name))
            .collect();
        Ok(self
            .ledger_edit(|l| l.holders(credential))?
            .into_iter()
            .map(|(m, w)| format!("{w} on {}", names.get(&m).unwrap_or(&m)))
            .collect())
    }

    /// Whether a sandbox of `machine` holds `credential` (`CpAwsSign`).
    pub(super) fn machine_holds(&self, machine: &str, credential: &str) -> anyhow::Result<bool> {
        self.ledger_edit(|l| l.machine_holds(machine, credential))
    }

    /// Whether sandbox `w` of `machine` holds Chrome profile `profile`.
    pub(super) fn holds_chrome(
        &self,
        machine: &str,
        w: &WorkspaceId,
        profile: &str,
    ) -> anyhow::Result<bool> {
        self.ledger_edit(|l| {
            l.row(machine, w)
                .is_some_and(|r| r.chrome.contains(profile))
        })
    }

    /// On a worker at start: reports its sandboxes' grants to the control
    /// plane, which takes them once, after the upgrade that brought the
    /// ledger, and ignores them after.
    pub(super) async fn grant_import(self: Arc<Self>) {
        if self.is_control_plane() {
            return;
        }
        let grants: Vec<ImportedGrant> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .map(|w| ImportedGrant {
                workspace: w.id.clone(),
                credentials: w.policy.credentials.clone(),
                chrome: w.chrome.iter().map(|c| c.profile.clone()).collect(),
            })
            .collect();
        for _ in 0..60 {
            match self
                .ask_cp(&Request::CpGrantImport {
                    grants: grants.clone(),
                })
                .await
            {
                Ok(_) => return,
                Err(_) => tokio::time::sleep(std::time::Duration::from_secs(60)).await,
            }
        }
    }

    /// On a worker: sandbox `w` is gone; the control plane drops its grants.
    /// Told again until it hears (`grants_close_loop`), so a removal while
    /// it is away never leaves a grant (one with approval included) behind.
    pub(super) async fn grants_close(&self, w: &WorkspaceId) {
        if self.is_control_plane() {
            return;
        }
        if let Err(e) = self.tell_grants_closed(w).await {
            tracing::info!("{w}: telling the control plane its grants end: {e:#}; trying again");
            self.edit_to_close(|l| {
                if !l.contains(w) {
                    l.push(w.clone());
                }
            });
        }
    }

    /// Whether the control plane took the end of `w`'s grants: an error of
    /// its own (it will never take it) counts as taken, so the list never
    /// keeps what can never go; only not reaching it is tried again.
    async fn tell_grants_closed(&self, w: &WorkspaceId) -> anyhow::Result<()> {
        let r = self
            .ask_cp(&Request::CpCredentials {
                names: Some(vec![]),
                workspace: Some(w.clone()),
                proofs: vec![],
                removed: true,
                ask: vec![],
                born: None,
            })
            .await?;
        if let Response::Error { message } = r {
            tracing::warn!("{w}: the control plane refused the end of its grants: {message}");
        }
        Ok(())
    }

    /// The removed sandboxes whose end the control plane has not heard yet,
    /// changed by `f` and kept (`TO_CLOSE`), across restarts too.
    fn edit_to_close(&self, f: impl FnOnce(&mut Vec<WorkspaceId>)) -> Vec<WorkspaceId> {
        let _one = self.ledger.lock().unwrap();
        let path = self.data_dir.join(TO_CLOSE);
        let mut l: Vec<WorkspaceId> = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                tracing::warn!("{} is unreadable ({e}); starting it again", path.display());
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        f(&mut l);
        let kept = match l.is_empty() {
            true => match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
            false => crate::fsutil::write_private(&path, &serde_json::to_vec(&l).expect("ids")),
        };
        if let Err(e) = kept {
            tracing::warn!("keeping the sandboxes whose grants end: {e}");
        }
        l
    }

    /// On a worker: tells the control plane again, every 30 s, of every
    /// removed sandbox it has not heard of yet.
    pub(super) async fn grants_close_loop(self: Arc<Self>) {
        if self.is_control_plane() {
            return;
        }
        loop {
            for w in self.edit_to_close(|_| {}) {
                if self.tell_grants_closed(&w).await.is_ok() {
                    self.edit_to_close(|l| l.retain(|x| x != &w));
                    tracing::info!("{w}: the control plane heard its grants end");
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    }
}

/// On a worker, the removed sandboxes whose end the control plane has not
/// heard yet, in the data directory.
const TO_CLOSE: &str = "grants-to-close.json";

/// What a worker says of a sandbox besides its credentials
/// (`Request::CpCredentials`): those granted with approval, and how it was made.
#[derive(Debug, Default)]
pub(crate) struct Asking {
    pub ask: Vec<String>,
    pub born: Option<String>,
}

fn held(out: &[Credential]) -> anyhow::Result<Response> {
    Ok(Response::HeldCredentials {
        credentials: Secret(serde_json::to_string(out)?),
        ask: Vec::new(),
    })
}
