//! Chrome profiles: each person's own, kept on the control plane with its
//! sign-ins sealed in the database (`crate::chrome_profile` reads and
//! checks them), and a record of every sandbox that used one.
//!
//! A sandbox given a profile gets it at every boot, before its Chrome
//! starts: the machine it runs on asks the control plane for the archive
//! (`CpChromeProfileGet`) and pipes it into the guest, where `tar` unpacks
//! it into Chrome's own directory. It never touches the machine's disk.
//! When the sandbox stops or is removed, Chrome is closed (so it writes its
//! cookies out), the same files are piped back out of the guest, and the
//! control plane keeps them unless the profile is read-only
//! (`CpChromeProfilePut`).
//!
//! An agent's sandbox never gets the profile's cookies, nor its local
//! storage: the machine holds the cookies in memory (`HeldProfile`), and
//! the sandbox's Chrome reaches the profile's sites through dine's cookie
//! proxy (`crate::cookie_proxy`), which adds them to each request and keeps
//! what each site sets. Chrome's own database starts empty and holds only
//! cookies of other sites and ones a page's script set. At the stop, the
//! held cookies and those are kept together. Only a sign-in sandbox, where
//! the person signs in themselves and no agent runs, holds cookies.

use super::Daemon;
use crate::authz::Principal;
use crate::chrome_profile::{Archive, GUEST_PATHS};
use crate::model::{ChromeUse, SignIn, Workspace};
use crate::sandbox::{As, Backend};
use data_encoding::BASE64;
use dine_proto::browser::{ChromeProfile, ProfileUse, check_name};
use dine_proto::control::Secret;
use dine_proto::profile::Role;
use dine_proto::{AgentSpec, Harness, Network, Request, Response, SandboxState, WorkspaceId};
use std::sync::Arc;

/// One Chrome profile of a running sandbox as the machine holds it: the
/// archive it was given and its cookies, behind the cookie proxy.
pub(super) struct HeldProfile {
    stored: Archive,
    pub proxy: Arc<crate::cookie_proxy::CookieProxy>,
}

/// The file the cookie proxy's key is kept in, in the data directory.
const PROXY_KEY: &str = "chrome-proxy-key";

/// The sandbox's Chrome profile directory, in the guest.
pub(super) const CHROME_DIR: &str = "/home/dine/.config/dine-chrome";

/// Where the sandbox's Chrome for its `n`th Chrome profile (from 0) runs:
/// the first as a sandbox with one Chrome has it, each next one in a
/// directory and on a DevTools port of its own.
pub(super) struct Slot {
    pub dir: String,
    pub port: u16,
    /// Its `dine-guest session` name.
    pub session: String,
}

impl Slot {
    pub fn of(n: usize) -> Slot {
        let port = crate::base::CHROME_PORT + n as u16;
        match n {
            0 => Slot {
                dir: CHROME_DIR.into(),
                port,
                session: "chrome".into(),
            },
            _ => Slot {
                dir: format!("{CHROME_DIR}-{}", n + 1),
                port,
                session: format!("chrome-{}", n + 1),
            },
        }
    }

    /// One slot per profile, or the one Chrome a sandbox without any runs.
    pub fn all(w: &Workspace) -> impl Iterator<Item = Slot> {
        (0..w.chrome.len().max(1)).map(Slot::of)
    }
}

/// Replaces the guest's profile directory `$1` with the tar on stdin.
const UNPACK: &str = r#"rm -rf -- "$1" && mkdir -p -- "$1" && tar -x -f - -C "$1""#;

/// Closes Chrome cleanly through DevTools (`Browser.close`) on port
/// `argv[1]`: only a clean close writes the cookies Chrome holds in memory
/// to disk. A signal (SIGTERM) loses them. Node is in the base image.
const CLOSE_CHROME: &str = r#"const port = process.argv[1];
fetch(`http://127.0.0.1:${port}/json/version`)
  .then((r) => r.json())
  .then((v) => {
    const ws = new WebSocket(v.webSocketDebuggerUrl);
    ws.onopen = () => ws.send(JSON.stringify({ id: 1, method: "Browser.close" }));
    ws.onclose = () => process.exit(0);
    ws.onerror = () => process.exit(1);
  })
  .catch(() => process.exit(1));
setTimeout(() => process.exit(1), 10000);"#;

