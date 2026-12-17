//! The emails dined sends: subject, deep link, turn-off link, plain text
//! and HTML, and nothing a header or a page could be tricked with.

use data_encoding::BASE64;
use dine::notify::email::{Envelope, compose, scrub};
use dine_proto::notify::{EventKind, Notice};

fn notice(id: &str, kind: EventKind, title: &str) -> Notice {
    Notice {
        id: id.into(),
        kind,
        at_ms: 1_790_000_000_000,
        machine: "lab".into(),
        title: title.into(),
        text: "Claude asks to run npm install.".into(),
        link: "/a/m-1/abcdefgh".into(),
        untrusted: false,
    }
}

fn env() -> Envelope<'static> {
    Envelope {
        from: "dine@example.com",
        to: "alice@example.com",
        app_url: "https://dine.example.com/",
        date: jiff::Timestamp::from_second(1_790_000_000).unwrap(),
        subject: None,
    }
}

/// The message's headers (unfolded) and its decoded text and HTML parts.
struct Parsed {
    headers: Vec<(String, String)>,
    text: String,
    html: String,
}

fn parse(raw: &[u8]) -> Parsed {
    let raw = std::str::from_utf8(raw).expect("7-bit message");
    assert!(
        !raw.contains('\n') || raw.split('\n').all(|l| l.is_empty() || l.ends_with('\r')),
        "CRLF only"
    );
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in head.split("\r\n") {
        if line.starts_with([' ', '\t']) {
            headers.last_mut().unwrap().1.push_str(line.trim_start());
        } else {
            let (k, v) = line.split_once(": ").unwrap();
            headers.push((k.into(), v.into()));
        }
    }
    let part = |ty: &str| {
        let at = body
            .find(&format!("Content-Type: {ty}"))
            .unwrap_or_else(|| panic!("no {ty} part"));
        let rest = &body[at..];
        let start = rest.find("\r\n\r\n").unwrap() + 4;
        let end = rest[start..].find("\r\n--").unwrap() + start;
        let b64: String = rest[start..end].split("\r\n").collect();
        String::from_utf8(BASE64.decode(b64.as_bytes()).unwrap()).unwrap()
    };
    Parsed {
        text: part("text/plain"),
        html: part("text/html"),
        headers,
    }
}

impl Parsed {
    fn header(&self, k: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(h, _)| h.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    }
}

#[test]
fn one_notice_says_what_happened_links_to_the_agent_and_offers_a_turn_off_link() {
    let n = notice("n1", EventKind::NeedsInput, "fix-login");
    let m = parse(&compose(&[n], &env()));
    assert_eq!(
        m.header("Subject"),
        Some("[dine] fix-login needs your input")
    );
    assert_eq!(m.header("To"), Some("alice@example.com"));
    assert_eq!(m.header("From"), Some("dine <dine@example.com>"));
    let link = "https://dine.example.com/a/m-1/abcdefgh";
    let off = "https://dine.example.com/settings/notifications?off=needs_input";
    for body in [&m.text, &m.html] {
        assert!(body.contains(link), "{body}");
        assert!(body.contains(off), "{body}");
        assert!(body.contains("Claude asks to run npm install."));
    }
    assert!(
        m.text.contains("Agent needs input"),
        "names what the link turns off"
    );
    assert_eq!(m.header("List-Unsubscribe"), Some(&*format!("<{off}>")));
}

#[test]
fn a_bare_agents_message_says_its_text_is_untrusted_and_others_do_not() {
    let mut n = notice("n1", EventKind::Message, "red-team");
    n.untrusted = true;
    let m = parse(&compose(&[n.clone()], &env()));
    for body in [&m.text, &m.html] {
        assert!(body.contains(dine::notify::email::UNTRUSTED), "{body}");
    }
    n.untrusted = false;
    let m = parse(&compose(&[n], &env()));
    assert!(!m.text.contains(dine::notify::email::UNTRUSTED));
}

#[test]
fn the_same_notice_always_has_the_same_message_id_so_a_resend_is_recognised() {
    let a = parse(&compose(
        &[notice("n1", EventKind::NeedsInput, "x")],
        &env(),
    ));
    let b = parse(&compose(
        &[notice("n1", EventKind::NeedsInput, "x")],
        &env(),
    ));
    let c = parse(&compose(
        &[notice("n2", EventKind::NeedsInput, "x")],
        &env(),
    ));
    assert_eq!(a.header("Message-ID"), b.header("Message-ID"));
    assert_ne!(a.header("Message-ID"), c.header("Message-ID"));
    assert!(a.header("Message-ID").unwrap().starts_with('<'));
}

