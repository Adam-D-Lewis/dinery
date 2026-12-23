//! Which part of a GitHub App connection a new sandbox gets. A connection
//! reaches the repositories the app is installed on, or those its owner
//! limited it to (`dine connect github limit`); an agent gets a part of it
//! that reaches the repositories the agent starts on, unless its starter
//! asks for more (`dine_proto::github_access::Ask`).
//!
//! A part is a connection of its own, minted and renewed like the one it
//! was made from, and never reaches more than that one does ([`Limits::within`]).
//!
//! This only decides, from names and accounts; `daemon::github_app` makes
//! the parts. The control plane decides it from what the starter signed, so
//! a worker gets nothing the starter did not ask for.

use crate::oauth::Refresh;
use crate::vault::Credential;
use dine_proto::ProjectSource;
pub use dine_proto::github_access::Swap;
use dine_proto::github_access::{self, Access, Ask, Permissions, WORKFLOWS, repo};
use std::collections::BTreeSet;

/// What a GitHub App connection's tokens are asked for with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Names without the owner; none: every one the app is installed on.
    pub repositories: Vec<String>,
    pub permissions: Permissions,
}

impl Limits {
    pub fn of(r: &Refresh) -> Limits {
        Limits {
            repositories: r.github_repositories.clone(),
            permissions: r
                .github_permissions
                .clone()
                .unwrap_or_else(|| github_access::all(r.github_workflows)),
        }
    }

    /// Makes these `r`'s limits.
    pub fn put(&self, r: &mut Refresh) {
        r.github_repositories = self.repositories.clone();
        r.github_workflows = self.permissions.contains_key(WORKFLOWS);
        r.github_permissions = (self.permissions != github_access::all(r.github_workflows))
            .then(|| self.permissions.clone());
    }

    /// Whether both are the same: GitHub's names ignore case.
    pub fn same(&self, other: &Limits) -> bool {
        let names = |l: &Limits| -> BTreeSet<String> {
            l.repositories
                .iter()
                .map(|r| r.to_ascii_lowercase())
                .collect()
        };
        self.permissions == other.permissions && names(self) == names(other)
    }

    fn has(&self, name: &str) -> bool {
        self.repositories.is_empty()
            || self
                .repositories
                .iter()
                .any(|r| r.eq_ignore_ascii_case(name))
    }

    /// What of these `most` allows; none when that is nothing.
    pub fn within(&self, most: &Limits) -> Option<Limits> {
        let repositories = match self.repositories.is_empty() {
            true => most.repositories.clone(),
            false => {
                let kept: Vec<String> = self
                    .repositories
                    .iter()
                    .filter(|r| most.has(r))
                    .cloned()
                    .collect();
                if kept.is_empty() {
                    return None;
                }
                kept
            }
        };
        let permissions: Permissions = self
            .permissions
            .iter()
            .filter_map(|(id, l)| Some((id.clone(), *l.min(most.permissions.get(id)?))))
            .collect();
        (!permissions.is_empty()).then_some(Limits {
            repositories,
            permissions,
        })
    }

    /// "acme/web, acme/api", or "every repository it is installed on".
    pub fn describe_repos(&self, account: &str) -> String {
        match self.repositories.is_empty() {
            true => "every repository it is installed on".into(),
            false => self.full_names(account).join(", "),
        }
    }

    /// The repositories as "owner/name".
    pub fn full_names(&self, account: &str) -> Vec<String> {
        self.repositories
            .iter()
            .map(|r| format!("{account}/{r}"))
            .collect()
    }
}

/// Whether `c` is a GitHub App connection.
pub fn is_app(c: &Credential) -> bool {
    c.connection.is_some()
        && c.oauth
            .as_ref()
            .is_some_and(|o| o.github_installation.is_some())
}

/// Whether `c` signs in to GitHub: an app connection or a token.
pub fn is_github(c: &Credential) -> bool {
    is_app(c) || (c.env == "GH_TOKEN" && c.hosts.iter().any(|h| h == "api.github.com"))
}

/// The connection `c` is a part of, when dine made it for an agent.
pub fn part_of(c: &Credential) -> Option<&str> {
    c.oauth
        .as_ref()
        .filter(|_| is_app(c))?
        .github_part_of
        .as_deref()
}

/// Whether an agent given `c` gets it as it is: a part, or a second
/// connection whose repositories its owner chose (`limit --repo --as`).
pub fn is_exact(c: &Credential) -> bool {
    part_of(c).is_some()
        || c.oauth
            .as_ref()
            .is_some_and(|o| o.github_copy && !o.github_repositories.is_empty())
}