/// Closes the Chrome on profile directory `$1` (DevTools on port `$2`):
/// cleanly with `$3` (CLOSE_CHROME), then by signal for whatever is left,
/// waiting at most 10 s each so it writes its cookies out. Then prints that
/// profile's session files as a tar in base64, or nothing when it has none.
fn pack_script() -> String {
    let paths: Vec<String> = GUEST_PATHS.iter().map(|p| format!("'{p}'")).collect();
    format!(
        r#"p="--user-data-dir=$1( |\$)"
gone() {{ ! pgrep -f -- "$p" >/dev/null 2>&1; }}
wait_gone() {{ i=0; while ! gone && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done; }}
if ! gone; then
  node -e "$3" "$2" >/dev/null 2>&1 && wait_gone
  gone || {{ pkill -TERM -f -- "$p" 2>/dev/null; wait_gone; }}
fi
cd -- "$1" 2>/dev/null && [ -f Default/Cookies ] || exit 0
tar -c -f - --ignore-failed-read {} 2>/dev/null | base64 -w0"#,
        paths.join(" ")
    )
}

/// Whether `p` may see a profile made by `owner` (`None`: made at the
/// machine or from a device). As with credentials (`crate::scope`), the
/// owner at the machine and the fleet's devices see every profile; a
/// signed-in person sees their own, and one with the owner role also those
/// made at the machine or from a device.
fn sees(p: &Principal, owner: Option<&str>) -> bool {
    match p {
        Principal::User { email, role } => {
            owner == Some(email.as_str()) || (*role == Role::Owner && owner.is_none())
        }
        _ => true,
    }
}

/// The profile named `name` among `seen`: `p`'s own first.
fn named(seen: Vec<ChromeProfile>, p: &Principal, name: &str) -> Option<ChromeProfile> {
    let me = p.email();
    let (mine, others): (Vec<_>, Vec<_>) = seen
        .into_iter()
        .filter(|c| c.name == name)
        .partition(|c| c.owner == me);
    mine.into_iter().chain(others).next()
}

/// Adds the sandbox's Chrome profiles to its `dine-connectors` skill
/// (`skills`, as `crate::connect::agent_skills` made them): which Chrome is
/// signed in as which profile, and how to drive each. Makes the skill when
/// the sandbox was given nothing else.
pub(super) fn add_browser_section(skills: &mut Vec<(String, String)>, chrome: &[ChromeUse]) {
    if chrome.is_empty() {
        return;
    }
    let mut section = String::from(
        "\n## Chrome profiles\n\nEach Chrome below runs in this sandbox signed in as the owner on that profile's sites, with its own DevTools endpoint. Use the one whose sign-ins the task needs, and its existing browser context (a new incognito context has none of the cookies).\n\n",
    );
    for (n, c) in chrome.iter().enumerate() {
        let slot = Slot::of(n);
        let how = match n {
            0 => "the `playwright` MCP tools (`browser_navigate`, `browser_snapshot`, `browser_click`) drive this one".to_owned(),
            _ => format!("drive it from a script with `chromium.connectOverCDP(\"http://127.0.0.1:{}\")`, as below", slot.port),
        };
        section.push_str(&format!(
            "- **{}**: http://127.0.0.1:{}; {how}.\n",
            c.name, slot.port
        ));
    }
    if let Some(c) = chrome.get(1) {
        let port = Slot::of(1).port;
        section.push_str(&format!(
            "\nPlaywright comes with the Playwright MCP server in this sandbox. For example, to open a page in {}'s Chrome:\n\n```sh\nNODE_PATH=$(npm root -g)/@playwright/mcp/node_modules node -e '\nconst {{ chromium }} = require(\"playwright\");\n(async () => {{\n  const browser = await chromium.connectOverCDP(\"http://127.0.0.1:{port}\");\n  const page = await browser.contexts()[0].newPage();\n  await page.goto(\"https://example.com\");\n  console.log(await page.title());\n  process.exit(0); // leaves that Chrome running\n}})();'\n```\n",
            c.name
        ));
    }
    match skills.iter_mut().find(|(n, _)| n == "dine-connectors") {
        Some((_, body)) => body.push_str(&section),
        None => {
            let names: Vec<&str> = chrome.iter().map(|c| c.name.as_str()).collect();
            skills.insert(
                0,
                (
                    "dine-connectors".into(),
                    format!(
                        "---\nname: dine-connectors\ndescription: The accounts and services the owner gave this sandbox: Chrome signed in as {}. Read it before any task that needs the owner's data, accounts or services.\n---\n\n# What this sandbox was given\n{section}",
                        names.join(", ")
                    ),
                ),
            );
        }
    }
}

fn not_mine(name: &str) -> anyhow::Error {
    anyhow::anyhow!("you have no Chrome profile named {name}")
}

impl Daemon {
    fn chrome_db(&self) -> anyhow::Result<&crate::state::Db> {
        self.db
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Chrome profiles are kept on the control plane"))
    }

    /// `owner`'s profile named `name`.
    fn chrome_find(
        &self,
        owner: Option<&str>,
        name: &str,
    ) -> anyhow::Result<Option<ChromeProfile>> {
        Ok(self
            .chrome_db()?
            .chrome_profiles()?
            .into_iter()
            .map(|(id, c)| ChromeProfile { id, ..c })
            .find(|c| c.owner.as_deref() == owner && c.name == name))
    }

