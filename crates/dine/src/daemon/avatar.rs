//! `Avatar` and `UserAvatar`: a person's picture, from their sign-in or
//! GitHub, fetched by dined and remembered so the app's reloads do not each
//! reach a third party.

use super::Daemon;
use crate::authz::Principal;
use crate::avatar::{Found, Pictures, github_credential};
use crate::scope::Scope;
use dine_proto::Response;
use dine_proto::profile::normalize_email;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const HIT: Duration = Duration::from_secs(3600);
const MISS: Duration = Duration::from_secs(300);
const MAX_ENTRIES: usize = 256;

pub struct Cache {
    pictures: Pictures,
    entries: Mutex<HashMap<String, (Instant, Option<Found>)>>,
}

impl Cache {
    pub fn new(github: crate::github_api::Client) -> anyhow::Result<Cache> {
        Ok(Cache {
            pictures: Pictures::new(crate::push::http_client()?, github),
            entries: Mutex::default(),
        })
    }
}

impl Daemon {
    /// The asker's own avatar, and the GitHub account a GitHub one is from.
    pub(super) async fn avatar(&self, p: &Principal) -> anyhow::Result<Response> {
        self.avatar_of(p.email().as_deref(), &self.scope_of(p), true)
            .await
    }

    /// A listed person's avatar: the picture only. Nobody else has one.
    pub(super) async fn user_avatar(&self, p: &Principal, email: &str) -> anyhow::Result<Response> {
        let email = normalize_email(email)?;
        if p.email().as_deref() == Some(email.as_str()) {
            return self.avatar(p).await;
        }
        let Some(role) = self.profile().users.get(&email).copied() else {
            return Ok(Response::Avatar {
                login: None,
                image: None,
                source: None,
            });
        };
        let scope = self.scope_of(&Principal::User {
            email: email.clone(),
            role,
        });
        self.avatar_of(Some(&email), &scope, false).await
    }

    /// `who`'s avatar, using only the GitHub credential `scope` may see.
    async fn avatar_of(
        &self,
        who: Option<&str>,
        scope: &Scope,
        with_login: bool,
    ) -> anyhow::Result<Response> {
        let profile = self.profile();
        let signin = who.and_then(|e| profile.pictures.get(e)).cloned();
        let chosen = who.and_then(|e| profile.github.get(e)).cloned();
        let git_email = profile.identity_for(who).email;
        let creds = self.vault.list()?;
        let cred = github_credential(&creds, scope);
        // What the answer depends on, never the token itself.
        let key = format!(
            "{}|{}|{}|{}|{}",
            who.unwrap_or(""),
            signin.as_deref().unwrap_or(""),
            chosen.as_deref().unwrap_or(""),
            git_email.as_deref().unwrap_or(""),
            cred.map_or(String::new(), |c| format!(
                "{}@{}",
                c.name,
                self.vault.added(&c.name)
            )),
        );
        let cache = &self.avatars;
        let cached = {
            let e = cache.entries.lock().unwrap();
            e.get(&key)
                .filter(|(at, a)| at.elapsed() < if a.is_some() { HIT } else { MISS })
                .map(|(_, a)| a.clone())
        };
        let found = match cached {
            Some(a) => a,
            None => {
                let a = cache
                    .pictures
                    .find(
                        signin.as_deref(),
                        chosen.as_deref(),
                        cred.map(|c| (c.name.as_str(), c.value.as_str())),
                        git_email.as_deref(),
                    )
                    .await;
                let mut e = cache.entries.lock().unwrap();
                if e.len() >= MAX_ENTRIES {
                    e.clear();
                }
                e.insert(key, (Instant::now(), a.clone()));
                a
            }
        };
        Ok(match found {
            Some(f) => Response::Avatar {
                login: f.login.filter(|_| with_login),
                image: Some(f.image),
                source: Some(f.source),
            },
            None => Response::Avatar {
                login: None,
                image: None,
                source: None,
            },
        })
    }
}
