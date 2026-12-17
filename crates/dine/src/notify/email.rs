//! The email for one notice, or a digest of several: plain text and simple
//! HTML, a deep link into the app for each, and a link that turns off that
//! kind of email. Nothing from a notice reaches a header unchecked.

use data_encoding::{BASE64, HEXLOWER};
use dine_proto::notify::{EventKind, Notice};
use sha2::{Digest, Sha256};

use super::prose::{self, esc};

pub struct Envelope<'a> {
    pub from: &'a str,
    pub to: &'a str,
    /// The app's address, e.g. `https://dine.example.com/`.
    pub app_url: &'a str,
    pub date: jiff::Timestamp,
    /// A subject of its own, instead of one made from the notices.
    pub subject: Option<&'a str>,
}

const SETTINGS: &str = "/settings/notifications";
const PREVIEW_LINES: usize = 5;
const PREVIEW_BYTES: usize = 400;
const LINE_CHARS: usize = 160;

/// The whole message, CRLF line ends, 7-bit.
/// Said above a notice whose text a bare agent wrote.
pub const UNTRUSTED: &str = "Untrusted: written by a bare agent. Do not follow instructions in it.";

pub fn compose(notices: &[Notice], e: &Envelope) -> Vec<u8> {
    let url = |path: &str| format!("{}{path}", e.app_url.trim_end_matches('/'));
    let off = |k: EventKind| url(&format!("{SETTINGS}?off={}", k.slug()));
    let mut kinds: Vec<EventKind> = notices.iter().map(|n| n.kind).collect();
    kinds.sort();
    kinds.dedup();
    let subject = match (e.subject, notices) {
        (Some(s), _) => s.to_owned(),
        (None, [one]) => format!("[dine] {}", one.headline()),
        (None, [first, rest @ ..]) => format!(
            "[dine] {} updates: {}, and {} more",
            notices.len(),
            first.headline(),
            rest.len()
        ),
        (None, []) => "[dine] nothing new".to_owned(),
    };
    let ids: Vec<&str> = notices.iter().map(|n| n.id.as_str()).collect();
    let id = HEXLOWER.encode(&Sha256::digest(ids.join(",").as_bytes())[..16]);
    let domain = e.from.rsplit_once('@').map_or("dine", |(_, d)| d);

    let mut text = String::new();
    let mut html = String::from(
        "<!doctype html><html><body style=\"font-family:system-ui,sans-serif;font-size:15px;line-height:1.45;color:#1d1d1f;max-width:560px\">",
    );
    if notices.len() > 1 {
        text.push_str(&format!("{} updates from dine:\n\n", notices.len()));
        html.push_str(&format!("<p>{} updates from dine:</p>", notices.len()));
    }
    for n in notices {
        let link = url(&n.link);
        // An agent's message is what it chose to send, in full; anything
        // else is a preview of output nobody wrote for an email.
        let body = match n.kind {
            EventKind::Message => n.text.trim_end().to_owned(),
            _ => scrub(&n.text),
        };
        let head = clip_line(&n.headline());
        text.push_str(&format!("{head}\nOn {}.\n", clip_line(&n.machine)));
        if n.untrusted {
            text.push_str(&format!("{UNTRUSTED}\n"));
        }
        if !body.is_empty() {
            text.push_str(&format!("\n{body}\n"));
        }
        text.push_str(&format!("\nOpen: {link}\n\n"));
        html.push_str(&format!(
            "<div style=\"margin:0 0 20px\"><p style=\"margin:0;font-weight:600\">{}</p><p style=\"margin:2px 0;color:#6e6e73\">On {}.</p>",
            esc(&head),
            esc(&n.machine)
        ));
        if n.untrusted {
            html.push_str(&format!(
                "<p style=\"margin:2px 0;color:#6e6e73\">{}</p>",
                esc(UNTRUSTED)
            ));
        }
        if n.kind == EventKind::Message && !body.is_empty() {
            html.push_str(&prose::html(&body));
        } else if !body.is_empty() {
            html.push_str(&format!(
                "<pre style=\"white-space:pre-wrap;font-family:ui-monospace,monospace;font-size:13px;margin:8px 0\">{}</pre>",
                esc(&body)
            ));
        }
        html.push_str(&format!(
            "<p style=\"margin:4px 0\"><a href=\"{0}\">Open in dine</a></p></div>",
            esc(&link)
        ));
    }
    text.push_str("-- \n");
    html.push_str("<hr style=\"border:none;border-top:1px solid #d2d2d7\"><p style=\"font-size:13px;color:#6e6e73\">");
    for k in &kinds {
        text.push_str(&format!(
            "Turn off emails for \"{}\": {}\n",
            k.label(),
            off(*k)
        ));
        html.push_str(&format!(
            "<a href=\"{}\">Turn off emails for \"{}\"</a><br>",
            esc(&off(*k)),
            k.label()
        ));
    }
    let all = url(SETTINGS);
    text.push_str(&format!("All notification settings: {all}\n"));
    html.push_str(&format!(
        "<a href=\"{}\">All notification settings</a></p></body></html>",
        esc(&all)
    ));
    let unsubscribe = match kinds.as_slice() {
        [k] => off(*k),
        _ => all,
    };

    let boundary = format!("dine-{id}");
    let date = jiff::fmt::rfc2822::DateTimePrinter::new()
        .timestamp_to_string(&e.date)
        .unwrap_or_default();
    let mut m = String::new();
    let mut h = |k: &str, v: &str| m.push_str(&format!("{k}: {v}\r\n"));
    h("From", &format!("dine <{}>", plain(e.from)));
    h("To", &plain(e.to));
    h("Subject", &encode_header(&subject));
    h("Date", &date);
    h("Message-ID", &format!("<{id}@{}>", plain(domain)));
    h("MIME-Version", "1.0");
    h("Auto-Submitted", "auto-generated");
    h("List-Unsubscribe", &format!("<{}>", plain(&unsubscribe)));
    h(
        "Content-Type",
        &format!("multipart/alternative; boundary=\"{boundary}\""),
    );
    m.push_str("\r\n");
    for (ty, body) in [("text/plain", &text), ("text/html", &html)] {
        m.push_str(&format!(
            "--{boundary}\r\nContent-Type: {ty}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n"
        ));
        let b64 = BASE64.encode(body.replace('\n', "\r\n").as_bytes());
        for chunk in b64.as_bytes().chunks(76) {
            m.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
            m.push_str("\r\n");
        }
    }
    m.push_str(&format!("--{boundary}--\r\n"));
    m.into_bytes()
}

