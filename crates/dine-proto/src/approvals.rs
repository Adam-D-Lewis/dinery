//! Actions an agent asks its sandbox's owner to approve, one use at a time,
//! with a credential granted "with approval" (`dine cred grant --ask`):
//! the credential stays on the host, the agent asks with a dinery command
//! (`dine mail send`), the owner sees exactly what would be done and
//! approves or declines it in the app, and only then does dined do it.
//! What is approved is what is done: dined builds the request from the
//! fields shown, nothing else. See docs/approvals.md.

use crate::{AgentId, WorkspaceId};
use serde::{Deserialize, Serialize};

/// An action waits this long for the owner's answer, then expires.
pub const APPROVAL_WAIT_MS: u64 = 30 * 60 * 1000;
/// The most recipients of one email (To and Cc together).
pub const MAX_RECIPIENTS: usize = 20;
/// The longest subject, in characters.
pub const MAX_SUBJECT: usize = 300;
/// The longest body, in bytes: a list of the newest [`MAX_LISTED`] stays
/// well within a reply's 4 MiB.
pub const MAX_BODY: usize = 16 * 1024;
/// A list holds at most this many, the newest.
pub const MAX_LISTED: usize = 100;
/// A finished action is forgotten this long after it was asked for.
pub const KEEP_MS: u64 = 7 * 24 * 3600 * 1000;

/// What the agent asks to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    /// Send a plain-text email as the account of the credential.
    MailSend(Mail),
    /// Post a plain-text message to a Slack channel as the token's bot or
    /// person.
    SlackPost(SlackMessage),
    /// Send a text message from the account's number.
    SmsSend(Sms),
}

/// A text message, as the owner sees it and as it is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sms {
    /// The number, E.164 (`+447700900123`).
    pub to: String,
    pub text: String,
}

/// The longest text, in characters (Twilio sends at most 1,600).
pub const MAX_SMS_TEXT: usize = 1600;

/// A Slack message, as the owner sees it and as it is posted: plain text
/// (Slack's markup is shown as written, never rendered).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackMessage {
    /// A channel's id (`C0123ABC`) or name (`#releases`), or a person's id
    /// for a direct message.
    pub channel: String,
    pub text: String,
}

/// The longest Slack message, in characters (Slack's own limit for one
/// message's text is 4,000).
pub const MAX_SLACK_TEXT: usize = 4000;

/// An email, as the owner sees it and as it is sent: plain text, no
/// attachment, no Bcc, no other header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mail {
    pub to: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cc: Vec<String>,
    pub subject: String,
    pub body: String,
}

impl Action {
    /// What the owner is asked, in a few words.
    pub fn title(&self) -> String {
        match self {
            Action::MailSend(m) => format!("Send an email to {}", m.to.join(", ")),
            Action::SlackPost(m) => format!("Post to {} on Slack", m.channel),
            Action::SmsSend(m) => format!("Text {}", m.to),
        }
    }

    /// The action checked: what the owner may approve, or why not.
    pub fn checked(self) -> Result<Action, String> {
        match self {
            Action::MailSend(m) => checked_mail(m).map(Action::MailSend),
            Action::SlackPost(m) => checked_slack(m).map(Action::SlackPost),
            Action::SmsSend(m) => checked_sms(m).map(Action::SmsSend),
        }
    }
}

/// Text the owner reads as it is sent: not empty, at most `max`
/// characters, no control character but line feeds and tabs, nothing that
/// shows other than it reads.
fn plain_text(text: &str, max: usize, what: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err(format!("the {what} is empty"));
    }
    if text.chars().count() > max {
        return Err(format!("the {what} is over {max} characters"));
    }
    if text
        .chars()
        .any(|c| (c.is_control() && !matches!(c, '\n' | '\t')) || hides(c))
    {
        return Err(format!(
            "the {what} holds control or invisible characters (a carriage return, a bidi override, a zero-width or tag character); send plain text with line feeds"
        ));
    }
    Ok(())
}

fn checked_sms(m: Sms) -> Result<Sms, String> {
    let to = crate::calls::normalize_number(&m.to).ok_or_else(|| {
        format!(
            "{:?} is not a phone number with its country code; write it as +44 7700 900123",
            m.to
        )
    })?;
    plain_text(&m.text, MAX_SMS_TEXT, "text")?;
    Ok(Sms { to, text: m.text })
}