/// The limits of GitHub App connection `c`.
pub fn limits(c: &Credential) -> Limits {
    Limits::of(c.oauth.as_ref().unwrap_or(&Refresh::default()))
}

/// The account `c` is connected to.
pub fn account(c: &Credential) -> &str {
    c.connection.as_ref().map_or("", |k| k.account.as_str())
}

/// The parts of `vault` made from connection `name`.
pub fn parts_of<'a>(vault: &'a [Credential], name: &str) -> Vec<&'a Credential> {
    vault.iter().filter(|c| part_of(c) == Some(name)).collect()
}

/// Why `c`, a part of a connection of `vault`, may not be minted: it would
/// reach more than that connection does now, or mint with a key or for an
/// installation the connection no longer has. None for one that may, and
/// for what is no part.
pub fn outgrown(vault: &[Credential], c: &Credential) -> Option<String> {
    let from = part_of(c)?;
    let name = crate::scope::untagged(from);
    let Some(source) = vault.iter().find(|s| s.name == from && is_app(s)) else {
        return Some(format!("{name}, which it is a part of, was removed"));
    };
    if let (Some(o), Some(key)) = (&c.oauth, &source.oauth)
        && !same_key(o, key)
    {
        return Some(format!(
            "{name}, which it is a part of, was connected again"
        ));
    }
    let l = limits(c);
    let fits = l.within(&limits(source)).is_some_and(|w| w.same(&l));
    (!fits).then(|| {
        format!(
            "{name} no longer allows it {}",
            l.describe_repos(account(c))
        )
    })
}

/// Whether both mint with the same key for the same installation.
pub fn same_key(a: &Refresh, b: &Refresh) -> bool {
    a.github_installation == b.github_installation
        && a.client_id == b.client_id
        && a.client_secret == b.client_secret
        && a.token_url == b.token_url
}

/// "acme/web · Read-only", for a part of `account`'s connection.
pub fn title(account: &str, l: &Limits) -> String {
    let repos = match l.full_names(account).as_slice() {
        [] => format!("{account} · every repository"),
        [one] => one.clone(),
        [one, rest @ ..] => format!("{one} and {} more", rest.len()),
    };
    let what = github_access::describe(&l.permissions);
    let what = match what.contains(':') {
        true => "Custom access".to_owned(),
        false => what,
    };
    format!("{repos} · {what}")
}

/// A part to give of connection `from`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub from: String,
    pub limits: Limits,
}

/// What becomes of the GitHub credentials a new sandbox was to get.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// To make and give.
    pub parts: Vec<Part>,
    /// Connections to give whole, picked or not.
    pub whole: Vec<String>,
    /// Not to give, though picked or on by default.
    pub drop: Vec<String>,
    /// One plain sentence each, for the starter.
    pub notes: Vec<String>,
}

impl Plan {
    /// Whether it changes nothing about what the sandbox gets.
    pub fn is_nothing(&self) -> bool {
        self.parts.is_empty() && self.whole.is_empty() && self.drop.is_empty()
    }
}

/// What a sandbox starts with.
#[derive(Debug, Clone, Copy)]
pub struct Start<'a> {
    pub projects: &'a [ProjectSource],
    /// Work handed off from a clone, which goes into an empty project.
    pub resume: Option<&'a dine_proto::Resume>,
    /// The credentials it would get, by vault name.
    pub picked: &'a [String],
    /// The starter chose `picked`; else they are its defaults.
    pub named: bool,
    /// A schedule's run: nobody is there to choose again. A connection that
    /// reaches none of its repositories is left out with a note, not refused.
    pub unattended: bool,
    pub ask: Option<&'a Ask>,
}

fn shown(c: &Credential) -> &str {
    crate::scope::untagged(&c.name)
}

fn owner(repo: &str) -> &str {
    repo.split('/').next().unwrap_or_default()
}

fn on_owner(repo: &str, account_name: &str) -> bool {
    owner(repo).eq_ignore_ascii_case(account_name)
}

fn on(c: &Credential, account_name: &str) -> bool {
    account(c).eq_ignore_ascii_case(account_name)
}

