//! Who may move work between a sandbox and a computer that has no dine:
//! the one-time codes behind `curl -fsSL <app>/r/<code> | sh`, and the
//! terminal sign-in behind `curl -fsSL <app>/handoff | sh`, an OAuth 2.0
//! Device Authorization Grant (RFC 8628). Pure state; the clock is passed
//! in (milliseconds) so every rule is tested without waiting.
//!
//! Every secret handed out (a pack code, a device code, an access token)
//! is 256 random bits; only its SHA-256 is kept, so the tables hold
//! nothing a reader could use. The user code is short, for a person to
//! compare, and only ever approved by someone signed in to the app.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;

/// How long a pack code lasts.
pub const LINK_TTL_MS: u64 = 5 * 60 * 1000;
/// How long a terminal may wait for approval (RFC 8628 `expires_in`).
pub const DEVICE_TTL_MS: u64 = 10 * 60 * 1000;
/// How often it may ask (RFC 8628 `interval`), in seconds.
pub const INTERVAL_SECS: u64 = 5;
/// How long an access token lasts once issued: to send the work and start
/// the agent.
pub const TOKEN_TTL_MS: u64 = 30 * 60 * 1000;
/// The most codes of each kind waiting at once, fleet wide, so nobody can
/// fill the machine's memory with them.
pub const MAX_WAITING: usize = 256;
/// The most pack codes one person may hold at once.
pub const MAX_LINKS_EACH: usize = 16;
/// The most devices waiting to be approved at once (docs/pairing.md):
/// anyone who knows a machine's id may ask, so few.
pub const MAX_PAIRING: usize = 16;
/// How long an "Add a device" code lasts.
pub const INVITE_TTL_MS: u64 = 5 * 60 * 1000;
/// The most such codes waiting at once.
pub const MAX_INVITES: usize = 16;
/// The longest name a device may give itself.
pub const MAX_DEVICE_NAME: usize = 64;

/// RFC 8628 6.1: consonants only (no vowels, so no words), no look-alikes.
const USER_CODE_CHARS: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";

/// Who a code acts for: the person the sign-in proxy named when it was
/// made (whose rights are looked up again when it is used), or, with no
/// people listed, whoever reaches the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Who {
    Person(String),
    Anyone,
}

/// What a pack code brings: one project of one sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub who: Who,
    pub machine: String,
    pub workspace: String,
    pub project: Option<String>,
}

/// A device asking to join the fleet (docs/pairing.md): its key, and the
/// name it gives itself, shown to the person approving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAsk {
    pub key: String,
    pub name: String,
}

/// A device waiting to be let in, as the person approving sees it before
/// they do: its name (its own words), key and the code it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pairing {
    pub name: String,
    pub key: String,
    pub user_code: String,
    pub age_ms: u64,
    pub expires_in_ms: u64,
}

/// What a terminal says it will do, in its own words: shown to the person
/// approving, and all the token then allows (its first message included,
/// so nothing unseen is sent after approval).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ask {
    pub folder: String,
    pub branch: String,
    pub prompt: Option<String>,
    /// The GitHub repository ("owner/name") it is a clone of: the only one
    /// the agent's GitHub access is for.
    pub github: Option<String>,
}

/// What the person approving chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub who: Who,
    pub machine: String,
    /// Whether the agent gets the person's default credentials; none when not.
    pub credentials: bool,
}

/// What an access token allows: one upload, which starts one agent as the
/// approval says, with the terminal's ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub approval: Approval,
    pub ask: Ask,
    pub from: IpAddr,
}

/// What a terminal asks to be approved, as the app shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub user_code: String,
    pub ask: Ask,
    pub from: IpAddr,
    pub age_ms: u64,
    pub expires_in_ms: u64,
}

/// A terminal's new sign-in (RFC 8628 3.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub device_code: String,
    pub user_code: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// The token endpoint's answer (RFC 8628 3.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Poll {
    Pending,
    SlowDown,
    Denied,
    Expired,
    /// Not a device code this machine handed out, or its token was given already.
    Invalid,
    /// A device was approved and added to the fleet: it signs in with its key.
    Admitted,
    /// Approved: the token, and who approved it where, for the terminal
    /// to show before it sends anything.
    Token {
        access_token: String,
        expires_in: u64,
        approval: Approval,
    },
}

impl Poll {
    /// The RFC's `error` value, for every answer but a token.
    pub fn error(&self) -> Option<&'static str> {
        Some(match self {
            Poll::Pending => "authorization_pending",
            Poll::SlowDown => "slow_down",
            Poll::Denied => "access_denied",
            Poll::Expired => "expired_token",
            Poll::Invalid => "invalid_grant",
            Poll::Token { .. } | Poll::Admitted => return None,
        })
    }
}

#[derive(Debug, Clone)]
enum State {
    Pending,
    /// A device approved while dined adds its key: it still waits.
    Admitting,
    Approved(Approval),
    Denied,
}

/// What a flow asks for: a terminal's work, or a device's admission.
#[derive(Debug, Clone)]
enum Kind {
    Work(Ask),
    Device { ask: DeviceAsk },
}

