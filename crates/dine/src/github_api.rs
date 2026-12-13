//! dine's one way to GitHub's API with a person's token. Every call dine
//! makes with one counts against that person's hourly limit (5,000 REST
//! calls, and 5,000 GraphQL points), which their agents and own tools share,
//! so everything here is about asking less:
//!
//! - each call is counted by what asked for it and with which credential
//!   ([`Client::usage`]), so "where did the limit go" has an answer;
//! - a GET can name the ETag of the answer it has: GitHub then answers 304
//!   when nothing changed, and a 304 does not count against the limit;
//! - [`Client::get_cached`] keeps small answers, reuses a young one, asks
//!   again with its ETag otherwise, and asks once for many waiting at once;
//! - when GitHub says the limit is used up, or nearly ([`LOW_REMAINING`]),
//!   no call goes out for that credential until it resets: the call answers
//!   429 as GitHub would, without reaching it.
//!
//! The GitHub App's own calls (`crate::github_app`) are made as the app,
//! not with a person's token, and are not here.

use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// GitHub's API.
pub const API: &str = "https://api.github.com";
/// Below this many calls left in the hour, dine makes none until the reset,
/// leaving the rest to the person's agents and tools. A smaller hourly
/// limit (60 without a token) is held at the same share of it (`low`).
pub const LOW_REMAINING: u64 = 250;
/// The 5,000 calls a token gets in an hour, of which `LOW_REMAINING` is kept.
const TOKEN_LIMIT: u64 = 5000;

/// Calls left below which dine holds its own, for an hourly `limit`.
fn low(limit: Option<u64>) -> u64 {
    limit.map_or(LOW_REMAINING, |l| {
        LOW_REMAINING.min(l * LOW_REMAINING / TOKEN_LIMIT)
    })
}
/// The largest answer read.
const MAX_BODY: usize = 16 << 20;
/// Answers kept by [`Client::get_cached`].
const MAX_CACHED: usize = 256;
/// Calls remembered for [`Client::usage`].
const MAX_CALLS: usize = 50_000;
const HOUR_MS: u64 = 3600 * 1000;

/// What asked GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// The New agent screen's repository list.
    RepoList,
    /// One repository the list does not hold yet.
    RepoLookup,
    /// Whose a credential is, and whether it still works.
    Identity,
    /// A person's GitHub picture.
    Avatar,
    /// The GitHub section's feed (GraphQL).
    PrFeed,
    /// One pull request in full (GraphQL).
    PrDetail,
    /// The limit itself (`/rate_limit`, which costs nothing).
    RateLimit,
    /// The self-update's check for a new build, and its downloads.
    Update,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::RepoList => "repo-list",
            Source::RepoLookup => "repo-lookup",
            Source::Identity => "identity",
            Source::Avatar => "avatar",
            Source::PrFeed => "pr-feed",
            Source::PrDetail => "pr-detail",
            Source::RateLimit => "rate-limit",
            Source::Update => "update",
        }
    }
}

/// What GitHub's rate-limit headers said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rate {
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
    pub used: Option<u64>,
    /// Unix seconds.
    pub reset: Option<u64>,
    /// Seconds.
    pub retry_after: Option<u64>,
    /// "core", "graphql", "search", ...
    pub resource: Option<String>,
}

/// One answer, from GitHub or held back here.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub body: String,
    pub etag: Option<String>,
    /// The `Link` header.
    pub link: String,
    /// The token's scopes (`x-oauth-scopes`).
    pub scopes: Option<String>,
    /// When the token expires (`github-authentication-token-expiration`).
    pub expires: Option<String>,
    pub rate: Rate,
    /// Answered here, without reaching GitHub.
    pub local: bool,
}

/// Calls in the last hour from one source with one credential.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Use {
    pub source: String,
    pub credential: String,
    /// Requests that reached GitHub.
    pub calls: u64,
    /// Of those, answered 304: free.
    pub not_modified: u64,
    /// Held back because the limit was used up.
    pub held: u64,
}

enum Sent {
    /// Not sent: the limit is held. What answers instead.
    Held(Reply),
    /// GitHub's answer: what its head said, and the response to read.
    Got(Reply, reqwest::Response),
}

struct Call {
    at_ms: u64,
    source: Source,
    cred: String,
    /// 0: held back.
    status: u16,
}

struct Cached {
    at_ms: u64,
    reply: Reply,
}

