//! What an agent may do on GitHub through the fleet's GitHub App: in which
//! repositories, and with which of the app's permissions. GitHub itself
//! holds the agent to it: the control plane asks for a token limited so
//! (`POST /app/installations/{id}/access_tokens` with `repositories` and
//! `permissions`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How much a token may do with one permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Read,
    Write,
}

impl Level {
    /// As GitHub's API spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Read => "read",
            Level::Write => "write",
        }
    }
}

/// Permissions by GitHub's names. `metadata: read` is on every token and
/// never listed.
pub type Permissions = BTreeMap<String, Level>;

/// One of the permissions the fleet's GitHub App asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permission {
    /// GitHub's name for it in a manifest and a token request.
    pub id: &'static str,
    /// In plain words.
    pub name: &'static str,
    /// The least GitHub has for it: workflow files are only ever written.
    pub least: Level,
    /// The most the app itself may do.
    pub most: Level,
}

/// Every permission the fleet's app asks for besides `metadata`: what
/// agents do with a repository (clone, push, pull requests, issues, CI
/// results), and workflow files.
pub const PERMISSIONS: &[Permission] = &[
    Permission {
        id: "contents",
        name: "Code",
        least: Level::Read,
        most: Level::Write,
    },
    Permission {
        id: "pull_requests",
        name: "Pull requests",
        least: Level::Read,
        most: Level::Write,
    },
    Permission {
        id: "issues",
        name: "Issues",
        least: Level::Read,
        most: Level::Write,
    },
    Permission {
        id: "actions",
        name: "Actions runs",
        least: Level::Read,
        most: Level::Read,
    },
    Permission {
        id: "checks",
        name: "Checks",
        least: Level::Read,
        most: Level::Read,
    },
    Permission {
        id: WORKFLOWS,
        name: "Workflow files",
        least: Level::Write,
        most: Level::Write,
    },
];

/// Changing files under `.github/workflows/`. A pushed workflow runs with
/// the repository's Actions secrets, so no connection has it until its
/// owner allows it.
pub const WORKFLOWS: &str = "workflows";

/// The most repositories GitHub limits one token to.
pub const MAX_REPOS: usize = 500;

/// All a connection's tokens may do: everything the app may, and workflow
/// files only with `workflows`.
pub fn all(workflows: bool) -> Permissions {
    PERMISSIONS
        .iter()
        .filter(|p| workflows || p.id != WORKFLOWS)
        .map(|p| (p.id.to_owned(), p.most))
        .collect()
}

/// "Full access", "Read-only" or "Code: write, Issues: read".
pub fn describe(p: &Permissions) -> String {
    if *p == all(true) {
        return "Full access, workflow files too".into();
    }
    if *p == all(false) {
        return "Full access".into();
    }
    if Access::Read.of(&all(false)).is_ok_and(|r| r == *p) {
        return "Read-only".into();
    }
    PERMISSIONS
        .iter()
        .filter_map(|k| Some(format!("{}: {}", k.name, p.get(k.id)?.as_str())))
        .collect::<Vec<_>>()
        .join(", ")
}

/// How much an agent may do in the repositories it is given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "level", rename_all = "snake_case")]
pub enum Access {
    /// All the connection may do.
    #[default]
    Full,
    /// Reads everything the connection may read, and changes nothing.
    Read,
    /// Only these permissions, by GitHub's names.
    Custom { permissions: Permissions },
}

impl Access {
    /// Why it cannot be asked for of any connection, if it cannot.
    pub fn check(&self) -> Result<(), String> {
        let Access::Custom { permissions } = self else {
            return Ok(());
        };
        if permissions.is_empty() {
            return Err("custom GitHub access needs at least one permission".into());
        }
        for (id, level) in permissions {
            let p = PERMISSIONS.iter().find(|p| p.id == id).ok_or_else(|| {
                let known: Vec<&str> = PERMISSIONS.iter().map(|p| p.id).collect();
                format!(
                    "{id:?} is not a permission of dine's GitHub App; it has {}",
                    known.join(", ")
                )
            })?;
            if *level > p.most {
                return Err(format!(
                    "dine's GitHub App may only {} {id}",
                    p.most.as_str()
                ));
            }
            if *level < p.least {
                return Err(format!(
                    "GitHub has no {} access to {id}, only {}",
                    level.as_str(),
                    p.least.as_str()
                ));
            }
        }
        Ok(())
    }