    fn chrome_by_id(&self, id: &str) -> anyhow::Result<Option<ChromeProfile>> {
        Ok(self
            .chrome_db()?
            .chrome_profiles()?
            .into_iter()
            .find(|(i, _)| i == id)
            .map(|(id, c)| ChromeProfile { id, ..c }))
    }

    /// The profiles `p` may see, by name.
    fn chrome_seen(&self, p: &Principal) -> anyhow::Result<Vec<ChromeProfile>> {
        let mut profiles: Vec<ChromeProfile> = self
            .chrome_db()?
            .chrome_profiles()?
            .into_iter()
            .map(|(id, c)| ChromeProfile { id, ..c })
            .filter(|c| sees(p, c.owner.as_deref()))
            .collect();
        profiles.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(profiles)
    }

    /// `p`'s profile `name`: their own first, else one they may see.
    fn chrome_named(&self, p: &Principal, name: &str) -> anyhow::Result<ChromeProfile> {
        named(self.chrome_seen(p)?, p, name).ok_or_else(|| not_mine(name))
    }

    pub(super) fn chrome_list(&self, p: &Principal) -> anyhow::Result<Response> {
        let db = self.chrome_db()?;
        let profiles = self.chrome_seen(p)?;
        let mut uses = Vec::new();
        for c in &profiles {
            uses.extend(db.chrome_uses(&c.id)?);
        }
        uses.sort_by_key(|u| std::cmp::Reverse(u.started_ms));
        Ok(Response::ChromeProfiles { profiles, uses })
    }

    /// Keeps `archive` as profile `meta`, with what it now holds.
    fn chrome_write(
        &self,
        mut meta: ChromeProfile,
        archive: &Archive,
    ) -> anyhow::Result<ChromeProfile> {
        let s = archive.summary()?;
        meta.sites = s.sites;
        meta.cookies = s.cookies;
        meta.locked_cookies = s.locked_cookies;
        meta.size = archive.size();
        meta.updated_ms = super::now_ms();
        self.chrome_db()?
            .chrome_profile_put(&meta.id, &meta, Some(&archive.to_tar()))?;
        Ok(meta)
    }

    /// A new profile `name` of `owner`, holding `archive`.
    pub(super) fn chrome_create(
        &self,
        owner: Option<String>,
        name: &str,
        archive: &Archive,
    ) -> anyhow::Result<ChromeProfile> {
        check_name(name).map_err(anyhow::Error::msg)?;
        if self.chrome_find(owner.as_deref(), name)?.is_some() {
            anyhow::bail!("you already have a Chrome profile named {name}");
        }
        let now = super::now_ms();
        let meta = ChromeProfile {
            id: crate::model::random_uuid(),
            name: name.to_owned(),
            owner,
            read_only: false,
            sites: vec![],
            cookies: 0,
            locked_cookies: 0,
            size: 0,
            created_ms: now,
            updated_ms: now,
        };
        self.chrome_write(meta, archive)
    }

    pub(super) fn chrome_import(
        &self,
        p: &Principal,
        name: &str,
        archive: &str,
    ) -> anyhow::Result<Response> {
        let archive = decode(archive)?;
        let profile = self.chrome_create(p.email(), name, &archive)?;
        Ok(Response::ChromeProfileSaved { profile })
    }

    pub(super) fn chrome_set(
        &self,
        p: &Principal,
        name: &str,
        rename: Option<String>,
        read_only: Option<bool>,
    ) -> anyhow::Result<Response> {
        let mut meta = self.chrome_named(p, name)?;
        if let Some(new) = rename.filter(|n| n != name) {
            check_name(&new).map_err(anyhow::Error::msg)?;
            if self.chrome_find(meta.owner.as_deref(), &new)?.is_some() {
                anyhow::bail!("you already have a Chrome profile named {new}");
            }
            meta.name = new;
        }
        if let Some(r) = read_only {
            meta.read_only = r;
        }
        self.chrome_db()?
            .chrome_profile_put(&meta.id, &meta, None)?;
        Ok(Response::Ok)
    }

    pub(super) fn chrome_remove(&self, p: &Principal, name: &str) -> anyhow::Result<Response> {
        let meta = self.chrome_named(p, name)?;
        self.chrome_db()?.chrome_profile_remove(&meta.id)?;
        Ok(Response::Ok)
    }