#[derive(Default)]
struct State {
    calls: VecDeque<Call>,
    /// The last rate headers seen, by credential and resource.
    rates: HashMap<(String, String), Rate>,
    /// No call until (Unix seconds), by credential and resource.
    held: HashMap<(String, String), u64>,
    cache: HashMap<String, Cached>,
    /// One ask at a time per cached question.
    asking: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
    state: Arc<Mutex<State>>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A short, one-way name for a token: cache keys never hold the token.
fn token_key(token: Option<&str>) -> String {
    use sha2::Digest;
    match token {
        Some(t) => data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(t.as_bytes())[..12]),
        None => "-".into(),
    }
}

/// A path on GitHub's API: starts with one `/`, names no other host.
fn plain_path(path: &str) -> anyhow::Result<&str> {
    if !path.starts_with('/') || path.starts_with("//") || path.contains(['\\', '\r', '\n', '#']) {
        anyhow::bail!("{path:?} is not a path on GitHub's API");
    }
    Ok(path)
}

/// The path of `url` when it is on GitHub's API (as a `Link` header names
/// the next page), so a token is never sent to another host.
pub fn path_of(url: &str) -> Option<String> {
    let rest = url.strip_prefix(API)?;
    plain_path(rest).ok().map(str::to_owned)
}

impl Client {
    /// A client for GitHub's API: [`API`], or `DINE_GITHUB_API` (tests).
    pub fn new(http: reqwest::Client) -> Client {
        Client::with_base(http, &crate::github_app::api())
    }

    pub fn with_base(http: reqwest::Client, base: &str) -> Client {
        Client {
            http,
            base: base.trim_end_matches('/').to_owned(),
            state: Arc::default(),
        }
    }

    /// This client's counts and holds, asking `base` with `http` instead
    /// (the self-update's own timeouts and redirects, its configured API).
    pub fn with_http(&self, http: reqwest::Client, base: &str) -> Client {
        Client {
            http,
            base: base.trim_end_matches('/').to_owned(),
            state: self.state.clone(),
        }
    }

    /// The path of `url` when it is on this client's API.
    pub fn path_in(&self, url: &str) -> Option<String> {
        let rest = url.strip_prefix(&self.base)?;
        plain_path(rest).ok().map(str::to_owned)
    }