#[derive(Debug, Clone)]
struct Flow {
    user_code: String,
    kind: Kind,
    from: IpAddr,
    made: u64,
    state: State,
    interval_ms: u64,
    last_poll: Option<u64>,
}

type Key = [u8; 32];

fn key(secret: &str) -> Key {
    Sha256::digest(secret.as_bytes()).into()
}

/// 256 random bits, lowercase base32 without padding (52 characters, safe
/// in a URL path and a shell word).
pub fn secret() -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("the system's randomness");
    data_encoding::BASE32_NOPAD.encode(&b).to_ascii_lowercase()
}

/// A user code as a person types it, made canonical: letters upper case,
/// anything but letters dropped (`bcdf-ghjk` is `BCDFGHJK`).
pub fn normalize_user_code(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn user_code() -> String {
    // 20 letters, 8 of them: 34 bits. Picked without bias by rejection.
    let mut out = String::with_capacity(8);
    while out.len() < 8 {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).expect("the system's randomness");
        for x in b {
            if out.len() < 8 && (x as usize) < 240 {
                out.push(USER_CODE_CHARS[x as usize % USER_CODE_CHARS.len()] as char);
            }
        }
    }
    out
}

/// The codes this machine handed out, and what each may do.
#[derive(Default)]
pub struct Codes {
    links: HashMap<Key, (Link, u64)>,
    flows: HashMap<Key, Flow>,
    tokens: HashMap<Key, (Grant, u64)>,
    /// Who made each invite, until when, and the device flow (by device
    /// code key) it started once scanned.
    invites: HashMap<Key, (Who, u64, Option<Key>)>,
}

impl Codes {
    fn prune(&mut self, now: u64) {
        self.links.retain(|_, (_, until)| now < *until);
        self.flows.retain(|_, f| now < f.made + DEVICE_TTL_MS);
        self.tokens.retain(|_, (_, until)| now < *until);
        self.invites.retain(|_, (_, until, _)| now < *until);
    }

    /// A user code no flow uses.
    fn fresh_user_code(&self) -> String {
        loop {
            let c = user_code();
            if !self.flows.values().any(|f| f.user_code == c) {
                return c;
            }
        }
    }

    /// A new pack code for `link`, good once within `LINK_TTL_MS`.
    pub fn link(&mut self, link: Link, now: u64) -> Result<String, String> {
        self.prune(now);
        let mine = self
            .links
            .values()
            .filter(|(l, _)| l.who == link.who)
            .count();
        if mine >= MAX_LINKS_EACH || self.links.len() >= MAX_WAITING {
            return Err("too many links are waiting: use one, or wait a few minutes".into());
        }
        let code = secret();
        self.links.insert(key(&code), (link, now + LINK_TTL_MS));
        Ok(code)
    }

    /// Whether `code` is a pack code still to be used.
    pub fn link_alive(&self, code: &str, now: u64) -> bool {
        self.links
            .get(&key(code))
            .is_some_and(|(_, until)| now < *until)
    }

    /// What `code` brings, once: it is gone after.
    pub fn take_link(&mut self, code: &str, now: u64) -> Option<Link> {
        self.prune(now);
        self.links.remove(&key(code)).map(|(l, _)| l)
    }

    /// A terminal starts signing in (RFC 8628 3.1, 3.2). `folder` and
    /// `branch` are its own words, shown to the person who approves.
    pub fn start(&mut self, ask: &Ask, from: IpAddr, now: u64) -> Result<Started, String> {
        self.prune(now);
        let terminals = self
            .flows
            .values()
            .filter(|f| matches!(f.kind, Kind::Work(_)))
            .count();
        if terminals >= MAX_WAITING {
            return Err("too many sign-ins are waiting: try again in a few minutes".into());
        }
        let device_code = secret();
        let user_code = self.fresh_user_code();
        if ask
            .prompt
            .as_ref()
            .is_some_and(|p| p.chars().count() > MAX_PROMPT)
        {
            return Err(format!("the first message is over {MAX_PROMPT} characters"));
        }
        let ask = Ask {
            folder: clip(&ask.folder, 200, false),
            branch: clip(&ask.branch, 200, false),
            prompt: ask
                .prompt
                .as_deref()
                .map(|p| clip(p, MAX_PROMPT, true))
                .filter(|p| !p.trim().is_empty()),
            github: ask.github.clone(),
        };
        self.flows.insert(
            key(&device_code),
            Flow {
                user_code: user_code.clone(),
                kind: Kind::Work(ask),
                from,
                made: now,
                state: State::Pending,
                interval_ms: INTERVAL_SECS * 1000,
                last_poll: None,
            },
        );
        Ok(Started {
            device_code,
            user_code,
            expires_in: DEVICE_TTL_MS / 1000,
            interval: INTERVAL_SECS,
        })
    }

    /// The terminal (never a device) with `user_code`.
    fn by_user_code(&mut self, user_code: &str, now: u64) -> Option<&mut Flow> {
        self.prune(now);
        let c = normalize_user_code(user_code);
        self.flows
            .values_mut()
            .find(|f| f.user_code == c && matches!(f.kind, Kind::Work(_)))
    }