    /// `p`'s profiles `names`, for a new sandbox: asked of the control
    /// plane with `p`'s rights, so nobody gets another person's.
    pub(super) async fn chrome_choose_all(
        &self,
        names: &[String],
        p: &Principal,
    ) -> anyhow::Result<Vec<ChromeUse>> {
        if names.is_empty() {
            return Ok(vec![]);
        }
        let profiles = self.chrome_mine(p).await?;
        let mut out: Vec<ChromeUse> = Vec::new();
        for name in names {
            if out.iter().any(|c| &c.name == name) {
                anyhow::bail!("the Chrome profile {name} is chosen twice");
            }
            let c = named(profiles.clone(), p, name).ok_or_else(|| not_mine(name))?;
            out.push(ChromeUse {
                profile: c.id,
                name: c.name,
                owner: c.owner,
                sites: c.sites,
            });
        }
        Ok(out)
    }

    /// `p`'s profile `name`, for a sign-in.
    async fn chrome_choose(&self, name: &str, p: &Principal) -> anyhow::Result<ChromeUse> {
        let mut c = self.chrome_choose_all(&[name.to_owned()], p).await?;
        Ok(c.remove(0))
    }

    /// `p`'s own profiles, asked of the control plane with `p`'s rights.
    async fn chrome_mine(&self, p: &Principal) -> anyhow::Result<Vec<ChromeProfile>> {
        let r = match self.is_control_plane() {
            true => self.chrome_list(p)?,
            false => self.to_control_plane(Request::ChromeProfileList, p).await?,
        };
        let profiles = match r {
            Response::ChromeProfiles { profiles, .. } => profiles,
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected answer {other:?}"),
        };
        Ok(profiles)
    }

    // On the control plane, for the machine running the sandbox.

    /// Profile `id` of `owner` with its archive, recording that a sandbox
    /// starts with it; `None` when it was removed.
    fn chrome_hold(
        &self,
        id: &str,
        owner: Option<String>,
        workspace: WorkspaceId,
        agent: String,
        started_by: Option<String>,
        machine: String,
    ) -> anyhow::Result<Option<(ChromeProfile, Vec<u8>)>> {
        let db = self.chrome_db()?;
        let Some(meta) = self.chrome_by_id(id)?.filter(|m| m.owner == owner) else {
            return Ok(None);
        };
        let Some(archive) = db.chrome_profile_archive(id)? else {
            return Ok(None);
        };
        let now = super::now_ms();
        // A use the sandbox never handed back (its VM went down) ends here.
        db.chrome_use_end(id, &workspace.to_string(), now, false)?;
        db.chrome_use_start(
            id,
            &ProfileUse {
                profile: id.to_owned(),
                workspace,
                machine,
                agent,
                started_by,
                started_ms: now,
                ended_ms: None,
                saved: false,
            },
        )?;
        Ok(Some((meta, archive)))
    }

    /// Takes back profile `id` as `workspace` left it: kept unless the
    /// profile is read-only or gone. Ends the use either way.
    /// `force`: the person's own sign-in, kept even when read-only.
    /// Returns what the profile now is, when it was kept.
    fn chrome_take_back(
        &self,
        id: &str,
        workspace: &WorkspaceId,
        archive: Option<Archive>,
        force: bool,
    ) -> anyhow::Result<Option<ChromeProfile>> {
        let saved = match (self.chrome_by_id(id)?, archive) {
            (Some(meta), Some(a)) if force || !meta.read_only => Some(self.chrome_write(meta, &a)?),
            _ => None,
        };
        self.chrome_db()?.chrome_use_end(
            id,
            &workspace.to_string(),
            super::now_ms(),
            saved.is_some(),
        )?;
        Ok(saved)
    }

    /// The name of the machine `p` is, as uses of a profile record it.
    fn machine_name_of(&self, p: &Principal) -> String {
        match p {
            Principal::Machine(k) => self
                .other_machines()
                .into_iter()
                .find(|m| m.id == k.to_string())
                .map_or_else(|| k.to_string(), |m| m.name),
            _ => self.name(),
        }
    }

    pub(super) fn cp_chrome_get(
        &self,
        id: &str,
        owner: Option<String>,
        workspace: WorkspaceId,
        agent: String,
        started_by: Option<String>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let machine = self.machine_name_of(p);
        let held = self
            .chrome_hold(id, owner, workspace, agent, started_by, machine)?
            .map(|(meta, a)| (meta, Secret(BASE64.encode(&a))));
        Ok(Response::HeldChromeProfile { held })
    }

    pub(super) fn cp_chrome_put(
        &self,
        id: &str,
        workspace: &WorkspaceId,
        archive: Option<Secret>,
        force: bool,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        // Only for a sandbox of the asking machine using the profile now;
        // writing past read-only (`force`) only for a sign-in's Save.
        let machine = self.machine_name_of(p);
        let open = self
            .chrome_db()?
            .chrome_uses(id)?
            .into_iter()
            .find(|u| &u.workspace == workspace && u.ended_ms.is_none());
        match open {
            Some(u) if u.machine == machine && (!force || u.agent == "Sign-in") => {}
            _ => {
                anyhow::bail!("{machine} has no sandbox {workspace} using this Chrome profile now")
            }
        }
        let archive = archive.map(|a| decode(&a.0)).transpose()?;
        Ok(
            match self.chrome_take_back(id, workspace, archive, force)? {
                Some(profile) => Response::ChromeProfileSaved { profile },
                None => Response::Ok,
            },
        )
    }