    /// The permissions this is on a connection that has `held`: never more
    /// than those. Naming one the connection does not have is an error.
    pub fn of(&self, held: &Permissions) -> Result<Permissions, String> {
        self.check()?;
        Ok(match self {
            Access::Full => held.clone(),
            Access::Read => held
                .keys()
                .filter(|id| {
                    PERMISSIONS
                        .iter()
                        .any(|p| p.id == *id && p.least == Level::Read)
                })
                .map(|id| (id.clone(), Level::Read))
                .collect(),
            Access::Custom { permissions } => {
                for (id, level) in permissions {
                    if held.get(id).is_none_or(|h| h < level) {
                        return Err(match held.get(id) {
                            Some(h) => format!("it may only {} {id}", h.as_str()),
                            None => format!("it may not {} {id}", level.as_str()),
                        });
                    }
                }
                permissions.clone()
            }
        })
    }

    /// One word for it, as `--github` takes it.
    pub fn word(&self) -> &'static str {
        match self {
            Access::Full => "full",
            Access::Read => "read",
            Access::Custom { .. } => "custom",
        }
    }

    pub fn is_full(&self) -> bool {
        *self == Access::Full
    }
}

impl std::str::FromStr for Access {
    type Err = String;

    /// `full`, `read`, or `contents=write,issues=read`.
    fn from_str(s: &str) -> Result<Self, String> {
        let a = match s.trim() {
            "full" => Access::Full,
            "read" | "read-only" => Access::Read,
            list => {
                let mut permissions = Permissions::new();
                for item in list.split(',').map(str::trim).filter(|i| !i.is_empty()) {
                    let (id, level) = item.split_once('=').ok_or_else(|| {
                        format!("{item:?} is not full, read, or PERMISSION=read|write")
                    })?;
                    let level = match level.trim() {
                        "read" => Level::Read,
                        "write" => Level::Write,
                        other => return Err(format!("{other:?} is not read or write")),
                    };
                    if permissions.insert(id.trim().to_owned(), level).is_some() {
                        return Err(format!("{} is given twice", id.trim()));
                    }
                }
                Access::Custom { permissions }
            }
        };
        a.check()?;
        Ok(a)
    }
}

/// What New agent asks for on GitHub, besides the credentials it names.
/// Without it, a GitHub App connection a new agent gets is limited to the
/// repositories it starts on, with all the connection may do there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    #[serde(default)]
    pub access: Access,
    /// Repositories ("owner/name") besides those it starts on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// Every repository the connection reaches, not only its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_repos: bool,
}

/// What the tokens of a GitHub App connection reach, as clients show it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reach {
    /// "owner/name"; empty: every repository the app is installed on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    pub permissions: Permissions,
    /// dine made it for the agents that start on `repos`: a part of the
    /// connection with this id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_of: Option<String>,
    /// An agent given it gets it as it is. Otherwise a new agent gets the
    /// part of it that reaches its own repositories.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exact: bool,
}

/// What becomes of the GitHub credentials a new sandbox was to get, by
/// vault name: what to give besides, and what not to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Swap {
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub drop: Vec<String>,
    /// One plain sentence each, for the starter.
    #[serde(default)]
    pub notes: Vec<String>,
}

impl Swap {
    /// `picked` with it done.
    pub fn apply(&self, picked: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut out: Vec<String> = picked
            .into_iter()
            .filter(|c| !self.drop.contains(c))
            .collect();
        for c in &self.add {
            if !out.contains(c) {
                out.push(c.clone());
            }
        }
        out
    }
}

/// "owner/name" from that or a https://github.com address of it.
pub fn repo(s: &str) -> Result<String, String> {
    let bad = || format!("{s:?} is not a GitHub repository like owner/name");
    let rest = s.trim();
    let rest = rest.strip_prefix("https://github.com/").unwrap_or(rest);
    let (owner, name) = rest.trim_end_matches('/').split_once('/').ok_or_else(bad)?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    let owner_ok = !owner.is_empty()
        && owner.len() <= 39
        && !owner.starts_with('-')
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    match owner_ok && repo_name(name) {
        true => Ok(format!("{owner}/{name}")),
        false => Err(bad()),
    }
}

/// Whether `name` can be a repository's name on GitHub, without its owner.
pub fn repo_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