    /// The terminal waiting with `user_code`, while it waits.
    pub fn waiting(&mut self, user_code: &str, now: u64) -> Option<Waiting> {
        let f = self.by_user_code(user_code, now)?;
        let Kind::Work(ask) = &f.kind else {
            return None;
        };
        matches!(f.state, State::Pending).then(|| Waiting {
            user_code: f.user_code.clone(),
            ask: ask.clone(),
            from: f.from,
            age_ms: now - f.made,
            expires_in_ms: f.made + DEVICE_TTL_MS - now,
        })
    }

    /// Approves (for `who`, on `machine`) or denies the terminal waiting
    /// with `user_code`. Decided once.
    pub fn decide(
        &mut self,
        user_code: &str,
        approve: Option<Approval>,
        now: u64,
    ) -> Result<(), String> {
        let f = self
            .by_user_code(user_code, now)
            .ok_or("no terminal is waiting with that code: it may have expired")?;
        if !matches!(f.state, State::Pending) {
            return Err("that code was decided already".into());
        }
        f.state = match approve {
            Some(a) => State::Approved(a),
            None => State::Denied,
        };
        Ok(())
    }

    /// The token endpoint (RFC 8628 3.4, 3.5): the terminal with
    /// `device_code` asks whether it was approved. Asking sooner than its
    /// interval slows it down by 5 seconds (and does not count as asking).
    pub fn poll(&mut self, device_code: &str, now: u64) -> Poll {
        let k = key(device_code);
        let Some(f) = self.flows.get_mut(&k) else {
            return Poll::Invalid;
        };
        if now >= f.made + DEVICE_TTL_MS {
            self.flows.remove(&k);
            return Poll::Expired;
        }
        if f.last_poll.is_some_and(|t| now < t + f.interval_ms) {
            f.interval_ms += 5000;
            f.last_poll = Some(now);
            return Poll::SlowDown;
        }
        f.last_poll = Some(now);
        let work = matches!(f.kind, Kind::Work(_));
        match f.state.clone() {
            State::Pending | State::Admitting => Poll::Pending,
            State::Denied => {
                self.flows.remove(&k);
                Poll::Denied
            }
            State::Approved(approval) => {
                self.prune(now);
                if work && self.tokens.len() >= MAX_WAITING {
                    return Poll::SlowDown;
                }
                let f = self.flows.remove(&k).expect("found above");
                let Kind::Work(ask) = f.kind else {
                    // dined added the device when it was approved.
                    return Poll::Admitted;
                };
                let access_token = secret();
                let grant = Grant {
                    approval: approval.clone(),
                    ask,
                    from: f.from,
                };
                self.tokens
                    .insert(key(&access_token), (grant, now + TOKEN_TTL_MS));
                Poll::Token {
                    access_token,
                    expires_in: TOKEN_TTL_MS / 1000,
                    approval,
                }
            }
        }
    }

    /// A device asks to join (docs/pairing.md), on its own or having
    /// scanned `invite`, which it uses up. It shows `user_code`; asking
    /// again (a new screen) replaces what it asked before.
    pub fn start_device(
        &mut self,
        ask: DeviceAsk,
        invite: Option<&str>,
        now: u64,
    ) -> Result<Started, String> {
        self.prune(now);
        let invite = match invite {
            None => None,
            Some(t) => match self.invites.get(&key(t)) {
                Some((_, _, None)) => Some(key(t)),
                _ => {
                    return Err(
                        "that code to add a device was used already or has expired: show a new one"
                            .into(),
                    );
                }
            },
        };
        self.flows
            .retain(|_, f| !matches!(&f.kind, Kind::Device { ask: a } if a.key == ask.key));
        // A scanned code always has room: invites are few and only someone
        // signed in makes them, so strangers asking cannot crowd it out.
        let devices = self
            .flows
            .values()
            .filter(|f| matches!(f.kind, Kind::Device { .. }))
            .count();
        if invite.is_none() && devices >= MAX_PAIRING {
            return Err(
                "too many devices are waiting to sign in: try again in a few minutes".into(),
            );
        }
        let device_code = secret();
        let user_code = self.fresh_user_code();
        let ask = DeviceAsk {
            key: ask.key,
            name: clip(&ask.name, MAX_DEVICE_NAME, false),
        };
        self.flows.insert(
            key(&device_code),
            Flow {
                user_code: user_code.clone(),
                kind: Kind::Device { ask },
                from: IpAddr::from([0, 0, 0, 0]),
                made: now,
                state: State::Pending,
                interval_ms: INTERVAL_SECS * 1000,
                last_poll: None,
            },
        );
        if let Some(i) = invite {
            self.invites.get_mut(&i).expect("checked above").2 = Some(key(&device_code));
        }
        Ok(Started {
            device_code,
            user_code,
            expires_in: DEVICE_TTL_MS / 1000,
            interval: INTERVAL_SECS,
        })
    }