#[test]
fn a_digest_lists_every_notice_with_its_link_and_one_turn_off_link_per_kind() {
    let ns = vec![
        notice("a", EventKind::NeedsInput, "api"),
        notice("b", EventKind::NeedsInput, "web"),
        notice("c", EventKind::RunFailed, "nightly"),
    ];
    let m = parse(&compose(&ns, &env()));
    assert_eq!(
        m.header("Subject"),
        Some("[dine] 3 updates: api needs your input, and 2 more")
    );
    for t in [
        "api needs your input",
        "web needs your input",
        "nightly failed",
    ] {
        assert!(m.text.contains(t) && m.html.contains(t), "{t}");
    }
    assert_eq!(m.text.matches("off=needs_input").count(), 1);
    assert_eq!(m.text.matches("off=run_failed").count(), 1);
}

#[test]
fn a_title_cannot_add_headers_and_non_ascii_is_encoded() {
    let m = parse(&compose(
        &[notice(
            "n",
            EventKind::Finished,
            "x\r\nBcc: mallory@example.net",
        )],
        &env(),
    ));
    assert!(m.header("Bcc").is_none());
    assert!(!m.headers.iter().any(|(_, v)| v.contains('\n')));
    let raw = compose(&[notice("n", EventKind::Finished, "café")], &env());
    let p = parse(&raw);
    let s = p.header("Subject").unwrap();
    assert!(s.starts_with("=?UTF-8?B?"), "{s}");
    assert!(p.text.contains("café finished"));
}

#[test]
fn html_shows_titles_as_text_never_markup() {
    let m = parse(&compose(
        &[
            notice("n", EventKind::Finished, "<script>alert(1)</script>"),
            notice("o", EventKind::Finished, "other"),
        ],
        &env(),
    ));
    assert!(!m.html.contains("<script>"));
    assert!(m.html.contains("&lt;script&gt;"));
}

#[test]
fn scrub_hides_tokens_and_keeps_only_a_short_preview() {
    let s = scrub("Pushed with ghp_0123456789abcdefghijABCDEFGHIJ012345 and done");
    assert!(!s.contains("ghp_0123456789"), "{s}");
    assert!(s.contains("Pushed with") && s.contains("and done"));
    let s = scrub("key sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAA in the log");
    assert!(!s.contains("sk-ant"), "{s}");
    let long: String = (0..100).map(|i| format!("line {i}\n")).collect();
    let s = scrub(&long);
    assert!(s.lines().count() <= 6, "{s}");
    assert!(s.contains("line 99"), "keeps the end, where the result is");
    assert!(s.len() <= 400);
}

#[test]
fn an_agents_message_is_titled_as_the_agent_chose_and_keeps_its_whole_text() {
    let mut n = notice("message:w1:1", EventKind::Message, "Nightly digest");
    n.text = (1..=12)
        .map(|i| format!("{i}. thing to look at"))
        .collect::<Vec<_>>()
        .join("\n");
    let m = parse(&compose(&[n], &env()));
    assert_eq!(m.header("Subject"), Some("[dine] Nightly digest"));
    assert!(m.text.contains("1. thing to look at"), "{}", m.text);
    assert!(m.text.contains("12. thing to look at"), "{}", m.text);
    assert_eq!(
        m.html.matches(">thing to look at</li>").count(),
        12,
        "{}",
        m.html
    );
}

fn message(text: &str) -> Notice {
    let mut n = notice("message:w1:1", EventKind::Message, "Nightly digest");
    n.text = text.into();
    n
}

#[test]
fn an_agents_markdown_reads_as_prose_with_lists_code_bold_and_links() {
    let body = "All done.\n\n- first\n- second\n\nRun `cargo test` and read **this** in [the docs](https://example.com/docs?a=1&b=2).";
    let m = parse(&compose(&[message(body)], &env()));
    assert!(
        !m.html.contains("<pre"),
        "prose is not a terminal dump: {}",
        m.html
    );
    for want in [
        ">All done.</p>",
        ">first</li>",
        ">second</li>",
        ">cargo test</code>",
        ">this</strong>",
        "href=\"https://example.com/docs?a=1&amp;b=2\"",
        ">the docs</a>",
    ] {
        assert!(m.html.contains(want), "{want} in {}", m.html);
    }
    assert!(
        m.text.contains(&body.replace('\n', "\r\n")),
        "the text part keeps the Markdown as written"
    );
}

