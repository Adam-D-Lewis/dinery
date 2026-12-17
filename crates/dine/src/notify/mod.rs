//! Notifications, apart from dined: who a notice goes to on which channel
//! (`route`), the outbox that survives restarts (`outbox`), email
//! (`email`, `smtp`), and the machine watches that produce notices
//! (`watch`). `daemon::notify` wires them to the running machine.

pub mod email;
pub mod inbox;
pub mod message;
pub mod outbox;
mod prose;
pub mod smtp;
pub mod watch;

use dine_proto::notify::{Channel, EventKind, Notify, OWNER};
use dine_proto::profile::Role;
use std::collections::BTreeMap;

/// What a notice calls an agent, as the app lists it: the first line of
/// its prompt, cut near 60 characters at a word; else its projects; else
/// the sandbox's name.
pub fn agent_title(prompt: Option<&str>, projects: &[&str], name: &str) -> String {
    const MAX: usize = 60;
    let first = prompt
        .and_then(|p| p.lines().find(|l| !l.trim().is_empty()))
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "));
    let Some(line) = first else {
        return match projects.is_empty() {
            true => name.to_owned(),
            false => projects.join(" + "),
        };
    };
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= MAX {
        return line;
    }
    let cut = chars[..MAX - 1]
        .iter()
        .rposition(|c| *c == ' ')
        .filter(|i| *i > MAX / 2)
        .unwrap_or(MAX - 1);
    chars[..cut].iter().chain(['…'].iter()).collect()
}

/// Who a notice concerns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Audience {
    /// The person who started the agent or saved the schedule.
    Person(String),
    /// Whoever runs the fleet: every listed owner, and the owner's devices.
    /// For machines, and agents nobody signed in started.
    Owners,
}

impl Audience {
    /// The person behind an agent or schedule, if one signed in to start it.
    pub fn of(started_by: Option<&str>) -> Audience {
        match started_by {
            Some(e) => Audience::Person(e.to_owned()),
            None => Audience::Owners,
        }
    }
}

/// One notice to one person on one channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    /// Whose settings sent it: an email, or `OWNER`.
    pub subject: String,
    pub channel: Channel,
    /// Where an email goes.
    pub address: Option<String>,
}

/// Where a notice of `kind` for `audience` goes, given the fleet's people
/// and their settings. Email goes only to someone with an address, and
/// only once a mail server is set.
pub fn route(
    audience: &Audience,
    kind: EventKind,
    users: &BTreeMap<String, Role>,
    notify: &Notify,
) -> Vec<Delivery> {
    let people: Vec<(String, Option<String>)> = match audience {
        Audience::Person(email) => match users.contains_key(email) {
            true => vec![(email.clone(), Some(email.clone()))],
            // Taken off the list: nobody hears about what they started.
            false => vec![],
        },
        Audience::Owners => users
            .iter()
            .filter(|(_, r)| **r == Role::Owner)
            .map(|(e, _)| (e.clone(), Some(e.clone())))
            .chain([(OWNER.to_owned(), notify.prefs(OWNER).address)])
            .collect(),
    };
    let mut out = Vec::new();
    for (subject, address) in people {
        for channel in notify.prefs(&subject).channels(kind) {
            let address = match channel {
                Channel::Email if notify.smtp.is_none() => continue,
                Channel::Email => match &address {
                    Some(a) => Some(a.clone()),
                    None => continue,
                },
                _ => None,
            };
            out.push(Delivery {
                subject: subject.clone(),
                channel,
                address,
            });
        }
    }
    out
}

/// At most `max` events per key within `window`. The agent controls its own
/// status, so notifications and status writes are limited per agent.
pub struct RateLimit {
    max: usize,
    window: std::time::Duration,
    seen: std::collections::HashMap<String, std::collections::VecDeque<std::time::Instant>>,
}

impl RateLimit {
    pub fn new(max: usize, window: std::time::Duration) -> RateLimit {
        RateLimit {
            max,
            window,
            seen: Default::default(),
        }
    }

    pub fn allow(&mut self, key: &str, now: std::time::Instant) -> bool {
        if self.seen.len() > 10_000 {
            self.seen.clear();
        }
        let q = self.seen.entry(key.to_owned()).or_default();
        while q
            .front()
            .is_some_and(|t| now.duration_since(*t) >= self.window)
        {
            q.pop_front();
        }
        if q.len() >= self.max {
            return false;
        }
        q.push_back(now);
        true
    }
}