    // On the machine running the sandbox.

    /// Puts each of `w`'s profiles into its own directory in the guest
    /// before its Chromes start. One that cannot be had (removed, or not
    /// on a control plane just taken over) leaves its directory empty and
    /// its Chrome signed out; the sandbox keeps the grant, nothing is
    /// handed back for it, and the owners are told (docs/design/grants.md).
    pub(super) async fn chrome_load(&self, msb: &Backend, w: &Workspace) -> anyhow::Result<()> {
        let mut archives = Vec::new();
        for c in &w.chrome {
            let what = format!("Chrome profile {}", c.name);
            let archive = match self.chrome_held(w, c).await? {
                Some(tar) => {
                    self.grant_well(w, &what, "missing");
                    Some(Archive::parse(&tar)?)
                }
                None => {
                    self.tell_grant(
                        w,
                        &what,
                        "missing",
                        format!(
                            "Sandbox {} ({}) was given the Chrome profile {}, but {} could not get it, so its Chrome starts signed out. The grant is kept: the profile comes back at its next start once it is there again.",
                            w.id,
                            w.name,
                            c.name,
                            self.name()
                        ),
                    );
                    None
                }
            };
            archives.push(archive);
        }
        // An agent's sandbox gets each profile without its cookies or local
        // storage; the machine holds the cookies behind the cookie proxy.
        let mut held = Vec::new();
        if w.signin.is_none() {
            for a in &archives {
                held.push(a.as_ref().map(|a| self.held_profile(a)).transpose()?);
            }
        }
        // Each profile in its own directory, by its place in `w.chrome`.
        let sandbox = w.id.sandbox_name();
        for (n, archive) in archives.iter().enumerate() {
            let dir = Slot::of(n).dir;
            match archive {
                Some(a) => {
                    let given = match w.signin {
                        Some(_) => a.clone(),
                        None => a.for_guest()?,
                    };
                    msb.exec_input(
                        &sandbox,
                        As::Agent,
                        &["sh", "-c", UNPACK, "sh", &dir],
                        &given.to_tar(),
                    )
                    .await?;
                }
                None => {
                    msb.exec(&sandbox, As::Agent, &["rm", "-rf", "--", &dir])
                        .await?;
                }
            }
        }
        self.chrome_held.lock().unwrap().insert(w.id.clone(), held);
        Ok(())
    }

    /// A profile as this machine holds it for a running sandbox: its
    /// archive, and its cookies behind a cookie proxy of its own.
    fn held_profile(&self, a: &Archive) -> anyhow::Result<HeldProfile> {
        let jar = Arc::new(crate::cookie_jar::Jar::new(a.cookies()?));
        Ok(HeldProfile {
            stored: a.clone(),
            proxy: Arc::new(crate::cookie_proxy::CookieProxy::new(
                jar,
                crate::cookie_proxy::ProxyKey::load_or_make(
                    &self.sealed,
                    &self.data_dir.join(PROXY_KEY),
                )?,
                Vec::new(),
            )),
        })
    }

    /// The held profiles of `w` from its archives, without touching the
    /// guest: what a machine that restarted holds again for a sandbox it
    /// adopted, whose Chrome runs on.
    async fn chrome_rehold(&self, w: &Workspace) -> anyhow::Result<()> {
        let mut held = Vec::new();
        for c in &w.chrome {
            let archive = self.chrome_held(w, c).await?;
            let a = archive.as_deref().map(Archive::parse).transpose()?;
            held.push(a.as_ref().map(|a| self.held_profile(a)).transpose()?);
        }
        self.chrome_held.lock().unwrap().insert(w.id.clone(), held);
        Ok(())
    }

