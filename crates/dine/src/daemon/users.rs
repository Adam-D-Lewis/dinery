//! The people who may sign in through the proxy in front of `--lan-open`:
//! who is let in, what they see, and which agents they may touch.

use super::Daemon;
use crate::authz::Principal;
use dine_proto::profile::{Role, normalize_email};
use dine_proto::{Request, Response, WorkspaceId, WorkspaceInfo};
use std::sync::Arc;
use std::time::Duration;

/// How long a worker waits for the control plane's list of people before
/// it refuses a person it does not know.
const ASK_CP: Duration = Duration::from_secs(3);

/// Why `tell_doubtful_grants` told: another person's by today's rules.
const FOREIGN: &str = "foreign";

/// The start of the error a person who is not on the list gets; the app
/// shows its "ask the owner to add you" page when it sees it.
pub const NOT_LISTED: &str = "not_listed";

/// Refuses adding `email` when another listed person's credentials carry
/// the same prefix (`crate::scope::tag`): each would see the other's.
pub(super) fn tag_free(
    users: &std::collections::BTreeMap<String, Role>,
    email: &str,
) -> anyhow::Result<()> {
    let email = normalize_email(email)?;
    let tag = crate::scope::tag(&email);
    if let Some(other) = users
        .keys()
        .find(|u| **u != email && crate::scope::tag(u) == tag)
    {
        anyhow::bail!(
            "{email} cannot be added: their credentials would be kept under the same name as {other}'s"
        );
    }
    Ok(())
}

impl Daemon {
    /// Who a `--lan-open` connection is, from the email the proxy put in
    /// `X-Auth-Request-Email`. With nobody listed yet, a person is refused
    /// (the first owner is listed at the machine, `dine user add`); with no
    /// email at all and nobody listed, the connection works as it did
    /// before users existed.
    /// `picture`, from `X-Auth-Request-Picture`, is the picture the sign-in
    /// provider gave; a listed person's new one is kept for their avatar.
    pub fn lan_principal(
        self: &Arc<Self>,
        header: Option<&str>,
        picture: Option<&str>,
    ) -> Result<Principal, String> {
        let who = self.lan_person(header)?;
        if let Principal::User { email, .. } = &who
            && let Some(change) = self.profile().sign_in_picture(email, picture)
            && let Err(e) = self.profile_update(change)
        {
            tracing::warn!("could not record the sign-in picture of {email}: {e:#}");
        }
        Ok(who)
    }

    fn lan_person(self: &Arc<Self>, header: Option<&str>) -> Result<Principal, String> {
        let email = match header.map(str::trim).filter(|h| !h.is_empty()) {
            Some(h) => Some(normalize_email(h).map_err(|e| format!("{NOT_LISTED}: {e}"))?),
            None => None,
        };
        self.people_known()?;
        let users = self.profile().users;
        match (email, users.is_empty()) {
            (Some(_), true) if !self.is_control_plane() => Err(format!(
                "{NOT_LISTED}: nobody may sign in yet; sign in on the fleet's control plane first"
            )),
            (None, true) => Ok(Principal::LanOpen),
            (None, false) => Err(format!(
                "{NOT_LISTED}: the sign-in proxy did not say who you are; ask the owner to add you"
            )),
            // Never from a header: the owner at the machine lists the
            // first person (`dine user add`).
            (Some(_), true) => Err(format!(
                "{NOT_LISTED}: nobody is listed yet; at the control plane, the owner runs: dine user add <email> --role owner"
            )),
            (Some(email), false) => self.listed_person(&email),
        }
    }

    /// Whether this machine's list of people is the fleet's: read on the
    /// control plane, received from it on a worker (which keeps it in
    /// memory only, so a restarted worker has none until it comes again).
    /// Against any other list, everyone would look like the owner.
    fn people_known(&self) -> Result<(), String> {
        if self.profile_unreadable() {
            return Err(
                "the fleet's list of people cannot be read on its control plane; the owner must repair it (see dined's log)"
                    .into(),
            );
        }
        if !self.is_control_plane() && !self.profile_from_cp() {
            return Err(
                "this machine has not heard from the fleet's control plane yet; try again shortly"
                    .into(),
            );
        }
        Ok(())
    }

    /// The person `email` is, with the role this machine's list gives
    /// them: the one way a signed-in person comes to be, whether the
    /// sign-in proxy, another machine's gateway (`AsUser`) or a worker
    /// (`Forwarded::User`) names them. Refused while the list is not the
    /// fleet's, or when they are not on it, so nothing is ever shown to a
    /// person by a list that cannot tell them from someone else.
    pub fn listed_person(&self, email: &str) -> Result<Principal, String> {
        self.people_known()?;
        let email = normalize_email(email).map_err(|e| format!("{NOT_LISTED}: {e}"))?;
        match self.profile().users.get(&email) {
            Some(role) => Ok(Principal::User { email, role: *role }),
            None => Err(format!("{NOT_LISTED}:{email}: ask the owner to add you")),
        }
    }

