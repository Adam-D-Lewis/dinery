//! Whose stored credentials a request may see and use. A signed-in person
//! sees their own, which the vault keeps under a private prefix made from
//! their email; a person with the owner role also sees the machine's
//! unprefixed ones. The owner at the machine and the fleet's devices are
//! the fleet owner: they see the unprefixed ones. A device also sees, when
//! exactly one person has the owner role, that person's own (their devices
//! act for them); the machine itself never does, since schedules and
//! delegated agents, which others can save or start, run as it. Nobody
//! ever sees, grants, checks or changes a credential under another
//! person's prefix.

use crate::authz::Principal;
use dine_proto::profile::Role;
use sha2::{Digest, Sha256};

/// The vault-name prefix of one person's credentials: `u-` and eight hex
/// digits of the SHA-256 of their (lower case) email, then `-`.
pub fn tag(email: &str) -> String {
    let h = Sha256::digest(email.trim().to_lowercase().as_bytes());
    format!("u-{}-", data_encoding::HEXLOWER.encode(&h[..4]))
}

/// Whether a vault name carries some person's prefix.
pub fn is_tagged(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() >= 11
        && name.starts_with("u-")
        && b[2..10]
            .iter()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        && b[10] == b'-'
}

/// A vault name as people know it: a person's prefix left off.
pub fn untagged(name: &str) -> &str {
    match is_tagged(name) {
        true => &name[11..],
        false => name,
    }
}

/// The longest name a person can give a credential: the vault allows 40
/// characters in all, and their prefix takes 11.
pub const MAX_OWN_NAME: usize = 29;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// The fleet owner at the machine or on a device: the unprefixed ones,
    /// and those under `owner`, the prefix of the fleet's one owner person.
    All {
        owner: Option<String>,
    },
    Person {
        email: String,
        owner: bool,
    },
}

impl Scope {
    pub fn of(p: &Principal) -> Scope {
        Scope::of_in(p, &[])
    }

    /// `p`'s scope on a machine whose people with the owner role are
    /// `owners`.
    pub fn of_in(p: &Principal, owners: &[String]) -> Scope {
        match p {
            Principal::User { email, role } => Scope::Person {
                email: email.clone(),
                owner: *role == Role::Owner,
            },
            Principal::Client(_) => Scope::device(owners),
            _ => Scope::All { owner: None },
        }
    }

    /// What the fleet's devices see: they act for the one person with the
    /// owner role, when there is exactly one.
    pub fn device(owners: &[String]) -> Scope {
        Scope::All {
            owner: match owners {
                [one] => Some(tag(one)),
                _ => None,
            },
        }
    }

    /// Whether the credential stored as `vault_name` is this scope's to see and use.
    pub fn sees(&self, vault_name: &str) -> bool {
        match self {
            Scope::All { owner } => {
                !is_tagged(vault_name) || owner.as_ref().is_some_and(|t| vault_name.starts_with(t))
            }
            Scope::Person { email, owner } => {
                vault_name.starts_with(&tag(email)) || (*owner && !is_tagged(vault_name))
            }
        }
    }

    /// The name to store a credential the scope adds, from the name it gave.
    pub fn stored_name(&self, given: &str) -> Result<String, String> {
        match self {
            // A prefixed name is a person's: never made or replaced here.
            Scope::All { .. } if is_tagged(given) => Err(format!(
                "{given} is named like a person's credential; choose another name"
            )),
            Scope::All { .. } => Ok(given.to_owned()),
            Scope::Person { email, .. } => {
                if given.len() > MAX_OWN_NAME {
                    return Err(format!(
                        "credential names are at most {MAX_OWN_NAME} characters"
                    ));
                }
                Ok(format!("{}{given}", tag(email)))
            }
        }
    }

    /// The name as its owner knows it: their prefix left off.
    pub fn shown(&self, vault_name: &str) -> String {
        match self {
            Scope::Person { email, .. } => vault_name
                .strip_prefix(&tag(email))
                .unwrap_or(vault_name)
                .to_owned(),
            Scope::All { owner: Some(t) } => vault_name
                .strip_prefix(t.as_str())
                .unwrap_or(vault_name)
                .to_owned(),
            Scope::All { owner: None } => vault_name.to_owned(),
        }
    }
}