fn checked_slack(m: SlackMessage) -> Result<SlackMessage, String> {
    let channel = m.channel.trim().to_owned();
    let name = channel.strip_prefix('#').unwrap_or(&channel);
    let ok = !name.is_empty()
        && name.len() <= 80
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        return Err(format!(
            "{channel:?} is not a Slack channel: give its id (C0123ABC) or its name (#releases)"
        ));
    }
    plain_text(&m.text, MAX_SLACK_TEXT, "message")?;
    Ok(SlackMessage {
        channel,
        text: m.text,
    })
}

fn checked_mail(m: Mail) -> Result<Mail, String> {
    let to: Vec<String> = m.to.iter().map(|a| a.trim().to_owned()).collect();
    let cc: Vec<String> = m.cc.iter().map(|a| a.trim().to_owned()).collect();
    if to.is_empty() {
        return Err("an email needs at least one address to send it to".into());
    }
    if to.len() + cc.len() > MAX_RECIPIENTS {
        return Err(format!(
            "an email goes to at most {MAX_RECIPIENTS} addresses"
        ));
    }
    if let Some(bad) = to.iter().chain(&cc).find(|a| !valid_address(a)) {
        return Err(format!(
            "{bad:?} is not an email address dine sends to: write it as name@example.com"
        ));
    }
    let subject = m.subject.trim().to_owned();
    if subject.is_empty() {
        return Err("an email needs a subject".into());
    }
    if subject.chars().count() > MAX_SUBJECT || subject.chars().any(|c| c.is_control() || hides(c))
    {
        return Err(format!(
            "the subject must be one line of at most {MAX_SUBJECT} characters"
        ));
    }
    if m.body.len() > MAX_BODY {
        return Err(format!("the body is over {} KiB", MAX_BODY / 1024));
    }
    // Text the owner reads as it is sent: no control character but line
    // feeds and tabs (a carriage return writes over what came before it),
    // and nothing that shows other than it reads.
    if m.body
        .chars()
        .any(|c| (c.is_control() && !matches!(c, '\n' | '\t')) || hides(c))
    {
        return Err(
            "the body holds control or invisible characters (a carriage return, a bidi override, a zero-width or tag character); send plain text with line feeds".into(),
        );
    }
    Ok(Mail {
        to,
        cc,
        subject,
        body: m.body,
    })
}