    /// `listed_person`, but a worker that does not let `email` in, either
    /// told by the gateway that a newer profile than its own exists
    /// (`theirs`) or not yet having heard from the control plane, first
    /// takes the control plane's list: a person just added there, or any
    /// person right after the worker started, is let in at once, not once
    /// the list next reaches this machine.
    pub async fn listed_person_now(
        self: &Arc<Self>,
        email: &str,
        theirs: Option<dine_proto::profile::Head>,
    ) -> Result<Principal, String> {
        let here = self.listed_person(email);
        let newer = theirs.is_some_and(|h| h.newer_than(&self.profile_head()));
        let stale = newer || !self.profile_from_cp();
        if here.is_ok() || !stale || !self.pull_cp_people().await {
            return here;
        }
        self.listed_person(email)
    }

    /// On a worker: takes the control plane's list of people now. Briefly:
    /// a control plane out of reach must not hold every request; whoever
    /// is not on this machine's list is then refused as before, to try
    /// again. Whether it was taken.
    pub(super) async fn pull_cp_people(self: &Arc<Self>) -> bool {
        if self.is_control_plane() || self.profile_unreadable() {
            return false;
        }
        let Some(cp) = self.control_plane() else {
            return false;
        };
        let pulled = tokio::time::timeout(ASK_CP, self.pull_profile(&cp)).await;
        if let Err(e) = pulled.map_err(anyhow::Error::from).and_then(|r| r) {
            tracing::warn!("asking the control plane for the fleet's list of people: {e:#}");
            return false;
        }
        true
    }

    /// The sandboxes `p` may see: a signed-in person's own (see
    /// `Principal::sees_owner`), everyone's for the rest.
    pub fn infos_for(&self, p: &Principal) -> Vec<WorkspaceInfo> {
        let mut all = self.infos();
        self.retain_seen(p, &mut all, |w| &w.id);
        all
    }

    /// Keeps the items about sandboxes `p` may see.
    pub fn retain_seen<T>(
        &self,
        p: &Principal,
        items: &mut Vec<T>,
        id: impl Fn(&T) -> &WorkspaceId,
    ) {
        if !matches!(p, Principal::User { .. }) {
            return;
        }
        let users = self.profile().users;
        let all = self.workspaces.lock().unwrap();
        items.retain(|x| {
            all.get(id(x))
                .is_some_and(|w| p.sees_owner(&users, w.owner()))
        });
    }

    /// Whether `p` owns what is recorded as `owner`: a signed-in person by
    /// `dine_proto::profile::owns`; the owner at the machine and a device
    /// what belongs to no one person.
    pub(super) fn owns_item(&self, p: &Principal, owner: Option<&str>) -> bool {
        match p {
            Principal::User { email, .. } => {
                dine_proto::profile::owns(&self.profile().users, email, owner)
            }
            _ => dine_proto::profile::owner_key(owner) == dine_proto::notify::OWNER,
        }
    }

    /// What `p` may do with a schedule or workflow `owner` saved and shared
    /// with `shared`: all of it when it is theirs, what it is shared with
    /// them for otherwise, nothing for a person not on the list.
    pub(super) fn item_access(
        &self,
        p: &Principal,
        owner: Option<&str>,
        shared: &[dine_proto::share::With],
    ) -> dine_proto::share::Access {
        if self.owns_item(p, owner) {
            return dine_proto::share::Access::Edit;
        }
        let me = match p {
            Principal::User { email, .. } => match normalize_email(email) {
                Ok(e) if self.profile().users.contains_key(&e) => e,
                _ => return dine_proto::share::Access::None,
            },
            _ => dine_proto::notify::OWNER.to_owned(),
        };
        dine_proto::share::access(&dine_proto::profile::owner_key(owner), shared, &me)
    }

    /// Whether what `owner` saved may lend the credential stored as
    /// `name`: only their own, and for something with no person recorded
    /// only the machine's (unprefixed) ones, never a person's.
    pub(super) fn lendable(&self, owner: Option<&str>, name: &str) -> bool {
        match dine_proto::profile::owner_key(owner) {
            // Saved with no person: only the machine's own. Devices act for
            // the one owner person when they start or grant to a sandbox
            // themselves, never through something others can run.
            k if k == dine_proto::notify::OWNER => !crate::scope::is_tagged(name),
            email => self
                .scope_of(&self.owner_principal(Some(&email)))
                .sees(name),
        }
    }

