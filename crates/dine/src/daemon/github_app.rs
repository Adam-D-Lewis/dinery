//! Connecting GitHub as the fleet's GitHub App (`crate::github_app`), on
//! the control plane: the owner makes the app once from dine's manifest,
//! installs it on accounts, and each installation is a connection whose
//! token the control plane mints from the app's key, before it expires,
//! through the same loop that refreshes every OAuth token.

use super::{Daemon, now};
use crate::authz::Principal;
use crate::github_app::{self as gh, App};
use crate::github_limit::{self, Limits, Part, Start, Swap};
use crate::oauth::Refresh;
use crate::vault::{Connection, Credential};
use dine_proto::github_access::{self, Access, Level, WORKFLOWS};
use dine_proto::{Request, Response};

/// A part of a connection that no sandbox has held for this long goes.
const PART_IDLE_SECS: u64 = 7 * 24 * 3600;

/// What a new sandbox asks for that decides its GitHub connections.
#[derive(Clone, Copy)]
pub(super) struct Asked<'a> {
    projects: &'a [dine_proto::ProjectSource],
    agent: &'a dine_proto::AgentSpec,
    /// None: its defaults.
    credentials: Option<&'a [String]>,
    tune: &'a dine_proto::StartTune,
    /// It starts on another machine, whose backend may hold credentials
    /// this one's cannot.
    elsewhere: bool,
    /// It is a schedule's run (`github_limit::Start::unattended`).
    unattended: bool,
}

impl<'a> Asked<'a> {
    /// The fields of a `Request::New`.
    pub(super) fn new(
        projects: &'a [dine_proto::ProjectSource],
        agent: &'a dine_proto::AgentSpec,
        credentials: Option<&'a [String]>,
        bare: bool,
        tune: &'a dine_proto::StartTune,
    ) -> Asked<'a> {
        Asked {
            projects,
            agent,
            // A bare sandbox gets what is chosen, and nothing else.
            credentials: credentials.or(bare.then_some(&[])),
            tune,
            elsewhere: false,
            unattended: false,
        }
    }

    /// The same, started on another machine.
    pub(super) fn elsewhere(self) -> Asked<'a> {
        Asked {
            elsewhere: true,
            ..self
        }
    }

    /// The same, by a schedule and not by someone who waits for it.
    fn unattended(self) -> Asked<'a> {
        Asked {
            unattended: true,
            ..self
        }
    }

    /// Whether it starts without GitHub when GitHub gives no token: only
    /// someone who asked for it and waits is told so instead.
    fn does_without(&self) -> bool {
        self.unattended || (self.credentials.is_none() && self.tune.github.is_none())
    }

    /// None for any other request.
    pub(super) fn of(r: &'a Request) -> Option<Asked<'a>> {
        match r {
            Request::New {
                projects,
                agent,
                credentials,
                bare,
                tune,
                ..
            } => Some(Asked::new(
                projects,
                agent,
                credentials.as_deref(),
                bare.is_some(),
                tune,
            )),
            _ => None,
        }
    }
}

impl Daemon {
    /// The fleet's app, if the owner made it.
    pub(super) fn github_app(&self) -> Option<App> {
        let s = self.db.as_ref()?.secret_get(gh::APP_SECRET).ok()??;
        serde_json::from_str(&s)
            .map_err(|e| tracing::error!("reading the GitHub App: {e}"))
            .ok()
    }

    /// `Request::GithubAppBegin`.
    pub(super) fn github_app_begin(
        &self,
        redirect_uri: &str,
        org: Option<&str>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if let Some(app) = self.github_app() {
            return Ok(Response::ConnectStart {
                url: gh::install_url(&app.slug),
            });
        }
        if self.db.is_none() {
            anyhow::bail!("the GitHub App is kept on the fleet's control plane");
        }
        if !dine_proto::connectors::valid_redirect_uri(redirect_uri) {
            anyhow::bail!(
                "the app's address must be https:// and end in {}",
                dine_proto::connectors::CALLBACK_PATH
            );
        }
        let org = org.map(str::trim).filter(|o| !o.is_empty());
        let state = self.connector.begin_manifest(p.clone(), now())?;
        let action = gh::create_action(org, &state)?;
        // GitHub App names are unique on GitHub: a random tail keeps two
        // fleets (or a second try) from colliding.
        let mut tail = [0u8; 3];
        getrandom::fill(&mut tail).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
        let name = format!("dine {}", data_encoding::HEXLOWER.encode(&tail));
        tracing::info!(org = org.unwrap_or("(personal)"), "github app begin");
        Ok(Response::GithubAppForm {
            action,
            manifest: gh::manifest(redirect_uri, &name),
        })
    }

