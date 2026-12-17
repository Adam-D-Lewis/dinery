//! The email for one notice, or a digest of several: plain text and simple
//! HTML, a deep link into the app for each, and a link that turns off that
//! kind of email. Nothing from a notice reaches a header unchecked.

use data_encoding::{BASE64, HEXLOWER};
use dine_proto::notify::{EventKind, Notice};
use sha2::{Digest, Sha256};

use super::prose::{self, ACCENT, LINE, MUTED, RULE, esc};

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
    // A single notice's headline is the subject the reader just saw.
    let heads = notices.len() > 1 || e.subject.is_some();
    let mut html = String::new();
    if notices.len() > 1 {
        text.push_str(&format!("{} updates from dine:\n\n", notices.len()));
        html.push_str(&format!(
            "<p class=\"{MUTED}\" style=\"margin:0 0 24px;font-size:13px;color:{GREY}\">{} updates from dine</p>",
            notices.len()
        ));
    }
    for (i, n) in notices.iter().enumerate() {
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
        if i > 0 {
            html.push_str(&format!(
                "<hr class=\"{RULE}\" style=\"border:none;border-top:1px solid {LINE};margin:28px 0\">"
            ));
        }
        if heads {
            html.push_str(&format!(
                "<p style=\"margin:0 0 2px;font-size:17px;line-height:1.35;font-weight:600\">{}</p>",
                esc(&head)
            ));
        }
        html.push_str(&format!(
            "<p class=\"{MUTED}\" style=\"margin:0 0 16px;font-size:13px;color:{GREY}\">On {}.</p>",
            esc(&n.machine)
        ));
        if n.untrusted {
            html.push_str(&format!(
                "<p class=\"{WARN}\" style=\"margin:0 0 16px;padding:10px 12px;font-size:13px;line-height:1.45;color:#6b4a00;background:#fff7e0;border:1px solid #f0d58c;border-radius:8px\">{}</p>",
                esc(UNTRUSTED)
            ));
        }
        if !body.is_empty() {
            html.push_str(&match n.kind {
                EventKind::Message => prose::html(&body),
                _ => prose::code_block(&body),
            });
        }
        html.push_str(&button(&link, "Open in dine"));
    }
    text.push_str("-- \n");
    let mut foot = Vec::new();
    for k in &kinds {
        text.push_str(&format!(
            "Turn off emails for \"{}\": {}\n",
            k.label(),
            off(*k)
        ));
        foot.push((format!("Turn off emails for \"{}\"", k.label()), off(*k)));
    }
    let all = url(SETTINGS);
    text.push_str(&format!("All notification settings: {all}\n"));
    foot.push(("All notification settings".to_owned(), all.clone()));
    let html = page(&html, &foot);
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

const GREY: &str = "#5d6570";
const INK: &str = "#14181d";
const FONT: &str = "-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif";
const CARD: &str = "dk";
const GROUND: &str = "dg";
const WARN: &str = "dw";
const BUTTON: &str = "db";

/// Dark mode for the mail apps that honour it; the inline light colours
/// are what everything else shows, and invert cleanly where an app forces
/// dark. The narrow-screen rule trims the card's padding on phones.
const STYLE: &str = "<style>\
:root{color-scheme:light dark;supported-color-schemes:light dark}\
@media (prefers-color-scheme:dark){\
.dg{background:#0d1013!important}\
.dk{background:#161a1f!important;border-color:#2c333a!important;color:#eef0f1!important}\
.dm{color:#99a1ab!important}\
.dl{color:#a3b6ff!important}\
.dc{background:#20262d!important;border-color:#2c333a!important;color:#e6e9ec!important}\
.dr{border-color:#2c333a!important}\
.dw{background:#2a2208!important;border-color:#5c4a12!important;color:#f3d58a!important}\
.db{background:#3d63dd!important}\
}\
@media (max-width:600px){.dp{padding:24px 20px!important}.do{padding:16px 10px!important}}\
</style>";

/// The whole HTML page: `inner` on a centred card, `foot` as small
/// links below it. Tables, as Outlook lays out nothing else.
fn page(inner: &str, foot: &[(String, String)]) -> String {
    let links = foot
        .iter()
        .map(|(label, href)| {
            format!(
                "<a class=\"{MUTED}\" href=\"{}\" style=\"color:{GREY};text-decoration:underline;white-space:nowrap\">{}</a>",
                esc(href),
                esc(label)
            )
        })
        .collect::<Vec<_>>()
        .join("<br>");
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<meta name=\"color-scheme\" content=\"light dark\"><meta name=\"supported-color-schemes\" content=\"light dark\">\
{STYLE}</head>\
<body class=\"{GROUND}\" style=\"margin:0;padding:0;background:#f3f4f6;-webkit-text-size-adjust:100%\">\
<table role=\"presentation\" class=\"{GROUND}\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" bgcolor=\"#f3f4f6\" style=\"background:#f3f4f6\"><tr>\
<td class=\"do\" align=\"center\" style=\"padding:32px 16px\">\
<!--[if mso]><table role=\"presentation\" width=\"580\" align=\"center\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\"><tr><td><![endif]-->\
<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"max-width:580px\">\
<tr><td class=\"{MUTED}\" style=\"padding:0 4px 12px;font-family:{FONT};font-size:14px;font-weight:600;letter-spacing:0.2px;color:{GREY}\">dine</td></tr>\
<tr><td class=\"{CARD} dp\" bgcolor=\"#ffffff\" style=\"padding:32px 36px;background:#ffffff;border:1px solid {LINE};border-radius:12px;font-family:{FONT};font-size:15px;line-height:1.6;color:{INK};text-align:left;word-wrap:break-word;overflow-wrap:break-word\">{inner}</td></tr>\
<tr><td style=\"padding:20px 8px 0;font-family:{FONT};font-size:12px;line-height:1.7;color:{GREY};text-align:center\" class=\"{MUTED}\">{links}</td></tr>\
</table>\
<!--[if mso]></td></tr></table><![endif]-->\
</td></tr></table></body></html>"
    )
}

/// A button that holds up in Gmail, Apple Mail and Outlook: the cell
/// carries the colour, the link the padding, and Outlook's own spacers
/// give it height where it ignores the link's padding.
fn button(href: &str, label: &str) -> String {
    format!(
        "<table role=\"presentation\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"margin:8px 0 0\"><tr>\
<td class=\"{BUTTON}\" bgcolor=\"{ACCENT}\" style=\"background:{ACCENT};border-radius:8px\">\
<a href=\"{}\" style=\"display:inline-block;padding:11px 22px;font-family:{FONT};font-size:15px;font-weight:600;line-height:20px;color:#ffffff;text-decoration:none;border-radius:8px;mso-padding-alt:0\">\
<!--[if mso]><i style=\"mso-font-width:150%;mso-text-raise:22pt\" hidden>&#8202;&#8202;</i><![endif]-->\
<span style=\"mso-text-raise:11pt\">{}</span>\
<!--[if mso]><i style=\"mso-font-width:150%\" hidden>&#8202;&#8202;&#8203;</i><![endif]-->\
</a></td></tr></table>",
        esc(href),
        esc(label)
    )
}