    /// A release asset's bytes (GitHub redirects to its file host, which
    /// the token never goes to), refused past `max` bytes.
    pub async fn download(
        &self,
        source: Source,
        cred: &str,
        token: Option<&str>,
        path: &str,
        max: usize,
    ) -> anyhow::Result<(u16, Vec<u8>)> {
        let path = plain_path(path)?;
        let mut r = self
            .http
            .get(format!("{}{path}", self.base))
            .header("accept", "application/octet-stream")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "dine");
        if let Some(t) = token {
            r = r.bearer_auth(t);
        }
        match self.request(source, cred, "core", r).await? {
            Sent::Held(reply) => Ok((reply.status, Vec::new())),
            Sent::Got(meta, resp) => {
                let bytes = crate::avatar::capped(resp, max).await.ok_or_else(|| {
                    anyhow::anyhow!("the download is cut off or larger than {max} bytes")
                })?;
                Ok((meta.status, bytes))
            }
        }
    }

    /// GET `path`; with `etag`, GitHub answers 304 if nothing changed.
    pub async fn get(
        &self,
        source: Source,
        cred: &str,
        token: Option<&str>,
        path: &str,
        etag: Option<&str>,
    ) -> anyhow::Result<Reply> {
        let path = plain_path(path)?;
        let mut r = self
            .http
            .get(format!("{}{path}", self.base))
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "dine");
        if let Some(t) = token {
            r = r.bearer_auth(t);
        }
        if let Some(e) = etag {
            r = r.header("if-none-match", e);
        }
        self.send(source, cred, "core", r).await
    }

    /// POSTs one GraphQL request body (`query` and `variables`).
    pub async fn graphql(
        &self,
        source: Source,
        cred: &str,
        token: &str,
        body: &Value,
    ) -> anyhow::Result<Reply> {
        let r = self
            .http
            .post(format!("{}/graphql", self.base))
            .bearer_auth(token)
            .header("user-agent", "dine")
            .header("content-type", "application/json")
            .body(serde_json::to_vec(body)?);
        self.send(source, cred, "graphql", r).await
    }

    /// GET `path`, answered from what was kept when younger than `max_age`;
    /// else asked again with its ETag. A question asked while the same one
    /// is on its way waits for that answer. Only good answers are kept.
    pub async fn get_cached(
        &self,
        source: Source,
        cred: &str,
        token: Option<&str>,
        path: &str,
        max_age: Duration,
    ) -> anyhow::Result<Reply> {
        let key = format!("{}|{path}", token_key(token));
        let lock = {
            let mut s = self.state.lock().unwrap();
            s.asking.entry(key.clone()).or_default().clone()
        };
        let _one = lock.lock().await;
        let (young, etag) = {
            let s = self.state.lock().unwrap();
            match s.cache.get(&key) {
                Some(c) if now_ms().saturating_sub(c.at_ms) < max_age.as_millis() as u64 => {
                    (Some(c.reply.clone()), None)
                }
                Some(c) => (None, c.reply.etag.clone()),
                None => (None, None),
            }
        };
        if let Some(mut r) = young {
            r.local = true;
            return Ok(r);
        }
        let got = self.get(source, cred, token, path, etag.as_deref()).await?;
        let mut s = self.state.lock().unwrap();
        let kept = match got.status {
            304 => s.cache.get(&key).map(|c| Reply {
                rate: got.rate.clone(),
                ..c.reply.clone()
            }),
            200 => Some(got.clone()),
            // Held back or refused: the kept answer, if any, says more.
            _ if got.local => s.cache.get(&key).map(|c| c.reply.clone()),
            _ => None,
        };
        match kept {
            Some(reply) => {
                if s.cache.len() >= MAX_CACHED && !s.cache.contains_key(&key) {
                    s.cache.clear();
                    s.asking.retain(|_, l| Arc::strong_count(l) > 1);
                }
                if !reply.local || got.status == 304 {
                    s.cache.insert(
                        key,
                        Cached {
                            at_ms: now_ms(),
                            reply: Reply {
                                status: 200,
                                local: false,
                                ..reply.clone()
                            },
                        },
                    );
                }
                Ok(Reply {
                    status: 200,
                    local: got.local || got.status == 304,
                    ..reply
                })
            }
            None => Ok(got),
        }
    }

    async fn send(
        &self,
        source: Source,
        cred: &str,
        resource: &str,
        r: reqwest::RequestBuilder,
    ) -> anyhow::Result<Reply> {
        match self.request(source, cred, resource, r).await? {
            Sent::Held(reply) => Ok(reply),
            Sent::Got(meta, resp) => {
                let body = match crate::avatar::capped(resp, MAX_BODY).await {
                    Some(b) => String::from_utf8_lossy(&b).into_owned(),
                    None => anyhow::bail!("GitHub's answer was cut off or too long"),
                };
                Ok(Reply { body, ..meta })
            }
        }
    }

    /// Sends `r` unless `cred`'s `resource` limit is held; counts it, and
    /// reads what GitHub's headers say. The body is the caller's to read.
    async fn request(
        &self,
        source: Source,
        cred: &str,
        resource: &str,
        r: reqwest::RequestBuilder,
    ) -> anyhow::Result<Sent> {
        let now = now_ms();
        let hold = (cred.to_owned(), resource.to_owned());
        let held = {
            let mut s = self.state.lock().unwrap();
            match s.held.get(&hold).copied().filter(|u| u * 1000 > now) {
                Some(until) => {
                    record(&mut s, now, source, cred, 0);
                    Some(until)
                }
                None => None,
            }
        };
        if let Some(until) = held {
            return Ok(Sent::Held(Reply {
                status: 429,
                body:
                    r#"{"message":"dine holds its own GitHub calls until the hourly limit resets"}"#
                        .into(),
                etag: None,
                link: String::new(),
                scopes: None,
                expires: None,
                rate: Rate {
                    reset: Some(until),
                    retry_after: Some((until * 1000).saturating_sub(now).div_ceil(1000)),
                    remaining: Some(0),
                    resource: Some(resource.into()),
                    ..Rate::default()
                },
                local: true,
            }));
        }
        let resp = r.send().await;
        let status = resp.as_ref().map(|r| r.status().as_u16()).unwrap_or(0);
        {
            let mut s = self.state.lock().unwrap();
            // A call that never got an answer still may have counted.
            record(&mut s, now, source, cred, status.max(1));
        }
        let resp = resp?;
        let header = |n: &str| {
            resp.headers()
                .get(n)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let num = |n: &str| header(n).and_then(|v| v.parse::<u64>().ok());
        let rate = Rate {
            limit: num("x-ratelimit-limit"),
            remaining: num("x-ratelimit-remaining"),
            used: num("x-ratelimit-used"),
            reset: num("x-ratelimit-reset"),
            retry_after: num("retry-after"),
            resource: header("x-ratelimit-resource"),
        };
        let meta = Reply {
            status,
            body: String::new(),
            etag: header("etag"),
            link: header("link").unwrap_or_default(),
            scopes: header("x-oauth-scopes"),
            expires: header("github-authentication-token-expiration"),
            rate: rate.clone(),
            local: false,
        };
        let now_s = now / 1000;
        let until = match (status, rate.retry_after, rate.remaining) {
            (403 | 429, Some(s), _) => Some(now_s + s),
            (403 | 429, None, Some(0)) => Some(rate.reset.unwrap_or(now_s + 60)),
            (_, _, Some(n)) if n < low(rate.limit) => rate.reset,
            _ => None,
        };
        let mut s = self.state.lock().unwrap();
        if rate.remaining.is_some() {
            s.rates.insert(hold.clone(), rate);
        }
        match until {
            Some(u) => {
                tracing::warn!(
                    "GitHub's limit for {cred} ({resource}) is used up or nearly: dine holds its own calls for {}s",
                    u.saturating_sub(now_s)
                );
                s.held.insert(hold, u);
            }
            None => {
                s.held.remove(&hold);
            }
        }
        Ok(Sent::Got(meta, resp))
    }

    /// The calls of the last hour, by source and credential.
    pub fn usage(&self) -> Vec<Use> {
        let mut s = self.state.lock().unwrap();
        prune(&mut s, now_ms());
        let mut by: HashMap<(Source, String), Use> = HashMap::new();
        for c in &s.calls {
            let u = by.entry((c.source, c.cred.clone())).or_insert_with(|| Use {
                source: c.source.name().into(),
                credential: c.cred.clone(),
                calls: 0,
                not_modified: 0,
                held: 0,
            });
            match c.status {
                0 => u.held += 1,
                304 => {
                    u.calls += 1;
                    u.not_modified += 1;
                }
                _ => u.calls += 1,
            }
        }
        let mut out: Vec<Use> = by.into_values().collect();
        out.sort_by(|a, b| (&a.credential, &a.source).cmp(&(&b.credential, &b.source)));
        out
    }

    /// The last REST limit GitHub named for `cred`.
    pub fn rate(&self, cred: &str) -> Option<Rate> {
        let s = self.state.lock().unwrap();
        s.rates.get(&(cred.to_owned(), "core".to_owned())).cloned()
    }

    /// The token's limits now, from `/rate_limit`, which GitHub does not
    /// count against them: `resources.core` and `resources.graphql`.
    pub async fn rate_limit(&self, cred: &str, token: &str) -> anyhow::Result<Value> {
        let r = self
            .http
            .get(format!("{}/rate_limit", self.base))
            .bearer_auth(token)
            .header("accept", "application/vnd.github+json")
            .header("user-agent", "dine");
        let r = self.send(Source::RateLimit, cred, "rate_limit", r).await?;
        if r.status != 200 {
            anyhow::bail!("GitHub answered {} for the rate limit", r.status);
        }
        Ok(serde_json::from_str::<Value>(&r.body)?["resources"].clone())
    }
}