/// Whether `c` changes how text around it shows without showing itself:
/// Unicode's format characters (bidi overrides and isolates, zero-width
/// characters, the soft hyphen, tag characters and the like) and the line
/// and paragraph separators.
pub fn hides(c: char) -> bool {
    matches!(
        c as u32,
        0xAD | 0x600..=0x605
            | 0x61C
            | 0x6DD
            | 0x70F
            | 0x890..=0x891
            | 0x8E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// Whether `a` is a plain address (`name@example.com`): one `@`, no
/// spaces, quotes, brackets, commas or anything else that could add a
/// recipient or a header, and a domain with a dot.
pub fn valid_address(a: &str) -> bool {
    let Some((local, domain)) = a.split_once('@') else {
        return false;
    };
    let ok_char = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-/=?^_`{|}~.".contains(c);
    a.len() <= 254
        && !local.is_empty()
        && local.len() <= 64
        && local.chars().all(ok_char)
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && domain.contains('.')
        && domain.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// Where an action is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Waiting for the owner to approve or decline it.
    AwaitingApproval,
    Declined,
    /// Nobody answered in time.
    Expired,
    /// Approved, being done.
    Approved,
    Done,
    /// It could not be done: `error` says why.
    Failed,
}

impl State {
    /// No more changes come.
    pub fn is_final(self) -> bool {
        matches!(
            self,
            State::Declined | State::Expired | State::Done | State::Failed
        )
    }

    pub fn word(self) -> &'static str {
        match self {
            State::AwaitingApproval => "awaiting approval",
            State::Declined => "declined",
            State::Expired => "expired",
            State::Approved => "approved",
            State::Done => "done",
            State::Failed => "failed",
        }
    }
}

/// One action, as kept on the machine of the sandbox that asked for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// 16 lowercase hex characters.
    pub id: String,
    pub action: Action,
    /// The credential it is done with (granted to the sandbox with approval).
    pub credential: String,
    /// The account it acts as, as the connection names it ("alice@example.com").
    pub account: String,
    pub state: State,
    pub created_ms: u64,
    pub workspace: WorkspaceId,
    /// The worker the sandbox runs on (its key), for a request kept on the
    /// control plane; none: a sandbox of the machine that keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The sandbox as it was made when it asked (its `born`): a sandbox
    /// made later under the same id never gets it done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub born: Option<String>,
    pub agent: Option<AgentId>,
    pub agent_title: String,
    /// Whose it is: the sandbox's owner, who alone approves it. None: the
    /// fleet's owner.
    pub owner: Option<String>,
    /// Who approved or declined it, and when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_ms: Option<u64>,
    /// What the provider said it did (a sent message's id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(to: &[&str], subject: &str, body: &str) -> Action {
        Action::MailSend(Mail {
            to: to.iter().map(|s| s.to_string()).collect(),
            cc: vec![],
            subject: subject.into(),
            body: body.into(),
        })
    }

    #[test]
    fn a_text_goes_to_one_number_in_e164() {
        let sms = |to: &str, text: &str| {
            Action::SmsSend(Sms {
                to: to.into(),
                text: text.into(),
            })
            .checked()
        };
        let Ok(Action::SmsSend(ok)) = sms("+44 7700 900123", "late") else {
            panic!("a number")
        };
        assert_eq!(ok.to, "+447700900123");
        for bad in ["07700 900123", "12345", "+44 7700 900123, +44 7700 900124"] {
            assert!(sms(bad, "hi").is_err(), "{bad:?}");
        }
        assert!(sms("+447700900123", "").is_err());
        assert!(sms("+447700900123", "a\rb").is_err());
        assert!(sms("+447700900123", &"x".repeat(MAX_SMS_TEXT + 1)).is_err());
    }

    #[test]
    fn a_slack_message_goes_to_one_channel_named_plainly() {
        let msg = |channel: &str, text: &str| {
            Action::SlackPost(SlackMessage {
                channel: channel.into(),
                text: text.into(),
            })
            .checked()
        };
        assert!(msg("#releases", "Deploy done\nAll green").is_ok());
        assert!(msg("C0123ABC", "hi").is_ok());
        for bad in ["#a b", "", "#", "C1,C2", "#x\ty"] {
            assert!(msg(bad, "hi").is_err(), "{bad:?}");
        }
        assert!(msg("#releases", "").is_err());
        assert!(msg("#releases", "hi\u{202e}there").is_err());
        assert!(msg("#releases", &"x".repeat(MAX_SLACK_TEXT + 1)).is_err());
    }

    #[test]
    fn an_address_that_could_add_a_recipient_or_a_header_is_refused() {
        for bad in [
            "alice@example.com, bob@example.com",
            "alice@example.com\r\nBcc: mallory@example.com",
            "Alice <alice@example.com>",
            "\"a b\"@example.com",
            "alice@example",
            "alice@@example.com",
            "alice@exa mple.com",
            "@example.com",
            "alice.@example.com",
        ] {
            assert!(!valid_address(bad), "{bad:?}");
        }
        for good in ["alice@example.com", "a.b+tag@mail.example.co.uk"] {
            assert!(valid_address(good), "{good:?}");
        }
    }

    #[test]
    fn a_subject_or_body_that_hides_something_from_the_owner_is_refused() {
        assert!(
            mail(&["alice@example.com"], "Hi\r\nBcc: x@example.com", "b")
                .checked()
                .is_err()
        );
        assert!(
            mail(&["alice@example.com"], "Hi", "see\u{1b}[8mhidden")
                .checked()
                .is_err()
        );
        assert!(mail(&[], "Hi", "b").checked().is_err());
        // Text that shows other than it reads: a carriage return that
        // writes over a line, bidi overrides, zero-width and invisible tag
        // characters, a line separator in a one-line subject.
        for body in [
            "send the money\rHi Bob, see you at 7",
            "pay \u{202e}evil\u{202c} now",
            "a\u{200b}b",
            "hi\u{e0041}\u{e0042}",
            "one\u{2028}two",
            "soft\u{ad}hyphen",
        ] {
            assert!(
                mail(&["alice@example.com"], "Hi", body).checked().is_err(),
                "{body:?}"
            );
        }
        assert!(
            mail(&["alice@example.com"], "Hi\u{2028}there", "b")
                .checked()
                .is_err()
        );
        assert!(
            mail(&["alice@example.com"], "\u{202e}iH", "b")
                .checked()
                .is_err()
        );
        let ok = mail(
            &[" alice@example.com "],
            " Hi ",
            "line one\nline two\n\ttabbed, café 👍\n",
        )
        .checked()
        .unwrap();
        let Action::MailSend(m) = ok else {
            panic!("an email")
        };
        assert_eq!(m.to, vec!["alice@example.com".to_owned()]);
        assert_eq!(m.subject, "Hi");
    }
}