    /// Whether the credential stored as `name` is a person's who is no
    /// longer on the list, and `p` is the fleet owner (at the machine or
    /// on a device), who may then see and delete it, never grant it.
    pub(super) fn orphaned(&self, p: &Principal, name: &str) -> bool {
        if matches!(p, Principal::User { .. }) || !crate::scope::is_tagged(name) {
            return false;
        }
        !self
            .profile()
            .users
            .keys()
            .any(|e| name.starts_with(&crate::scope::tag(e)))
    }

    /// The credentials sandbox `w` holds under a person's prefix that are
    /// not its owner's own by today's rules: given before credentials were
    /// scoped to their person, or by an older dined. Only ever told to the
    /// owners (`tell_doubtful_grants`), never taken back: a grant is a
    /// person's decision, and these rules have changed (docs/design/grants.md).
    pub(super) fn doubtful_grants(&self, w: &crate::model::Workspace) -> Vec<String> {
        // A worker keeps the list of people in memory only: until the
        // control plane's reaches it after a start, it cannot judge.
        if !self.is_control_plane() && !self.profile_from_cp() {
            return Vec::new();
        }
        w.policy
            .credentials
            .iter()
            .filter(|c| self.foreign(w.owner(), c))
            .cloned()
            .collect()
    }

    /// The record of a grant of credential `name` that `who` asks for, or
    /// that the owner of a saved schedule or workflow lends (`lent`).
    pub(super) fn grant_record(
        &self,
        who: &Principal,
        lent: Option<&super::lifecycle::Lent>,
        name: &str,
    ) -> crate::model::GrantRecord {
        let person_of = |name: &str| {
            crate::scope::is_tagged(name)
                .then(|| {
                    self.profile()
                        .users
                        .keys()
                        .find(|e| name.starts_with(&crate::scope::tag(e)))
                        .cloned()
                })
                .flatten()
        };
        let (by, via) = match (lent, who) {
            (Some(l), _) => (
                l.owner.clone(),
                format!(
                    "lent by {} through a schedule or workflow, started by {}",
                    l.owner.as_deref().unwrap_or("the machine"),
                    who.describe()
                ),
            ),
            (None, Principal::User { email, .. }) => (Some(email.clone()), who.describe()),
            // A device or the owner at the machine: the person whose own it
            // is, when one is (a device acting for the fleet's one owner).
            (None, _) => (person_of(name), who.describe()),
        };
        crate::model::GrantRecord {
            by,
            via,
            at_ms: super::now_ms(),
        }
    }

    /// Tells the fleet's owners, once per grant and reason, of each
    /// doubtful grant of sandbox `id`. Changes no grant.
    pub(super) fn tell_doubtful_grants(&self, id: &WorkspaceId) {
        let Some(w) = self.get(id) else { return };
        for c in self.doubtful_grants(&w) {
            self.tell_grant(
                &w,
                &c,
                FOREIGN,
                format!(
                    "Sandbox {id} ({}) holds {c}, which by today's rules belongs to a person other than the one who started it{}. dine left the grant as it is. If it should not have it, revoke it in the sandbox's settings.",
                    w.name,
                    w.granted.get(&c).map_or(String::new(), |g| format!(
                        " (granted by {} through {})",
                        g.by.as_deref().unwrap_or("the machine"),
                        g.via
                    ))
                ),
            );
        }
    }

    /// Sandbox `w`'s grant of `credential` is well again for `reason`, so
    /// the next time it is not, the owners are told again.
    pub(super) fn grant_well(&self, w: &crate::model::Workspace, credential: &str, reason: &str) {
        let key = format!("{credential}:{reason}");
        if w.grant_notices.contains(&key) {
            self.update(&w.id, |w| w.grant_notices.retain(|k| *k != key));
        }
    }

    /// Tells the fleet's owners `text` about sandbox `w`'s grant of
    /// `credential`, once per grant and `reason`, across restarts. A grant
    /// dined has doubts about is told, never changed (docs/design/grants.md).
    pub(super) fn tell_grant(
        &self,
        w: &crate::model::Workspace,
        credential: &str,
        reason: &str,
        text: String,
    ) {
        let key = format!("{credential}:{reason}");
        let id = &w.id;
        // Claimed under the lock, so two holds at once tell it once.
        let mut claimed = false;
        self.update(id, |w| {
            if !w.grant_notices.contains(&key) {
                w.grant_notices.push(key.clone());
                claimed = true;
            }
        });
        if !claimed {
            return;
        }
        tracing::warn!("{id}: {text}");
        let n = self.notice_now(
            format!("grant:{id}:{key}"),
            dine_proto::notify::EventKind::NeedsInput,
            format!("Sandbox {id}: a credential it was given"),
            text,
            format!("/h/{}", self.identity.public()),
        );
        self.notice(n, crate::notify::Audience::Owners);
    }