    /// GitHub made the app from the manifest and sent `code`: keep the
    /// app, sealed, and send the browser on to install it.
    pub(super) async fn github_app_made(&self, code: &str) -> anyhow::Result<Response> {
        let app = gh::convert(&self.oauth_http, &gh::api(), code).await?;
        let db = self.db.as_ref().ok_or_else(|| {
            anyhow::anyhow!("the GitHub App is kept on the fleet's control plane")
        })?;
        db.secret_put(gh::APP_SECRET, &serde_json::to_string(&app)?)?;
        tracing::info!(slug = %app.slug, owner = %app.owner, "github app made");
        Ok(Response::ConnectStart {
            url: gh::install_url(&app.slug),
        })
    }

    /// `Request::GithubInstalled`: the connection for installation `id`.
    /// Installing again updates the connection it made before (never a
    /// copy `github_limits` made), which keeps the limits its owner set.
    pub(super) async fn github_installed(
        &self,
        id: u64,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let app = self
            .github_app()
            .ok_or_else(|| anyhow::anyhow!("there is no GitHub App yet; connect GitHub first"))?;
        let api = gh::api();
        let at = gh::installation(&self.oauth_http, &api, &app, id, now()).await?;
        let preset = crate::presets::CREDENTIALS
            .iter()
            .find(|c| c.name == "github")
            .expect("the github preset");
        let scope = self.scope_of(p);
        let prefix = scope.stored_name("").map_err(anyhow::Error::msg)?;
        let base = crate::connect::vault_name("github", &at.account, "app", &prefix);
        let c = Credential {
            name: base.clone(),
            env: preset.env.into(),
            hosts: preset.hosts.iter().map(|h| h.to_string()).collect(),
            headers: preset.headers.iter().map(|h| h.to_string()).collect(),
            grant_by_default: Some(false),
            oauth: Some(gh::installation_refresh(&api, &app.client_id, &app.pem, id)),
            connection: Some(Connection {
                provider: "github".into(),
                account: at.account.clone(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let name = self
            .github_store(|existing| {
                // The connection it lands on: its limits are the token's.
                let originals: Vec<Credential> = existing
                    .iter()
                    .filter(|e| !e.oauth.as_ref().is_some_and(|o| o.github_copy))
                    .cloned()
                    .collect();
                let mut new = crate::connect::place(&originals, c.clone(), &prefix);
                match existing.iter().find(|e| e.name == new.name) {
                    Some(was) if was.oauth.as_ref().is_some_and(|o| o.github_copy) => {
                        new.name = crate::connect::numbered(existing, &base);
                        Ok((new, None))
                    }
                    Some(was) => Ok((with_limits_of(new, was), Some(was.value.clone()))),
                    None => Ok((new, None)),
                }
            })
            .await?;
        tracing::info!(installation = id, account = %at.account, "connected {name}");
        self.github_parts_follow(&name).await?;
        self.github_connected(&name, &scope)
    }

    /// `Request::GithubLimits`: what connection `name`'s tokens may reach,
    /// changed in place or (`copy`) on a second connection beside it.
    pub(super) async fn github_limits(
        &self,
        name: &str,
        repositories: &[String],
        workflows: bool,
        access: &Access,
        copy: Option<String>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let was = self.visible_connection(name, p)?;
        let account = match (&was.oauth, &was.connection) {
            (Some(o), Some(conn)) if o.github_installation.is_some() => conn.account.clone(),
            _ => anyhow::bail!("{name} is not a connection of the fleet's GitHub App"),
        };
        let repositories =
            gh::repository_names(&account, repositories).map_err(anyhow::Error::msg)?;
        let permissions = match access {
            Access::Full => github_access::all(workflows),
            Access::Read if workflows => {
                anyhow::bail!("read-only tokens cannot change workflow files")
            }
            a => {
                let mut p = a
                    .of(&github_access::all(true))
                    .map_err(anyhow::Error::msg)?;
                if workflows {
                    p.insert(WORKFLOWS.to_owned(), Level::Write);
                }
                p
            }
        };
        let limits = Limits {
            repositories,
            permissions,
        };
        let label = match copy {
            None => None,
            Some(l) => {
                let l = l.trim().to_owned();
                if l.is_empty() || l.chars().count() > 80 || l.chars().any(char::is_control) {
                    anyhow::bail!("a connection's name is at most 80 characters on one line");
                }
                Some(l)
            }
        };
        // A copy is kept beside its source, under the same person's prefix.
        let prefix = match crate::scope::is_tagged(name) {
            true => &name[..11],
            false => "",
        };
        let base = crate::connect::vault_name("github", &account, "app", prefix);
        let name = self
            .github_store(|existing| {
                // Read again under the lock: it may have changed or gone.
                let stored = existing
                    .iter()
                    .find(|e| e.name == name)
                    .ok_or_else(|| anyhow::anyhow!("no connection named {name}"))?;
                let mut c = stored.clone();
                let o = c.oauth.as_mut().expect("a GitHub App connection");
                limits.put(o);
                // Changed by hand, a part is its owner's own from now on.
                o.github_part_of = None;
                match &label {
                    None => Ok((c, Some(stored.value.clone()))),
                    Some(l) => {
                        o.github_copy = true;
                        c.name = crate::connect::numbered(existing, &base);
                        c.connection.as_mut().expect("a connection").label = Some(l.clone());
                        c.grant_by_default = Some(false);
                        Ok((c, None))
                    }
                }
            })
            .await?;
        tracing::info!("set the limits of {name}'s GitHub tokens");
        self.github_parts_follow(&name).await?;
        self.github_connected(&name, &self.scope_of(p))
    }

    /// Mints a GitHub App connection's token with its limits and keeps it.
    /// `plan` says, from the stored credentials, which connection it is
    /// (with the limits it will have) and which token it held before. It is
    /// asked under the refresh lock, so no token minted meanwhile with other
    /// limits lands on it, and again just before the new token is kept,
    /// which must land the same way. The token held before is then revoked.
    /// Returns the name it is kept under.
    async fn github_store(
        &self,
        plan: impl Fn(&[Credential]) -> anyhow::Result<(Credential, Option<String>)>,
    ) -> anyhow::Result<String> {
        let one = self.oauth_refreshing.lock().await;
        let (c, _) = plan(&self.vault.list()?)?;
        let mut refresh = c.oauth.clone().expect("a GitHub App connection");
        let fresh = crate::oauth::refresh(&self.oauth_http, &refresh, now())
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        refresh.expires = fresh.expires;
        refresh.renewed = Some(now());
        refresh.error = None;
        refresh.refused = false;
        let token = fresh.access_token;
        let kept = {
            let _turn = self.connecting.lock().unwrap();
            plan(&self.vault.list()?).and_then(|(mut c, replaced)| {
                let o = c.oauth.as_mut().expect("a GitHub App connection");
                if Limits::of(o) != Limits::of(&refresh)
                    || o.github_installation != refresh.github_installation
                {
                    anyhow::bail!("the connection changed meanwhile; try again");
                }
                *o = Refresh {
                    github_copy: o.github_copy,
                    github_part_of: o.github_part_of.clone(),
                    ..refresh.clone()
                };
                c.value = token.clone();
                c.stored = Some(now());
                let name = c.name.clone();
                self.vault.add(c)?;
                Ok((name, replaced))
            })
        };
        drop(one);
        let (name, replaced) = match kept {
            Ok(k) => k,
            Err(e) => {
                // Never kept: it reaches nothing from now on.
                let _ = gh::revoke(&self.oauth_http, &token).await;
                return Err(e);
            }
        };
        self.oauth_wake.notify_one();
        if let Some(old) = replaced.filter(|t| !t.is_empty() && *t != token)
            && let Err(e) = gh::revoke(&self.oauth_http, &old).await
        {
            tracing::warn!("revoking {name}'s token minted before its new limits: {e:#}");
        }
        Ok(name)
    }

    /// After connection `source` changed (its limits, or its app was
    /// installed again): its parts reach no more than it does, and are
    /// minted with its key. Their new limits are kept before a token is
    /// asked for, so GitHub not answering leaves none wider.
    async fn github_parts_follow(&self, source: &str) -> anyhow::Result<()> {
        let (mut due, mut old) = (Vec::new(), Vec::new());
        {
            let _one = self.oauth_refreshing.lock().await;
            let _turn = self.connecting.lock().unwrap();
            let vault = self.vault.list()?;
            let Some(from) = vault.iter().find(|c| c.name == source) else {
                return Ok(());
            };
            let most = github_limit::limits(from);
            let key = from.oauth.clone().unwrap_or_default();
            for part in github_limit::parts_of(&vault, source) {
                let was = github_limit::limits(part);
                let mut c = part.clone();
                // Its token reaches more than it may now: not kept, even
                // when GitHub neither revokes it nor gives another.
                c.value = gh::NO_TOKEN.into();
                let o = c.oauth.as_mut().expect("a GitHub App connection");
                match was.within(&most) {
                    Some(l) if l.same(&was) && github_limit::same_key(o, &key) && !o.refused => {
                        continue;
                    }
                    None if o.refused && part.value == gh::NO_TOKEN => continue,
                    Some(l) => {
                        *o = part_refresh(&key, &l, source);
                        o.expires = 0;
                        due.push(c.name.clone());
                    }
                    None => {
                        o.expires = 0;
                        o.refused = true;
                        o.error = github_limit::outgrown(&vault, part);
                    }
                }
                old.push(part.clone());
                self.vault.add(c)?;
            }
        }
        for c in &old {
            self.revoke_connection(c).await?;
        }
        if !due.is_empty() {
            self.refresh_oauth(Some(&due)).await;
        }
        self.oauth_wake.notify_one();
        Ok(())
    }

    /// Part `c` reaches more than its connection allows now (`why`): it
    /// keeps no token from here on, and the one it held is revoked. Called
    /// with the refresh lock held, as `refresh_oauth` does.
    pub(super) async fn github_part_outgrown(
        &self,
        c: &Credential,
        why: &str,
    ) -> anyhow::Result<()> {
        {
            let _turn = self.connecting.lock().unwrap();
            let Some(mut now) = self.vault.list()?.into_iter().find(|s| s.name == c.name) else {
                return Ok(());
            };
            // Given up before: nothing to do, and nothing to wake for.
            if now.value == gh::NO_TOKEN && now.oauth.as_ref().is_some_and(|o| o.refused) {
                return Ok(());
            }
            now.value = gh::NO_TOKEN.into();
            if let Some(o) = now.oauth.as_mut() {
                o.expires = 0;
                o.refused = true;
                o.error = Some(why.to_owned());
            }
            self.vault.add(now)?;
        }
        self.oauth_wake.notify_one();
        self.revoke_connection(c).await
    }

    /// What a new sandbox that `p` asks for gets in place of GitHub
    /// connections that reach more than its repositories
    /// (`github_limit::plan`), made here, where the vault is.
    pub(super) async fn github_of_new(&self, a: Asked<'_>, p: &Principal) -> anyhow::Result<Swap> {
        let plan = self.github_plan(&self.vault.list()?, a, p)?;
        let mut out = Swap {
            add: plan.whole,
            drop: plan.drop,
            notes: plan.notes,
        };
        for part in &plan.parts {
            match self.github_part(part).await {
                Ok(name) => out.add.push(name),
                Err(e) if a.does_without() => out.notes.push(format!(
                    "Started without {}: {e:#}.",
                    crate::scope::untagged(&part.from)
                )),
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// The same on any machine: on a worker, asked of the control plane,
    /// which works it out from what the asker signed.
    pub(super) async fn github_for_new(
        &self,
        known: &[Credential],
        a: Asked<'_>,
        p: &Principal,
    ) -> anyhow::Result<Swap> {
        if self.is_control_plane() {
            return self.github_of_new(a, p).await;
        }
        let Some(proof) = super::grants::current_proof() else {
            // It gets no credential at all (`new_workspace`).
            anyhow::ensure!(a.tune.github.is_none(), super::grants::NEEDS_DEVICE);
            return Ok(Swap::default());
        };
        // What is wrong with the request, and whether there is anything to
        // ask, this machine can tell from the names.
        let plan = self.github_plan(known, a, p)?;
        if plan.is_nothing() {
            return Ok(Swap {
                notes: plan.notes,
                ..Default::default()
            });
        }
        let got = match self.ask_cp(&Request::CpGithubParts { proof }).await {
            Ok(Response::GithubParts {
                add,
                mut drop,
                notes,
            }) => {
                // And what this machine can tell it does not get.
                drop.extend(plan.drop);
                return Ok(Swap { add, drop, notes });
            }
            Ok(Response::Error { message }) => anyhow::anyhow!(message),
            Ok(other) => anyhow::anyhow!("unexpected reply {other:?}"),
            Err(e) => e,
        };
        if !a.does_without() {
            return Err(got.context("limiting the agent's GitHub access"));
        }
        Ok(Swap {
            add: Vec::new(),
            drop: plan.drop,
            notes: vec![format!("Started without GitHub: {got:#}.")],
        })
    }

    /// The same for a run of schedule `s` by `who`, here or `elsewhere`.
    /// Nothing when it starts a custom agent, which gets what that names.
    pub(super) async fn github_of_run(
        &self,
        s: &dine_proto::schedule::Schedule,
        who: &Principal,
        elsewhere: bool,
    ) -> anyhow::Result<Swap> {
        let t = &s.target;
        if t.agent_def.is_some() {
            return Ok(Swap::default());
        }
        let (credentials, lent) = self.run_credentials(s, who, &self.vault.list()?)?;
        // Lent ones are their owner's, and so are the parts of them.
        let lender = lent.filter(|_| credentials.is_some()).map(|l| {
            let owner = l.owner.filter(|o| o != dine_proto::notify::OWNER);
            self.owner_principal(owner.as_deref())
        });
        let projects: Vec<dine_proto::ProjectSource> = t
            .repos
            .iter()
            .map(|url| dine_proto::ProjectSource::Git {
                url: url.clone(),
                branch: None,
            })
            .collect();
        let agent = dine_proto::AgentSpec {
            harness: t.harness.clone(),
            prompt: None,
        };
        let tune = dine_proto::StartTune {
            github: t.github.clone(),
            ..Default::default()
        };
        let bare = t.bare.is_some();
        let asked = Asked::new(&projects, &agent, credentials.as_deref(), bare, &tune).unattended();
        let asked = match elsewhere {
            true => asked.elsewhere(),
            false => asked,
        };
        self.github_of_new(asked, lender.as_ref().unwrap_or(who))
            .await
    }

    /// What `github_limit::plan` says of `a`.
    fn github_plan(
        &self,
        known: &[Credential],
        a: Asked,
        p: &Principal,
    ) -> anyhow::Result<github_limit::Plan> {
        let scope = self.scope_of(p);
        let mine: Vec<Credential> = known
            .iter()
            .filter(|c| scope.sees(&c.name))
            .cloned()
            .collect();
        let picked = match a.credentials {
            Some(c) => c.to_vec(),
            None => {
                let sign_ins = a
                    .agent
                    .harness
                    .preset_id()
                    .and_then(crate::presets::find)
                    .map(crate::presets::sign_ins)
                    .unwrap_or_default();
                match a.elsewhere {
                    true => crate::policy::default_credentials(&mine, &sign_ins),
                    false => self
                        .backend_at(a.tune.place)?
                        .default_credentials(&mine, &sign_ins),
                }
                .granted
            }
        };
        github_limit::plan(
            &mine,
            Start {
                projects: a.projects,
                resume: a.tune.resume.as_ref(),
                picked: &picked,
                named: a.credentials.is_some(),
                unattended: a.unattended,
                ask: a.tune.github.as_ref(),
            },
        )
        .map_err(anyhow::Error::msg)
    }

    /// The vault name of the connection `part` describes, made if there is
    /// none, with a token that lasts.
    async fn github_part(&self, part: &Part) -> anyhow::Result<String> {
        anyhow::ensure!(
            part.limits.repositories.len() <= github_access::MAX_REPOS,
            "GitHub limits a token to at most {} repositories",
            github_access::MAX_REPOS
        );
        let made = |list: &[Credential]| {
            list.iter()
                .find(|c| {
                    github_limit::part_of(c) == Some(&part.from)
                        && github_limit::limits(c).same(&part.limits)
                })
                .cloned()
        };
        // One made before, which its connection still allows.
        let usable = |list: &[Credential]| {
            let c = made(list)?;
            let refused = c.oauth.as_ref()?.refused;
            (!refused && github_limit::outgrown(list, &c).is_none()).then_some(c)
        };
        let lasts = |c: &Credential| c.oauth.as_ref().is_some_and(|o| !o.due(now()));
        // Ready: it waits for no other being made.
        if let Some(c) = usable(&self.vault.list()?).filter(|c| lasts(c)) {
            return Ok(c.name);
        }
        // One at a time: two agents starting on a repository share one.
        let _one = self.github_parting.lock().await;
        let stored = self.vault.list()?;
        let from = stored
            .iter()
            .find(|c| c.name == part.from)
            .ok_or_else(|| anyhow::anyhow!("no connection named {}", part.from))?;
        if let Some(c) = usable(&stored) {
            // One no sandbox held is not renewed until it is needed.
            if !lasts(&c) {
                self.refresh_oauth(Some(std::slice::from_ref(&c.name)))
                    .await;
                let c = made(&self.vault.list()?);
                if !c.as_ref().is_some_and(lasts) {
                    let why = c.and_then(|c| c.oauth?.error);
                    anyhow::bail!(why.unwrap_or_else(|| "GitHub gave no token".into()));
                }
            }
            return Ok(c.name);
        }
        let name = self
            .github_store(|existing| {
                // Read again under the lock: it may have changed or gone.
                let from = existing
                    .iter()
                    .find(|c| c.name == part.from)
                    .ok_or_else(|| anyhow::anyhow!("no connection named {}", part.from))?;
                anyhow::ensure!(
                    part.limits
                        .within(&github_limit::limits(from))
                        .is_some_and(|l| l.same(&part.limits)),
                    "the limits of {} changed meanwhile; try again",
                    crate::scope::untagged(&part.from)
                );
                let was = made(existing);
                let name = match &was {
                    Some(c) => c.name.clone(),
                    None => part_name(existing, from, &part.limits),
                };
                let key = from.oauth.clone().unwrap_or_default();
                let c = Credential {
                    name,
                    oauth: Some(part_refresh(&key, &part.limits, &part.from)),
                    connection: from.connection.clone().map(|k| Connection {
                        label: was
                            .as_ref()
                            .and_then(|c| c.connection.as_ref()?.label.clone()),
                        ..k
                    }),
                    grant_by_default: Some(false),
                    label: None,
                    tags: was.as_ref().map(|c| c.tags.clone()).unwrap_or_default(),
                    ..from.clone()
                };
                Ok((c, was.map(|c| c.value)))
            })
            .await?;
        tracing::info!(
            "{name}: the part of {} that reaches {}",
            part.from,
            part.limits.describe_repos(github_limit::account(from))
        );
        Ok(name)
    }

    /// On the control plane: the parts of connections no sandbox holds,
    /// here or on a worker, and no schedule or custom agent names. Their
    /// tokens are not renewed; one idle for long is removed.
    pub(super) fn github_idle_parts(&self) -> Vec<String> {
        // Taken before the vault is read, so none removed here is one just
        // renewed for a new agent.
        let turn = self.github_parting.try_lock();
        let vault = self.vault.list().unwrap_or_default();
        let parts: Vec<&Credential> = vault
            .iter()
            .filter(|c| github_limit::part_of(c).is_some())
            .collect();
        if parts.is_empty() {
            return Vec::new();
        }
        let mut used: std::collections::BTreeSet<String> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .flat_map(|w| w.policy.credentials.iter().cloned())
            .collect();
        {
            let g = self.schedules.lock().unwrap();
            used.extend(
                g.schedules
                    .iter()
                    .filter(|s| !s.deleted)
                    .filter_map(|s| s.target.credentials.clone())
                    .flatten(),
            );
            used.extend(g.agents.iter().flat_map(|d| d.credentials.iter().cloned()));
        }
        let mut idle = Vec::new();
        for c in parts {
            // Not known who holds it: it is held.
            if used.contains(&c.name)
                || kept_by_hand(c)
                || self.ledger_holders(&c.name).map_or(true, |h| !h.is_empty())
            {
                continue;
            }
            let last = c.oauth.as_ref().and_then(|o| o.renewed).unwrap_or(0);
            if turn.is_ok() && last + PART_IDLE_SECS <= now() {
                match self.vault.remove(&c.name) {
                    Ok(()) => tracing::info!("removed {}: no agent used it for a week", c.name),
                    Err(e) => tracing::warn!("removing {}: {e}", c.name),
                }
            }
            idle.push(c.name.clone());
        }
        idle
    }

    fn github_connected(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
    ) -> anyhow::Result<Response> {
        let c = self.vault.list()?.into_iter().find(|c| c.name == name);
        let info = c
            .map(|c| self.cred_info(c, scope))
            .ok_or_else(|| anyhow::anyhow!("the connection was not stored"))?;
        Ok(Response::Connected {
            credential: Box::new(info),
        })
    }
}

/// Whether its owner did something with part `c`: turned it on for new
/// agents, named or tagged it. It is not dine's to remove then.
fn kept_by_hand(c: &Credential) -> bool {
    c.granted_by_default()
        || c.label.is_some()
        || !c.tags.is_empty()
        || c.connection.as_ref().is_some_and(|k| k.label.is_some())
}

/// The refresh credential of a part of connection `source`, whose own is
/// `key`, limited to `limits`.
fn part_refresh(key: &Refresh, limits: &Limits, source: &str) -> Refresh {
    let mut r = Refresh {
        error: None,
        refused: false,
        github_copy: true,
        github_part_of: Some(source.to_owned()),
        ..key.clone()
    };
    limits.put(&mut r);
    r
}

/// A free vault name for the part of `from` limited to `limits`:
/// "github-acme-web-full".
fn part_name(existing: &[Credential], from: &Credential, limits: &Limits) -> String {
    let account = github_limit::account(from);
    let about = match limits.repositories.as_slice() {
        [] => format!("{account}-all"),
        [one] => format!("{account}-{one}"),
        [one, rest @ ..] => format!("{account}-{one}-{}-more", rest.len()),
    };
    let what = github_access::describe(&limits.permissions);
    let word = match what.as_str() {
        "Read-only" => "read",
        w if w.starts_with("Full") => "full",
        _ => "custom",
    };
    let prefix = match crate::scope::is_tagged(&from.name) {
        true => &from.name[..11],
        false => "",
    };
    let base = crate::connect::vault_name("github", &about, word, prefix);
    match existing.iter().any(|c| c.name == base) {
        true => crate::connect::numbered(existing, &base),
        false => base,
    }
}

/// `new`, landing on connection `was`, with `was`'s token limits.
fn with_limits_of(mut new: Credential, was: &Credential) -> Credential {
    if let (Some(n), Some(w)) = (new.oauth.as_mut(), was.oauth.as_ref()) {
        Limits::of(w).put(n);
    }
    new
}