fn prune(s: &mut State, now: u64) {
    while s
        .calls
        .front()
        .is_some_and(|c| now.saturating_sub(c.at_ms) >= HOUR_MS)
        || s.calls.len() > MAX_CALLS
    {
        s.calls.pop_front();
    }
}

fn record(s: &mut State, now: u64, source: Source, cred: &str, status: u16) {
    s.calls.push_back(Call {
        at_ms: now,
        source,
        cred: cred.to_owned(),
        status,
    });
    prune(s, now);
}

/// Each sandbox's calls to api.github.com since `since_ms`, from the
/// network audit log in `dir`.
pub fn sandbox_calls(
    dir: &std::path::Path,
    since_ms: u64,
) -> Vec<dine_proto::github_usage::SandboxCalls> {
    use dine_proto::netaudit::{Event, Phase};
    let github = |h: &str| h.eq_ignore_ascii_case("api.github.com");
    let mut by: std::collections::BTreeMap<String, (u64, u64)> = Default::default();
    crate::netlog::for_each(dir, Some(since_ms), None, |r| {
        if r.at_ms < since_ms {
            return;
        }
        let counts = match &r.ev {
            Event::Http { host, .. } if github(host) => (1, 0),
            Event::Conn {
                phase: Phase::Open,
                host: Some(host),
                ..
            } if github(host) => (0, 1),
            _ => return,
        };
        let e = by.entry(r.sandbox).or_default();
        e.0 += counts.0;
        e.1 += counts.1;
    });
    by.into_iter()
        .map(
            |(sandbox, (requests, connections))| dine_proto::github_usage::SandboxCalls {
                sandbox,
                requests,
                connections,
            },
        )
        .collect()
}