    fn pairing(f: &Flow, now: u64) -> Option<Pairing> {
        match (&f.kind, &f.state) {
            (Kind::Device { ask }, State::Pending) => Some(Pairing {
                name: ask.name.clone(),
                key: ask.key.clone(),
                user_code: f.user_code.clone(),
                age_ms: now - f.made,
                expires_in_ms: f.made + DEVICE_TTL_MS - now,
            }),
            _ => None,
        }
    }

    /// The device (never a terminal) with `user_code`.
    fn device_flow(&mut self, user_code: &str, now: u64) -> Option<&mut Flow> {
        self.prune(now);
        let c = normalize_user_code(user_code);
        self.flows
            .values_mut()
            .find(|f| f.user_code == c && matches!(f.kind, Kind::Device { .. }))
    }

    /// The device waiting with `user_code`, as typed by someone signed in.
    pub fn device_waiting(&mut self, user_code: &str, now: u64) -> Option<Pairing> {
        let f = self.device_flow(user_code, now)?;
        Self::pairing(f, now)
    }

    /// Approves the device waiting with `user_code`: it stays waiting while
    /// the caller adds its key, then says how that went (`device_added`).
    pub fn approve_device(&mut self, user_code: &str, now: u64) -> Result<DeviceAsk, String> {
        let f = self
            .device_flow(user_code, now)
            .ok_or("no device is waiting with that code: check it, or it may have expired")?;
        if !matches!(f.state, State::Pending) {
            return Err("that device was decided already".into());
        }
        let Kind::Device { ask } = &f.kind else {
            unreachable!("a device flow")
        };
        let ask = ask.clone();
        f.state = State::Admitting;
        Ok(ask)
    }

    /// Whether the device approved with `user_code` was added to the fleet.
    pub fn device_added(&mut self, user_code: &str, added: bool, now: u64) {
        if let Some(f) = self.device_flow(user_code, now)
            && matches!(f.state, State::Admitting)
        {
            f.state = match added {
                true => State::Approved(Approval {
                    who: Who::Anyone,
                    machine: String::new(),
                    credentials: false,
                }),
                false => State::Denied,
            };
        }
    }

    /// Refuses the device waiting with `user_code`.
    pub fn deny_device(&mut self, user_code: &str, now: u64) -> Result<(), String> {
        let f = self
            .device_flow(user_code, now)
            .ok_or("no device is waiting with that code: it may have expired")?;
        if !matches!(f.state, State::Pending) {
            return Err("that device was decided already".into());
        }
        f.state = State::Denied;
        Ok(())
    }

    /// A one-time code, shown as a QR code by "Add a device": the device
    /// that scans it asks to join, for its maker to confirm (`invited`).
    pub fn invite(&mut self, who: Who, now: u64) -> Result<String, String> {
        self.prune(now);
        if self.invites.len() >= MAX_INVITES {
            return Err("too many device codes are open: use one, or wait a few minutes".into());
        }
        let token = secret();
        self.invites
            .insert(key(&token), (who, now + INVITE_TTL_MS, None));
        Ok(token)
    }

    /// For the invite's maker, while it lasts: the device that scanned it
    /// and waits (`Some(None)` until one has). Only the token's holder can ask.
    pub fn invited(&mut self, token: &str, now: u64) -> Option<Option<Pairing>> {
        self.prune(now);
        let (_, _, flow) = self.invites.get(&key(token))?;
        Some(
            flow.and_then(|k| self.flows.get(&k))
                .and_then(|f| Self::pairing(f, now)),
        )
    }

    /// What `token` allows, while it lasts. It stays until `spend`, which
    /// starting the agent does first, so it starts one agent at most.
    pub fn grant(&self, token: &str, now: u64) -> Option<Grant> {
        self.tokens
            .get(&key(token))
            .filter(|(_, until)| now < *until)
            .map(|(g, _)| g.clone())
    }

    /// Uses `token` up: the agent it allowed was started.
    pub fn spend(&mut self, token: &str, now: u64) -> Option<Grant> {
        self.tokens
            .remove(&key(token))
            .filter(|(_, until)| now < *until)
            .map(|(g, _)| g)
    }
}

/// Text a person reads as the terminal wrote it: at most `max`
/// characters, without control characters (but line breaks, when
/// `lines`) or the invisible ones that reorder, hide or smuggle text past
/// a reader (bidirectional overrides, zero-width spaces, tag characters,
/// variation selectors, private-use characters).
pub fn clip(s: &str, max: usize, lines: bool) -> String {
    let invisible = |c: char| {
        matches!(c as u32,
            0x00AD | 0x034F | 0x061C | 0x115F | 0x1160 | 0x17B4 | 0x17B5 | 0x180B..=0x180F
            | 0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x206F | 0x3164 | 0xFE00..=0xFE0F
            | 0xFEFF | 0xFFA0 | 0xFFF0..=0xFFFB | 0xE000..=0xF8FF | 0xE0000..=0xE0FFF
            | 0xF0000..=0x10FFFF)
    };
    s.chars()
        .filter(|&c| (lines && c == '\n') || (!c.is_control() && !invisible(c)))
        .take(max)
        .collect()
}