/// The [`Plan`] for a sandbox that starts as `s` says, by someone who sees
/// the credentials `mine`.
pub fn plan(mine: &[Credential], s: Start) -> Result<Plan, String> {
    let picked = |c: &Credential| s.picked.contains(&c.name);
    let ask = s.ask.cloned().unwrap_or_default();
    ask.access.check()?;
    let more = ask
        .repos
        .iter()
        .map(|r| repo(r))
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Plan::default();

    // The repositories it is for.
    let on_git = s
        .projects
        .iter()
        .any(|p| matches!(p, ProjectSource::Git { .. }))
        || s.resume.is_some();
    let mut repos: Vec<String> = s
        .projects
        .iter()
        .filter_map(|p| match p {
            ProjectSource::Git { url, .. } => crate::projects::github_repo(url),
            ProjectSource::Empty { .. } => None,
        })
        .chain(
            s.resume
                .and_then(|r| r.github.as_deref())
                .and_then(|r| repo(r).ok()),
        )
        .chain(more.iter().cloned())
        .collect();
    repos.sort_by_key(|r| r.to_ascii_lowercase());
    repos.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    // It starts on none: there is nothing to limit it to.
    let blank = !on_git && more.is_empty();

    // Which connections it is about.
    let apps = || mine.iter().filter(|c| is_app(c) && !is_exact(c));
    // Those its owner did not set apart (`--as`): one of these is named.
    let main = || apps().filter(|c| c.oauth.as_ref().is_some_and(|o| !o.github_copy));
    let mut open: Vec<&Credential> = apps().filter(|c| picked(c)).collect();
    if !s.named && !open.is_empty() && !blank {
        // The default took one account for the variable; the agent's
        // repositories say which of those that are on it needs.
        open = apps().filter(|c| c.granted_by_default()).collect();
    }
    if s.ask.is_some() {
        // Beside what is asked for here, these would reach more.
        if let Some(c) = mine
            .iter()
            .filter(|c| s.named && picked(c) && is_github(c))
            .find(|c| !open.iter().any(|o| o.name == c.name))
        {
            return Err(match is_app(c) {
                true => format!(
                    "{} has limits of its own: leave it out to choose what the agent may do on GitHub here",
                    shown(c)
                ),
                false => format!(
                    "{} is a token of its own, which reaches whatever it was made for: leave it out to choose what the agent may do on GitHub",
                    shown(c)
                ),
            });
        }
        // Asked for by what it may do, not by name: the connection of each
        // repository's account. With one named, only for those named too.
        let wanted = match s.named && !open.is_empty() {
            true => &more,
            false => &repos,
        };
        let owners: BTreeSet<String> = wanted
            .iter()
            .map(|r| owner(r).to_ascii_lowercase())
            .collect();
        for a in &owners {
            if open.iter().any(|c| on(c, a)) {
                continue;
            }
            match main().find(|c| on(c, a)) {
                Some(c) => open.push(c),
                None if more.iter().any(|r| on_owner(r, a)) => return Err(no_connection(a)),
                None => {}
            }
        }
        if open.is_empty() && (blank || ask.all_repos) {
            open = main().collect();
            if open.len() > 1 {
                let names: Vec<&str> = open.iter().map(|c| shown(c)).collect();
                return Err(format!(
                    "there are several GitHub connections ({}): name one with --cred",
                    names.join(", ")
                ));
            }
        }
        if open.is_empty() {
            return Err(match owners.first() {
                Some(a) => no_connection(a),
                None if apps().next().is_none() => {
                    "GitHub is not connected: connect it in Settings > Connectors".into()
                }
                None => "none of this agent's repositories are on GitHub: name one with --github-repo OWNER/NAME".into(),
            });
        }
    }
    if open.is_empty() {
        return Ok(out);
    }

    // Of the agent's repositories, those of `c`'s account it may reach.
    let own = |c: &Credential| -> Vec<String> {
        let most = limits(c);
        repos
            .iter()
            .filter_map(|r| r.split_once('/'))
            .filter(|(o, name)| on(c, o) && most.has(name))
            .map(|(_, name)| name.to_owned())
            .collect()
    };
    if !s.named {
        // Nobody chose: one connection for each account, the one that
        // reaches most of the repositories, and rather its first one than
        // one its owner set apart (for workflow files, say).
        let rank = |c: &Credential| {
            let copy = c.oauth.as_ref().is_some_and(|o| o.github_copy);
            (own(c).len(), !copy)
        };
        let mut one: Vec<&Credential> = Vec::new();
        for c in open {
            match one.iter_mut().find(|o| on(c, account(o))) {
                Some(o) if rank(c) > rank(o) => *o = c,
                Some(_) => {}
                None => one.push(c),
            }
        }
        open = one;
    }
    let any_own = open.iter().any(|c| !own(c).is_empty());
    let mut left: Vec<&Credential> = Vec::new();
    for c in &open {
        let most = limits(c);
        let own = own(c);
        let chosen = s.named && picked(c);
        if let Some(r) = more.iter().find(|r| {
            on(c, owner(r))
                && !own
                    .iter()
                    .any(|n| r[owner(r).len() + 1..].eq_ignore_ascii_case(n))
        }) {
            return Err(format!(
                "{} is limited to {}: change that with dine connect github limit to reach {r}",
                shown(c),
                most.describe_repos(account(c))
            ));
        }
        let everything = blank || (ask.all_repos && (chosen || !own.is_empty() || !any_own));
        if !everything && own.is_empty() {
            // It starts on other people's repositories, whose code could
            // tell it anything: no reason to reach all of these.
            if chosen && !s.unattended {
                return Err(format!(
                    "none of this agent's repositories are among those {} reaches ({}): name one it may use with --github-repo OWNER/NAME, give it all of them with --github-all-repos, or leave {} out",
                    shown(c),
                    match most.repositories.is_empty() {
                        true => format!("{}'s", account(c)),
                        false => most.describe_repos(account(c)),
                    },
                    shown(c)
                ));
            }
            left.push(c);
            continue;
        }
        let permissions = ask.access.of(&most.permissions).map_err(|e| {
            let how = match &ask.access {
                Access::Custom { permissions }
                    if permissions.contains_key(WORKFLOWS)
                        && !most.permissions.contains_key(WORKFLOWS) =>
                {
                    "; allow workflow files on a connection with dine connect github limit --workflows"
                }
                _ => "",
            };
            format!("{}: {e}{how}", shown(c))
        })?;
        if permissions.is_empty() {
            return Err(format!("{} may read nothing", shown(c)));
        }
        if everything && permissions == most.permissions {
            if blank && !ask.all_repos {
                out.notes.push(format!(
                    "This agent starts on no repository, so {} reaches {}. Limit it with --github-repo OWNER/NAME.",
                    shown(c),
                    most.describe_repos(account(c))
                ));
            }
            out.whole.push(c.name.clone());
        } else {
            out.parts.push(Part {
                from: c.name.clone(),
                limits: Limits {
                    repositories: match everything {
                        true => most.repositories,
                        false => own,
                    },
                    permissions,
                },
            });
        }
    }
    let gets = !out.parts.is_empty() || !out.whole.is_empty();
    if s.ask.is_some() && !gets && !s.unattended {
        return Err(format!(
            "none of this agent's repositories are among those {} reaches: name one it may use with --github-repo OWNER/NAME",
            left.iter()
                .map(|c| shown(c))
                .collect::<Vec<_>>()
                .join(" and ")
        ));
    }

    // What it does not get of what it would have. By default a sandbox gets
    // one GitHub sign-in for each account, and this decided which.
    out.drop = mine
        .iter()
        .filter(|c| is_github(c) && !out.whole.contains(&c.name))
        .filter(|c| match s.named {
            true => open.iter().any(|o| o.name == c.name) && picked(c),
            false => true,
        })
        .map(|c| c.name.clone())
        .collect();
    if !s.named {
        let others: Vec<&str> = mine
            .iter()
            .filter(|c| is_github(c) && c.granted_by_default())
            .filter(|c| !open.iter().any(|o| o.name == c.name))
            .map(shown)
            .collect();
        if gets && !others.is_empty() {
            out.notes.push(format!(
                "{} {} left out: this agent's GitHub access is what its repositories need. Choose with --cred.",
                others.join(", "),
                if others.len() == 1 { "was" } else { "were" }
            ));
        }
    }
    if (s.named || !gets) && !left.is_empty() {
        let names: Vec<&str> = left.iter().map(|c| shown(c)).collect();
        out.notes.push(format!(
            "Started without {}: none of this agent's repositories are among its own. Name one it may use with --github-repo OWNER/NAME, or give it all with --github-all-repos.",
            names.join(", ")
        ));
    }
    Ok(out)
}

fn no_connection(account: &str) -> String {
    format!(
        "no GitHub connection reaches {account}: install dine's GitHub App on it in Settings > Connectors"
    )
}

/// The default credentials `defaults` of a sandbox that one holding
/// `parent` starts, with the parent's part in place of a GitHub App
/// connection that is on by default: what it holds itself, it may hand on.
/// (`delegate::child_policy` then takes away what the parent does not hold.)
pub fn hand_down(
    known: &[Credential],
    parent: &[String],
    mut defaults: Vec<String>,
) -> Vec<String> {
    for p in known.iter().filter(|c| parent.contains(&c.name)) {
        let from_default = part_of(p).is_some_and(|from| {
            known
                .iter()
                .any(|c| c.name == from && c.granted_by_default())
        });
        if from_default && !defaults.contains(&p.name) {
            defaults.push(p.name.clone());
        }
    }
    defaults
}

#[cfg(test)]
#[path = "github_limit_tests.rs"]
mod tests;