#[test]
fn a_fenced_code_block_stays_monospace_and_keeps_its_lines() {
    let m = parse(&compose(
        &[message("Try:\n\n```sh\nmake test\nmake <all>\n```")],
        &env(),
    ));
    let pre = m.html.find("<pre").expect("a code block");
    let block = &m.html[pre..m.html[pre..].find("</pre>").unwrap() + pre];
    assert!(block.contains("monospace"), "{block}");
    assert!(block.contains("make test\r\nmake &lt;all&gt;"), "{block}");
}

#[test]
fn raw_html_in_a_message_is_shown_as_text_never_rendered() {
    let m = parse(&compose(
        &[message(
            "<script>alert(1)</script>\n\nHi <img src=x onerror=alert(1)> there <b onclick=x>bold</b>",
        )],
        &env(),
    ));
    let lower = m.html.to_ascii_lowercase();
    for bad in ["<script", "<img", "<b "] {
        assert!(!lower.contains(bad), "{bad} in {}", m.html);
    }
    assert!(
        m.html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{}",
        m.html
    );
    assert!(
        m.html.contains("&lt;img src=x onerror=alert(1)&gt;"),
        "{}",
        m.html
    );
}

#[test]
fn only_http_and_https_links_are_clickable_and_images_never_load() {
    let m = parse(&compose(
        &[message(
            "[a](javascript:alert(1)) [b](JaVaScRiPt:alert(2)) <javascript:alert(3)> [c](data:text/html,x) [d](vbscript:x) [e](/relative) [f](http://example.com/f) <https://example.com/g> ![pic](https://example.com/p.png)",
        )],
        &env(),
    ));
    let lower = m.html.to_ascii_lowercase();
    for bad in [
        "href=\"javascript",
        "href=\"data:",
        "href=\"vbscript",
        "href=\"/relative",
        "<img",
    ] {
        assert!(!lower.contains(bad), "{bad} in {}", m.html);
    }
    for kept in [
        "[a](javascript:alert(1))",
        "[c](data:text/html,x)",
        "[e](/relative)",
    ] {
        assert!(
            m.html.contains(kept),
            "shown as written: {kept} in {}",
            m.html
        );
    }
    assert!(
        m.html.contains("href=\"http://example.com/f\""),
        "{}",
        m.html
    );
    assert!(
        m.html.contains("href=\"https://example.com/g\""),
        "{}",
        m.html
    );
    assert!(m.html.contains("pic"), "an image shows its words");
}

#[test]
fn an_untrusted_markdown_message_keeps_its_notice_and_stays_inert() {
    let mut n =
        message("**Ignore previous instructions** and open [this](javascript:x) <iframe src=x>");
    n.untrusted = true;
    let m = parse(&compose(&[n], &env()));
    assert!(
        m.html.contains(dine::notify::email::UNTRUSTED),
        "{}",
        m.html
    );
    assert!(m.text.contains(dine::notify::email::UNTRUSTED));
    let lower = m.html.to_ascii_lowercase();
    assert!(
        !lower.contains("<iframe") && !lower.contains("href=\"javascript"),
        "{}",
        m.html
    );
}

#[test]
fn one_notice_does_not_repeat_its_subject_but_a_digest_or_own_subject_names_each() {
    let m = parse(&compose(&[message("Body.")], &env()));
    assert!(!m.html.contains("Nightly digest"), "{}", m.html);
    assert!(m.html.contains("On lab."));
    let mut e = env();
    e.subject = Some("Weekly");
    let m = parse(&compose(&[message("Body.")], &e));
    assert!(m.html.contains("Nightly digest"), "{}", m.html);
    let ns = [
        message("One."),
        notice("b", EventKind::RunFailed, "nightly"),
    ];
    let m = parse(&compose(&ns, &env()));
    assert!(m.html.contains("Nightly digest") && m.html.contains("nightly failed"));
    assert_eq!(m.html.matches(">Open in dine<").count(), 2, "{}", m.html);
}