/// The longest first message a terminal may send.
pub const MAX_PROMPT: usize = 8000;

/// Requests held open at once per client: a client may hold `each`, so
/// one slow client cannot take every slot.
#[derive(Clone)]
pub struct PerClient {
    each: usize,
    held: std::sync::Arc<std::sync::Mutex<HashMap<IpAddr, usize>>>,
}

/// One request's place, given back when it ends.
pub struct Held {
    from: IpAddr,
    held: std::sync::Arc<std::sync::Mutex<HashMap<IpAddr, usize>>>,
}

impl PerClient {
    pub fn new(each: usize) -> PerClient {
        PerClient {
            each,
            held: Default::default(),
        }
    }

    pub fn take(&self, from: IpAddr) -> Option<Held> {
        let mut h = self.held.lock().unwrap();
        let n = h.entry(from).or_default();
        if *n >= self.each {
            return None;
        }
        *n += 1;
        Some(Held {
            from,
            held: self.held.clone(),
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut h = self.held.lock().unwrap();
        if let Some(n) = h.get_mut(&self.from) {
            *n -= 1;
            if *n == 0 {
                h.remove(&self.from);
            }
        }
    }
}

/// A sliding count of events per key (a client's address, a person) and
/// in all: at most `each` per key and `all` in total per `window_ms`.
pub struct Limiter<K = IpAddr> {
    each: usize,
    all: usize,
    window_ms: u64,
    seen: HashMap<K, Vec<u64>>,
}

impl<K: std::hash::Hash + Eq> Limiter<K> {
    pub fn new(each: usize, all: usize, window_ms: u64) -> Limiter<K> {
        Limiter {
            each,
            all,
            window_ms,
            seen: HashMap::new(),
        }
    }

    /// Counts one event from `from`, unless it is over a limit.
    pub fn allow(&mut self, from: K, now: u64) -> bool {
        let since = now.saturating_sub(self.window_ms);
        self.seen.retain(|_, t| {
            t.retain(|&x| x > since);
            !t.is_empty()
        });
        let total: usize = self.seen.values().map(Vec::len).sum();
        let mine = self.seen.get(&from).map_or(0, Vec::len);
        if total >= self.all || mine >= self.each {
            return false;
        }
        self.seen.entry(from).or_default().push(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_000_000;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn link(who: &str) -> Link {
        Link {
            who: Who::Person(who.into()),
            machine: "m1".into(),
            workspace: "k3x9ab2q".into(),
            project: None,
        }
    }

    fn ask(folder: &str, branch: &str) -> Ask {
        Ask {
            folder: folder.into(),
            branch: branch.into(),
            prompt: None,
            github: None,
        }
    }

    fn approval(who: Who) -> Approval {
        Approval {
            who,
            machine: "m1".into(),
            credentials: false,
        }
    }

    #[test]
    fn a_pack_code_is_long_works_once_and_expires() {
        let mut c = Codes::default();
        let code = c.link(link("alice@example.com"), T0).unwrap();
        // 256 bits in base32: 52 characters a URL and a shell take as they are.
        assert_eq!(code.len(), 52);
        assert!(
            code.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        );
        assert_ne!(code, c.link(link("alice@example.com"), T0).unwrap());

        assert!(c.link_alive(&code, T0 + 1000));
        assert_eq!(
            c.take_link(&code, T0 + 1000),
            Some(link("alice@example.com"))
        );
        assert_eq!(c.take_link(&code, T0 + 1001), None, "used once");
        assert!(!c.link_alive(&code, T0 + 1001));

        let late = c.link(link("alice@example.com"), T0).unwrap();
        assert!(!c.link_alive(&late, T0 + LINK_TTL_MS));
        assert_eq!(c.take_link(&late, T0 + LINK_TTL_MS), None, "expired");
        assert_eq!(c.take_link("not-a-code", T0), None);
    }

    #[test]
    fn nobody_can_pile_up_pack_codes() {
        let mut c = Codes::default();
        for _ in 0..MAX_LINKS_EACH {
            c.link(link("alice@example.com"), T0).unwrap();
        }
        assert!(c.link(link("alice@example.com"), T0).is_err());
        // Another person is not held back by alice, and hers expire.
        assert!(c.link(link("bob@example.com"), T0).is_ok());
        assert!(c.link(link("alice@example.com"), T0 + LINK_TTL_MS).is_ok());
    }

    #[test]
    fn a_terminal_waits_until_approved_then_gets_one_token() {
        let mut c = Codes::default();
        let words = Ask {
            prompt: Some("run the tests".into()),
            ..ask("/home/alice/shop", "fix")
        };
        let s = c.start(&words, ip("192.0.2.7"), T0).unwrap();
        assert_eq!(s.expires_in, 600);
        assert_eq!(s.interval, 5);
        assert_eq!(s.user_code.len(), 8);
        assert!(s.user_code.bytes().all(|b| USER_CODE_CHARS.contains(&b)));

        assert_eq!(c.poll(&s.device_code, T0 + 5000), Poll::Pending);
        let typed = format!("{}-{}", &s.user_code[..4], &s.user_code[4..]).to_lowercase();
        let w = c.waiting(&typed, T0 + 6000).unwrap();
        // The person approving sees everything the token will allow.
        assert_eq!((&w.ask, w.from, w.age_ms), (&words, ip("192.0.2.7"), 6000));
        let alice = approval(Who::Person("alice@example.com".into()));
        c.decide(&typed, Some(alice.clone()), T0 + 7000).unwrap();
        assert!(c.waiting(&typed, T0 + 7000).is_none(), "no longer waiting");
        assert!(c.decide(&typed, None, T0 + 7000).is_err(), "decided once");

        let Poll::Token {
            access_token,
            expires_in,
            approval,
        } = c.poll(&s.device_code, T0 + 12_000)
        else {
            panic!("a token")
        };
        assert_eq!(expires_in, 1800);
        assert_eq!(approval, alice, "the terminal learns who approved where");
        assert_eq!(
            c.poll(&s.device_code, T0 + 20_000),
            Poll::Invalid,
            "one token only"
        );
        let g = c.grant(&access_token, T0 + 13_000).unwrap();
        assert_eq!((&g.approval, &g.ask), (&alice, &words));
        assert!(
            c.grant(&access_token, T0 + 12_000 + TOKEN_TTL_MS).is_none(),
            "expired"
        );
        assert!(
            c.spend(&access_token, T0 + 12_000 + TOKEN_TTL_MS).is_none(),
            "expired"
        );
    }

    #[test]
    fn a_token_is_spent_once() {
        let mut c = Codes::default();
        let s = c.start(&ask("/x", "main"), ip("192.0.2.7"), T0).unwrap();
        c.decide(&s.user_code, Some(approval(Who::Anyone)), T0)
            .unwrap();
        let Poll::Token { access_token, .. } = c.poll(&s.device_code, T0) else {
            panic!()
        };
        assert!(c.spend(&access_token, T0 + 1).is_some());
        assert!(c.grant(&access_token, T0 + 2).is_none(), "spent");
        assert!(c.spend(&access_token, T0 + 2).is_none());
    }

    #[test]
    fn asking_too_often_slows_the_terminal_down() {
        let mut c = Codes::default();
        let s = c.start(&ask("/x", "main"), ip("192.0.2.7"), T0).unwrap();
        assert_eq!(c.poll(&s.device_code, T0), Poll::Pending);
        assert_eq!(c.poll(&s.device_code, T0 + 1000), Poll::SlowDown);
        // Now 10 s apart: 6 s is still too soon.
        assert_eq!(c.poll(&s.device_code, T0 + 7000), Poll::SlowDown);
        assert_eq!(c.poll(&s.device_code, T0 + 7000 + 15_000), Poll::Pending);
    }

    #[test]
    fn a_denied_or_expired_terminal_gets_nothing() {
        let mut c = Codes::default();
        let s = c.start(&ask("/x", "main"), ip("192.0.2.7"), T0).unwrap();
        c.decide(&s.user_code, None, T0 + 1).unwrap();
        assert_eq!(c.poll(&s.device_code, T0 + 5000), Poll::Denied);
        assert_eq!(c.poll(&s.device_code, T0 + 10_000), Poll::Invalid);

        let s = c.start(&ask("/x", "main"), ip("192.0.2.7"), T0).unwrap();
        assert_eq!(c.poll(&s.device_code, T0 + DEVICE_TTL_MS), Poll::Expired);
        assert!(
            c.decide(
                &s.user_code,
                Some(approval(Who::Anyone)),
                T0 + DEVICE_TTL_MS
            )
            .is_err()
        );
        assert_eq!(c.poll("made-up", T0), Poll::Invalid);
        assert_eq!(Poll::Pending.error(), Some("authorization_pending"));
        assert_eq!(Poll::SlowDown.error(), Some("slow_down"));
        assert_eq!(Poll::Denied.error(), Some("access_denied"));
        assert_eq!(Poll::Expired.error(), Some("expired_token"));
    }

    #[test]
    fn approving_needs_the_user_code_not_the_device_code() {
        let mut c = Codes::default();
        let s = c.start(&ask("/x", "main"), ip("192.0.2.7"), T0).unwrap();
        assert!(c.waiting(&s.device_code, T0).is_none());
        assert!(
            c.decide(&s.device_code, Some(approval(Who::Anyone)), T0)
                .is_err()
        );
    }

    #[test]
    fn a_terminals_words_lose_control_and_invisible_characters() {
        let mut c = Codes::default();
        let words = Ask {
            folder: "a".repeat(500),
            branch: "fix\u{1b}[2J\nmain".into(),
            prompt: Some(
                "deploy\u{202e}txt.\u{200b}exe\nthen \u{e0069}\u{e0067}\u{fe0f}stop\r\u{f0000}"
                    .into(),
            ),
            github: Some("octo-org/web".into()),
        };
        let s = c.start(&words, ip("192.0.2.7"), T0).unwrap();
        let w = c.waiting(&s.user_code, T0).unwrap();
        assert_eq!(w.ask.folder.len(), 200);
        assert_eq!(w.ask.branch, "fix[2Jmain");
        // Tag characters (hidden words a model reads) go too; line breaks stay.
        assert_eq!(w.ask.prompt.as_deref(), Some("deploytxt.exe\nthen stop"));
        // A message is never cut short: a longer one is refused.
        let long = Ask {
            prompt: Some("a".repeat(MAX_PROMPT + 1)),
            ..ask("/x", "main")
        };
        assert!(c.start(&long, ip("192.0.2.7"), T0).is_err());
        let blank = Ask {
            prompt: Some(" \u{200b} ".into()),
            ..ask("/x", "main")
        };
        let s = c.start(&blank, ip("192.0.2.7"), T0).unwrap();
        assert_eq!(c.waiting(&s.user_code, T0).unwrap().ask.prompt, None);
    }

    #[test]
    fn waiting_sign_ins_are_bounded() {
        let mut c = Codes::default();
        for _ in 0..MAX_WAITING {
            c.start(&ask("/x", "main"), ip("192.0.2.7"), T0).unwrap();
        }
        assert!(c.start(&ask("/x", "main"), ip("192.0.2.7"), T0).is_err());
        assert!(
            c.start(&ask("/x", "main"), ip("192.0.2.7"), T0 + DEVICE_TTL_MS)
                .is_ok()
        );
    }

    #[test]
    fn a_client_holds_a_few_requests_open_at_most() {
        let p = PerClient::new(2);
        let a = p.take(ip("192.0.2.1")).unwrap();
        let _b = p.take(ip("192.0.2.1")).unwrap();
        assert!(p.take(ip("192.0.2.1")).is_none());
        assert!(
            p.take(ip("192.0.2.2")).is_some(),
            "others are not held back"
        );
        drop(a);
        assert!(p.take(ip("192.0.2.1")).is_some(), "given back when it ends");
    }

    #[test]
    fn the_limiter_holds_each_client_and_everyone() {
        let mut l = Limiter::new(2, 3, 60_000);
        assert!(l.allow(ip("192.0.2.1"), T0));
        assert!(l.allow(ip("192.0.2.1"), T0));
        assert!(!l.allow(ip("192.0.2.1"), T0), "two each");
        assert!(l.allow(ip("192.0.2.2"), T0));
        assert!(!l.allow(ip("192.0.2.3"), T0), "three in all");
        assert!(l.allow(ip("192.0.2.1"), T0 + 60_001), "the window moved on");
    }

    fn phone(key: &str) -> DeviceAsk {
        DeviceAsk {
            key: key.into(),
            name: "iPhone app".into(),
        }
    }

    fn owner() -> Who {
        Who::Person("alice@example.com".into())
    }

    #[test]
    fn a_device_is_let_in_by_the_code_it_shows_typed_on_a_signed_in_device() {
        let mut c = Codes::default();
        let s = c.start_device(phone("k1"), None, T0).unwrap();
        assert_eq!(s.expires_in, 600);
        assert_eq!(c.poll(&s.device_code, T0 + 5000), Poll::Pending);

        // The person approving types the code the device shows (any case, a dash).
        let typed = format!("{}-{}", &s.user_code[..4], &s.user_code[4..]).to_lowercase();
        let w = c.device_waiting(&typed, T0 + 6000).unwrap();
        assert_eq!(
            (w.name.as_str(), w.key.as_str(), w.age_ms),
            ("iPhone app", "k1", 6000)
        );
        assert_eq!(w.user_code, s.user_code);

        // Approving holds it while dined adds the key; the device still waits.
        assert_eq!(c.approve_device(&typed, T0 + 7000), Ok(phone("k1")));
        assert!(c.approve_device(&typed, T0 + 7000).is_err(), "decided once");
        assert!(c.device_waiting(&typed, T0 + 7000).is_none());
        assert_eq!(c.poll(&s.device_code, T0 + 12_000), Poll::Pending);
        c.device_added(&s.user_code, true, T0 + 13_000);
        assert_eq!(c.poll(&s.device_code, T0 + 18_000), Poll::Admitted);
        assert_eq!(c.poll(&s.device_code, T0 + 23_000), Poll::Invalid, "once");
    }

    #[test]
    fn a_device_dined_could_not_add_is_told_it_was_refused() {
        let mut c = Codes::default();
        let s = c.start_device(phone("k1"), None, T0).unwrap();
        c.approve_device(&s.user_code, T0).unwrap();
        c.device_added(&s.user_code, false, T0);
        assert_eq!(c.poll(&s.device_code, T0 + 5000), Poll::Denied);
    }

    #[test]
    fn a_device_can_be_refused() {
        let mut c = Codes::default();
        let s = c.start_device(phone("k1"), None, T0).unwrap();
        c.deny_device(&s.user_code, T0).unwrap();
        assert!(c.approve_device(&s.user_code, T0).is_err());
        assert_eq!(c.poll(&s.device_code, T0 + 6000), Poll::Denied);
    }

    #[test]
    fn device_and_terminal_sign_ins_never_mix() {
        let mut c = Codes::default();
        let d = c.start_device(phone("k1"), None, T0).unwrap();
        let t = c
            .start(&ask("/home/alice/shop", "fix"), ip("192.0.2.7"), T0)
            .unwrap();
        // /device (a terminal's sign-in) does not see or approve a device ...
        assert!(c.waiting(&d.user_code, T0).is_none());
        assert!(c.decide(&d.user_code, Some(approval(owner())), T0).is_err());
        // ... and a terminal is not a device to let in.
        assert!(c.device_waiting(&t.user_code, T0).is_none());
        assert!(c.approve_device(&t.user_code, T0).is_err());
        assert!(c.deny_device(&t.user_code, T0).is_err());
        assert_eq!(c.poll(&d.device_code, T0), Poll::Pending);
    }

    #[test]
    fn a_device_asks_once_at_a_time_and_few_ask_at_once() {
        let mut c = Codes::default();
        let first = c.start_device(phone("k1"), None, T0).unwrap();
        let again = c.start_device(phone("k1"), None, T0 + 1000).unwrap();
        assert!(
            c.device_waiting(&first.user_code, T0 + 1000).is_none(),
            "replaced"
        );
        assert_eq!(c.poll(&first.device_code, T0 + 1000), Poll::Invalid);
        assert_eq!(c.poll(&again.device_code, T0 + 1000), Poll::Pending);
        for i in 2..=MAX_PAIRING {
            c.start_device(phone(&format!("k{i}")), None, T0).unwrap();
        }
        assert!(c.start_device(phone("k99"), None, T0).is_err(), "full");
        // A scanned code still has room: strangers asking cannot crowd it out.
        let token = c.invite(owner(), T0).unwrap();
        assert!(c.start_device(phone("k98"), Some(&token), T0).is_ok());
        // Terminals waiting have their own room, and devices do not take it.
        assert!(c.start(&ask("/x", "main"), ip("192.0.2.7"), T0).is_ok());
        assert!(
            c.start_device(phone("k99"), None, T0 + DEVICE_TTL_MS + 1000)
                .is_ok(),
            "expired ones leave"
        );
    }

    #[test]
    fn terminals_waiting_never_keep_devices_out() {
        let mut c = Codes::default();
        for _ in 0..MAX_WAITING {
            c.start(&ask("/x", "main"), ip("192.0.2.7"), T0).unwrap();
        }
        assert!(c.start_device(phone("k1"), None, T0).is_ok());
    }

    #[test]
    fn a_device_name_is_clipped_to_plain_text() {
        let mut c = Codes::default();
        let long = DeviceAsk {
            key: "k1".into(),
            name: format!("iPhone\u{202e}ppa\n{}", "x".repeat(200)),
        };
        let s = c.start_device(long, None, T0).unwrap();
        let name = c.device_waiting(&s.user_code, T0).unwrap().name;
        assert!(name.starts_with("iPhoneppa"));
        assert_eq!(name.chars().count(), 64);
    }

    #[test]
    fn a_scanned_invite_starts_a_sign_in_its_maker_confirms() {
        let mut c = Codes::default();
        let token = c.invite(owner(), T0).unwrap();
        assert_eq!(token.len(), 52);
        assert!(
            c.invited(&token, T0).unwrap().is_none(),
            "nobody scanned it yet"
        );

        // The device that scans it shows a code, and the inviter sees that
        // device and that code, to compare before letting it in.
        let s = c
            .start_device(phone("k1"), Some(&token), T0 + 1000)
            .unwrap();
        let w = c.invited(&token, T0 + 2000).unwrap().unwrap();
        assert_eq!(
            (w.key.as_str(), w.user_code.as_str()),
            ("k1", s.user_code.as_str())
        );

        // Used once: a second device that saw the code gets nothing.
        assert!(
            c.start_device(phone("k2"), Some(&token), T0 + 3000)
                .is_err()
        );
        // Approving goes through the same steps as a typed code.
        assert_eq!(c.approve_device(&w.user_code, T0 + 4000), Ok(phone("k1")));
        c.device_added(&w.user_code, true, T0 + 4000);
        assert_eq!(c.poll(&s.device_code, T0 + 9000), Poll::Admitted);
    }

    #[test]
    fn an_invite_works_within_minutes_and_few_are_open() {
        let mut c = Codes::default();
        let late = c.invite(owner(), T0).unwrap();
        assert!(
            c.start_device(phone("k1"), Some(&late), T0 + INVITE_TTL_MS)
                .is_err(),
            "expired"
        );
        assert!(c.invited(&late, T0 + INVITE_TTL_MS).is_none());
        assert!(
            c.start_device(phone("k1"), Some("not-a-token"), T0)
                .is_err()
        );
        assert!(c.invited("not-a-token", T0).is_none());
        for _ in 0..MAX_INVITES {
            c.invite(owner(), T0 + INVITE_TTL_MS).unwrap();
        }
        assert!(
            c.invite(owner(), T0 + INVITE_TTL_MS).is_err(),
            "few at once"
        );
    }
}