    /// Whether the credential stored as `name` is a person's that a
    /// sandbox of `owner` (`Workspace::owner`; `None`: no one person's,
    /// such as one a device started, which may hold what the fleet's
    /// devices see) may not hold.
    fn foreign(&self, owner: Option<&str>, name: &str) -> bool {
        let scope = match owner {
            None => self.device_scope(),
            Some(_) => self.scope_of(&self.owner_principal(owner)),
        };
        crate::scope::is_tagged(name) && !scope.sees(name)
    }

    /// Refuses lending credential `name` (`shown` as its person knows it)
    /// to a sandbox of `owner` when it is another person's own (`foreign`).
    pub(super) fn may_lend(
        &self,
        owner: Option<&str>,
        name: &str,
        shown: &str,
    ) -> Result<(), String> {
        match self.foreign(owner, name) {
            false => Ok(()),
            true => Err(format!(
                "{shown} is your own credential, and only sandboxes you start get your own credentials. This sandbox was started by a device, the CLI or someone else, not by you signed in: give it one of the fleet's credentials, or start a sandbox of your own with {shown}"
            )),
        }
    }

    /// `ids` when what `owner` saved may lend each of them, else an error
    /// naming the first it may not.
    pub(super) fn lent(&self, owner: Option<&str>, ids: &[String]) -> anyhow::Result<Vec<String>> {
        match ids.iter().find(|c| !self.lendable(owner, c)) {
            Some(c) => anyhow::bail!("no credential named {c} of its owner's to lend"),
            None => Ok(ids.to_vec()),
        }
    }

    /// Who a run `p` starts is recorded as started by (`owns_item`).
    pub(super) fn starter(&self, p: &Principal) -> String {
        dine_proto::profile::owner_key(p.email().as_deref())
    }

    /// A resource-use sample as `p` may see it: only their own sandboxes,
    /// and only the watchdog's lines about those (each starts with the
    /// sandbox or agent it is about). A line about no sandbox of theirs,
    /// machine-wide ones included, is left out.
    pub fn usage_for(
        &self,
        p: &Principal,
        mut usage: dine_proto::HostUsage,
    ) -> dine_proto::HostUsage {
        self.retain_seen(p, &mut usage.sandboxes, |s| &s.workspace);
        if let (Principal::User { .. }, Some(wd)) = (p, usage.watchdog.as_mut()) {
            let mut about: Vec<(String, WorkspaceId)> = std::mem::take(&mut wd.problems)
                .into_iter()
                .filter_map(|line| {
                    let head = line.split(':').next()?;
                    let id = head.split('.').next()?.parse::<WorkspaceId>().ok()?;
                    Some((line, id))
                })
                .collect();
            self.retain_seen(p, &mut about, |(_, id)| id);
            wd.problems = about.into_iter().map(|(line, _)| line).collect();
        }
        usage
    }

    /// Refuses a person's request about a sandbox that is not theirs.
    pub fn member_scope(&self, p: &Principal, r: &Request) -> Result<(), String> {
        match crate::authz::named_workspace(r) {
            Some(workspace) if !self.sees_workspace(p, workspace) => {
                Err("that agent belongs to someone else".into())
            }
            _ => Ok(()),
        }
    }

    /// Whether a preview the person `email` made of sandbox `id` still
    /// opens: they are on the list and see it.
    pub(super) fn may_preview(&self, email: &str, id: &WorkspaceId) -> bool {
        self.listed_person(email)
            .is_ok_and(|p| self.sees_workspace(&p, id))
    }

    /// Whether `p` may see the sandbox `id`.
    fn sees_workspace(&self, p: &Principal, id: &WorkspaceId) -> bool {
        if !matches!(p, Principal::User { .. }) {
            return true;
        }
        let users = self.profile().users;
        self.workspaces
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|w| p.sees_owner(&users, w.owner()))
    }

    /// Returns once `p` may no longer keep open a stream they opened (about
    /// sandbox `workspace`, if any): a signed-in person taken off the list,
    /// or no longer one who sees that sandbox. Never for anyone else.
    pub async fn revoked(&self, p: &Principal, workspace: Option<&WorkspaceId>) {
        let Principal::User { email, .. } = p else {
            return std::future::pending().await;
        };
        let mut people = self.fleet_changes.subscribe();
        loop {
            let allowed = self.listed_person(email).is_ok()
                && workspace.is_none_or(|w| self.sees_workspace(p, w));
            if !allowed {
                return;
            }
            if people.changed().await.is_err() {
                return std::future::pending().await;
            }
        }
    }

    /// The answer to `Me`.
    pub fn me(&self, p: &Principal) -> Response {
        match p {
            Principal::User { email, role } => Response::Me {
                email: Some(email.clone()),
                role: *role,
            },
            _ => Response::Me {
                email: None,
                role: Role::Owner,
            },
        }
    }
}