    /// After a start: holds again the profiles of every running sandbox
    /// whose Chrome is on one, trying every 2 s until it can (a worker's
    /// control plane may answer late). Meanwhile those Chromes reach their
    /// profile's sites signed out: no cookie is anywhere else to send.
    pub(super) async fn chrome_rehold_loop(self: Arc<Self>) {
        // Sandboxes are adopted over the first moments after a start.
        for tries in 0.. {
            let held: Vec<WorkspaceId> = self.chrome_held.lock().unwrap().keys().cloned().collect();
            let candidates: Vec<Workspace> = self
                .workspaces
                .lock()
                .unwrap()
                .values()
                .filter(|w| !w.chrome.is_empty() && w.signin.is_none() && !held.contains(&w.id))
                .cloned()
                .collect();
            // Asked with no lock held: `running` takes the workspaces' own.
            let missing: Vec<Workspace> = candidates
                .into_iter()
                .filter(|w| self.running(&w.id).is_ok())
                .collect();
            if missing.is_empty() && tries >= 30 {
                return;
            }
            for w in &missing {
                // Under its lock, asked again: a stop, pause or creation
                // holds it, and a stop hands the profiles back before the
                // sandbox shows stopped. Before, a stopping sandbox was
                // taken for an adopted one and its profiles held again,
                // with uses that never ended. One that is busy is tried
                // on the next pass.
                let lock = self.lock_for(&w.id);
                let Ok(_held) = lock.try_lock() else { continue };
                let still = self.running(&w.id).is_ok()
                    && !self.chrome_held.lock().unwrap().contains_key(&w.id);
                if !still {
                    continue;
                }
                match self.chrome_rehold(w).await {
                    Ok(()) => self.ensure_services(&w.id),
                    Err(e) => tracing::debug!("holding the Chrome profiles of {}: {e:#}", w.id),
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }

    /// Each Chrome slot's flags for its cookie proxy, by slot.
    pub(super) fn chrome_flags(&self, id: &WorkspaceId) -> Vec<Vec<String>> {
        let held = self.chrome_held.lock().unwrap();
        // A slot whose profile is not held runs with no cookie proxy.
        held.get(id).map_or_else(Vec::new, |h| {
            h.iter()
                .enumerate()
                .map(|(n, p)| {
                    p.as_ref().map_or_else(Vec::new, |p| {
                        p.proxy
                            .chrome_flags(dine_proto::mux::COOKIE_PORT + n as u16)
                    })
                })
                .collect()
        })
    }

    /// The cookie proxies of sandbox `w`, with the guest port each is on,
    /// each told the sandbox's network as it is now. Only as many as the
    /// service ports hold.
    pub(super) fn cookie_proxies(
        &self,
        w: &Workspace,
    ) -> Vec<(u16, Arc<crate::cookie_proxy::CookieProxy>)> {
        let held = self.chrome_held.lock().unwrap();
        for p in held.get(&w.id).into_iter().flatten().flatten() {
            p.proxy.set_network(w.policy.network.clone());
        }
        held.get(&w.id).map_or_else(Vec::new, |h| {
            h.iter()
                .enumerate()
                .filter_map(|(n, p)| {
                    Some((
                        dine_proto::mux::COOKIE_PORT + n as u16,
                        p.as_ref()?.proxy.clone(),
                    ))
                })
                .filter(|(port, _)| dine_proto::mux::SERVICE_PORTS.contains(port))
                .collect()
        })
    }

    /// Profile `c`'s archive for `w`, recording the use; `None` when it was
    /// removed.
    async fn chrome_held(&self, w: &Workspace, c: &ChromeUse) -> anyhow::Result<Option<Vec<u8>>> {
        let first = w.agents.first();
        let agent = match (&w.signin, first.and_then(|a| a.harness.preset_id())) {
            (Some(_), _) => "Sign-in".to_owned(),
            (None, Some(h)) => format!("{} ({h})", w.name),
            (None, None) => w.name.clone(),
        };
        let started_by = first.and_then(|a| a.started_by.clone());
        let held = match self.is_control_plane() {
            true => self.chrome_hold(
                &c.profile,
                c.owner.clone(),
                w.id.clone(),
                agent,
                started_by,
                self.name(),
            )?,
            false => match self
                .ask_cp(&Request::CpChromeProfileGet {
                    profile: c.profile.clone(),
                    owner: c.owner.clone(),
                    workspace: w.id.clone(),
                    agent,
                    started_by,
                })
                .await?
            {
                Response::HeldChromeProfile { held } => held
                    .map(|(m, a)| {
                        BASE64
                            .decode(a.0.as_bytes())
                            .map(|a| (m, a))
                            .map_err(|_| anyhow::anyhow!("the control plane sent a bad archive"))
                    })
                    .transpose()?,
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected answer {other:?}"),
            },
        };
        Ok(held.map(|(_, tar)| tar))
    }

    /// Hands `w`'s profile back to the control plane as its running
    /// sandbox has it, closing its Chrome first. A sign-in keeps nothing
    /// this way: only its Save does. A failure is logged and keeps nothing
    /// from stopping, and each is given up after `CHROME_SAVE_DEADLINE`.
    pub(super) async fn chrome_save(&self, msb: &Backend, w: &Workspace) {
        for (n, c) in w.chrome.iter().enumerate() {
            self.chrome_save_one(msb, w, c, n).await;
        }
        self.chrome_held.lock().unwrap().remove(&w.id);
    }

    async fn chrome_save_one(&self, msb: &Backend, w: &Workspace, c: &ChromeUse, n: usize) {
        let slot = &Slot::of(n);
        let r = async {
            let archive = match w.signin {
                Some(_) => None,
                None => {
                    let guest = self.chrome_pack(msb, w, slot).await?;
                    let held = self
                        .chrome_held
                        .lock()
                        .unwrap()
                        .get(&w.id)
                        .and_then(|h| h.get(n))
                        .and_then(Option::as_ref)
                        .map(|h| (h.stored.clone(), h.proxy.jar().all()));
                    // Not held (this machine restarted and has not loaded
                    // it yet): nothing is handed back, so nothing is lost.
                    let Some((stored, mut cookies)) = held else {
                        anyhow::bail!("this machine does not hold its cookies now");
                    };
                    // Cookies of other sites and ones a page's script set,
                    // from Chrome's own database, unless the jar has them.
                    // The guest wrote that database: it is read off the
                    // async threads.
                    let merged = tokio::task::spawn_blocking(move || -> anyhow::Result<Archive> {
                        if let Some(g) = guest {
                            for k in g.cookies()? {
                                let same = |o: &crate::cookie_jar::Cookie| {
                                    o.host == k.host && o.name == k.name && o.path == k.path
                                };
                                if !cookies.iter().any(same) {
                                    cookies.push(k);
                                }
                            }
                        }
                        Ok(stored.with_cookies(&cookies)?)
                    })
                    .await??;
                    Some(merged)
                }
            };
            self.chrome_hand_back(c, &w.id, archive, false).await
        };
        // What the guest wrote must never hold up the stop or pause that
        // saves it.
        let r = tokio::time::timeout(CHROME_SAVE_DEADLINE, r)
            .await
            .unwrap_or_else(|_| {
                Err(anyhow::anyhow!(
                    "saving it took longer than {CHROME_SAVE_DEADLINE:?} and was given up"
                ))
            });
        if let Err(e) = r {
            tracing::warn!(
                "{}: the Chrome profile {} was not saved back: {e:#}",
                w.id,
                c.name
            );
        }
    }

    /// The profile `w`'s Chrome in `slot` holds, read out of the guest once
    /// that Chrome closed; `None` when it holds no cookies.
    async fn chrome_pack(
        &self,
        msb: &Backend,
        w: &Workspace,
        slot: &Slot,
    ) -> anyhow::Result<Option<Archive>> {
        let out = msb
            .exec_limited(
                &w.id.sandbox_name(),
                As::Agent,
                &[
                    "sh",
                    "-c",
                    &pack_script(),
                    "sh",
                    &slot.dir,
                    &slot.port.to_string(),
                    CLOSE_CHROME,
                ],
                Some(std::time::Duration::from_secs(60)),
            )
            .await?;
        match out.trim() {
            "" => Ok(None),
            // Checking it reads the guest's cookie database: off the async
            // threads.
            b64 => {
                let b64 = b64.to_owned();
                tokio::task::spawn_blocking(move || decode(&b64))
                    .await?
                    .map(Some)
            }
        }
    }

    async fn chrome_hand_back(
        &self,
        c: &ChromeUse,
        workspace: &WorkspaceId,
        archive: Option<Archive>,
        force: bool,
    ) -> anyhow::Result<Option<ChromeProfile>> {
        if self.is_control_plane() {
            return self.chrome_take_back(&c.profile, workspace, archive, force);
        }
        let archive = archive.map(|a| Secret(BASE64.encode(&a.to_tar())));
        match self
            .ask_cp(&Request::CpChromeProfilePut {
                profile: c.profile.clone(),
                workspace: workspace.clone(),
                archive,
                force,
            })
            .await?
        {
            Response::Error { message } => anyhow::bail!(message),
            Response::ChromeProfileSaved { profile } => Ok(Some(profile)),
            _ => Ok(None),
        }
    }

    // Sign-ins: a sandbox of its own whose Chrome the person drives.

    pub(super) async fn chrome_signin(
        self: &Arc<Self>,
        name: &str,
        update: bool,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        check_name(name).map_err(anyhow::Error::msg)?;
        let chrome = match update {
            true => Some(self.chrome_choose(name, p).await?),
            false => match self.chrome_choose(name, p).await {
                Ok(_) => anyhow::bail!("you already have a Chrome profile named {name}"),
                Err(e) if e.to_string() == not_mine(name).to_string() => None,
                Err(e) => return Err(e),
            },
        };
        let (agent, notes) = self.new_workspace(
            vec![],
            AgentSpec {
                harness: Harness::Command {
                    line: SIGNIN_PROGRAM.into(),
                },
                prompt: None,
            },
            Some(vec![]),
            p,
            &[],
            super::lifecycle::Extras {
                // The person signs in wherever they choose.
                network: Some(Network::default()),
                chrome: chrome.into_iter().collect(),
                signin: Some(SignIn {
                    name: name.to_owned(),
                    until_ms: None,
                }),
                proof: super::grants::current_proof(),
                ..Default::default()
            },
        )?;
        tracing::info!(
            "Chrome profile sign-in for {name}{}: sandbox {} on this machine",
            if update { " (update)" } else { "" },
            agent.workspace
        );
        self.expire_signin(agent.workspace.clone());
        Ok(Response::Created { agent, notes })
    }

    pub(super) async fn chrome_signin_save(
        self: &Arc<Self>,
        id: &WorkspaceId,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let w = self.require(id)?;
        let Some(si) = w.signin.clone() else {
            anyhow::bail!("{id} is not a Chrome profile sign-in");
        };
        if w.state != SandboxState::Running {
            anyhow::bail!("the sign-in's sandbox is not running yet");
        }
        let msb = self.msb_for(&w)?;
        let Some(archive) = self.chrome_pack(&msb, &w, &Slot::of(0)).await? else {
            anyhow::bail!("Chrome holds no sign-ins yet: sign in to a site first");
        };
        let profile = match w.chrome.first() {
            Some(c) => self
                .chrome_hand_back(c, id, Some(archive), true)
                .await?
                .ok_or_else(|| anyhow::anyhow!("the Chrome profile {} was removed", c.name))?,
            None => {
                let archive = BASE64.encode(&archive.to_tar());
                let r = match self.is_control_plane() {
                    true => self.chrome_import(p, &si.name, &archive)?,
                    false => {
                        let name = si.name.clone();
                        self.to_control_plane(Request::ChromeProfileImport { name, archive }, p)
                            .await?
                    }
                };
                match r {
                    Response::ChromeProfileSaved { profile } => profile,
                    Response::Error { message } => anyhow::bail!(message),
                    other => anyhow::bail!("unexpected answer {other:?}"),
                }
            }
        };
        tracing::info!(
            "{id}: kept the sign-in as Chrome profile {}, signed in to {} sites",
            profile.name,
            profile.sites.len()
        );
        // Kept: the sandbox goes without handing anything back again.
        self.update(id, |w| w.chrome.clear());
        self.remove(id, true).await?;
        Ok(Response::ChromeProfileSaved { profile })
    }

    /// Removes sign-in `id`, keeping nothing, once it has been open for
    /// `signin_time`. Its time starts when its sandbox is up (running, or
    /// failed to start), not when it was asked for: a slow start (a base
    /// image to build) neither shortens it nor ends it before it opened.
    fn expire_signin(self: &Arc<Self>, id: WorkspaceId) {
        let d = self.clone();
        tokio::spawn(async move {
            let mut changes = d.subscribe();
            let until_ms = loop {
                let Some(w) = d.get(&id) else { return };
                let Some(si) = &w.signin else { return };
                if let Some(t) = si.until_ms {
                    break t;
                }
                if w.state != SandboxState::Creating {
                    let t = super::now_ms() + signin_time().as_millis() as u64;
                    d.update(&id, |w| {
                        if let Some(si) = &mut w.signin {
                            si.until_ms = Some(t);
                        }
                    });
                    break t;
                }
                if changes.changed().await.is_err() {
                    return;
                }
            };
            let wait = until_ms.saturating_sub(super::now_ms());
            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
            if d.get(&id).is_some_and(|w| w.signin.is_some()) {
                tracing::info!("{id}: the Chrome profile sign-in ran out of time; nothing kept");
                if let Err(e) = d.remove(&id, true).await {
                    tracing::warn!("{id}: removing the sign-in: {e:#}");
                }
            }
        });
    }

    /// Has every sign-in this machine holds end on time.
    pub(super) fn expire_signins(self: &Arc<Self>) {
        let open: Vec<WorkspaceId> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.signin.is_some())
            .map(|w| w.id.clone())
            .collect();
        for id in open {
            self.expire_signin(id);
        }
    }
}

/// What a sign-in's sandbox runs besides Chrome: nothing.
const SIGNIN_PROGRAM: &str = "exec sleep infinity";

/// How long a sign-in stays open once its sandbox is up: 30 minutes
/// (`DINE_SIGNIN_SECONDS`).
fn signin_time() -> std::time::Duration {
    let s = std::env::var("DINE_SIGNIN_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30 * 60);
    std::time::Duration::from_secs(s)
}

/// A checked archive from its base64.
fn decode(b64: &str) -> anyhow::Result<Archive> {
    let tar = BASE64
        .decode(b64.as_bytes())
        .map_err(|_| anyhow::anyhow!("the archive is not base64"))?;
    Ok(Archive::parse(&tar)?)
}

/// The longest saving one sandbox's Chrome profile back may take.
const CHROME_SAVE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5 * 60);