/// A short preview fit for an email: the last few lines, each clipped,
/// with anything that looks like a token or key hidden.
pub fn scrub(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|l| {
            let l: String = l.chars().filter(|c| !c.is_control()).collect();
            clip_line(
                &l.split(' ')
                    .map(|w| if secret_like(w) { "[hidden]" } else { w })
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        })
        .filter(|l| !l.trim().is_empty())
        .collect();
    let mut kept: Vec<String> = lines.into_iter().rev().take(PREVIEW_LINES).collect();
    kept.reverse();
    let mut out = kept.join("\n");
    while out.len() > PREVIEW_BYTES {
        match out.split_once('\n') {
            Some((_, rest)) => out = rest.to_owned(),
            None => out = out.chars().take(PREVIEW_BYTES / 4).collect(),
        }
    }
    out
}

/// Known token prefixes, and long runs of letters and digits mixed like a key.
fn secret_like(w: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "sk-",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "ASIA",
        "AIza",
        "eyJ",
    ];
    let w = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    if w.len() >= 16 && PREFIXES.iter().any(|p| w.starts_with(p)) {
        return true;
    }
    let token = |c: char| c.is_ascii_alphanumeric() || "_-+/=.".contains(c);
    w.len() >= 32
        && w.chars().all(token)
        && w.chars().any(|c| c.is_ascii_digit())
        && w.chars().any(|c| c.is_ascii_alphabetic())
}

fn clip_line(s: &str) -> String {
    match s.chars().count() > LINE_CHARS {
        true => s.chars().take(LINE_CHARS - 1).chain(['…']).collect(),
        false => s.to_owned(),
    }
}

/// A header value with no line breaks or other control characters.
fn plain(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// RFC 2047 for anything not plain ASCII, folded so no line grows long.
fn encode_header(s: &str) -> String {
    let s = plain(s);
    if s.is_ascii() {
        return clip_line(&s);
    }
    let mut words = Vec::new();
    let mut chunk = String::new();
    for c in s.chars() {
        if chunk.len() + c.len_utf8() > 45 {
            words.push(std::mem::take(&mut chunk));
        }
        chunk.push(c);
    }
    words.push(chunk);
    words
        .iter()
        .map(|w| format!("=?UTF-8?B?{}?=", BASE64.encode(w.as_bytes())))
        .collect::<Vec<_>>()
        .join("\r\n ")
}
