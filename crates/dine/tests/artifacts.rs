//! Documents agents publish with `dine artifact publish`: what is kept,
//! who sees and deletes it, and how an HTML one is made safe to show.

use dine::artifacts::{Begin, MAX_HTML, Publish, Publisher, Store, UPLOAD_IDLE_MS};
use dine::authz::Principal;
use dine_proto::artifacts::FileDecl;
use dine_proto::artifacts::{CHUNK, Format, MAX_PER_SANDBOX, MAX_TITLE};
use dine_proto::profile::Role;

fn store() -> Store {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    Store::new(std::env::temp_dir().join(format!("dine-artifacts-{}-{n}", std::process::id())))
}

fn bobs_sandbox() -> Publisher {
    Publisher {
        workspace: "bob00001".parse().unwrap(),
        agent: Some("bob00001".parse().unwrap()),
        agent_title: "Weekly report".into(),
        owner: Some("bob@example.com".into()),
        run: None,
        untrusted: false,
    }
}

fn file(name: &str, content: &str) -> Publish {
    Publish {
        file: name.into(),
        content: content.into(),
        title: None,
    }
}

/// The fleet's list of people the tests' documents are seen by.
fn users() -> dine::artifacts::Users {
    [
        ("alice@example.com", Role::Member),
        ("bob@example.com", Role::Member),
        ("carol@example.com", Role::Owner),
    ]
    .into_iter()
    .map(|(e, r)| (e.to_owned(), r))
    .collect()
}

trait As {
    fn list_as(&self, p: &Principal) -> Vec<dine_proto::artifacts::Artifact>;
    fn get_as(
        &self,
        p: &Principal,
        id: &str,
    ) -> Result<(dine_proto::artifacts::Artifact, String), String>;
    fn delete_as(&self, p: &Principal, id: &str) -> Result<(), String>;
}

impl As for Store {
    fn list_as(&self, p: &Principal) -> Vec<dine_proto::artifacts::Artifact> {
        self.list(p, &users())
    }
    fn get_as(
        &self,
        p: &Principal,
        id: &str,
    ) -> Result<(dine_proto::artifacts::Artifact, String), String> {
        self.get(p, &users(), id)
    }
    fn delete_as(&self, p: &Principal, id: &str) -> Result<(), String> {
        self.delete(p, &users(), id)
    }
}

fn user(email: &str, role: Role) -> Principal {
    Principal::User {
        email: email.into(),
        role,
    }
}

#[test]
fn a_published_document_is_listed_and_read_back_whole() {
    let s = store();
    let a = s
        .publish(
            &bobs_sandbox(),
            file("report.md", "# Q3\n\nAll good."),
            1_000,
        )
        .unwrap();
    assert_eq!(a.format, Format::Markdown);
    assert_eq!(a.size, 15);
    assert_eq!(a.owner.as_deref(), Some("bob@example.com"));
    assert_eq!(a.created_ms, 1_000);
    let bob = user("bob@example.com", Role::Member);
    assert_eq!(s.list_as(&bob), vec![a.clone()]);
    let (got, body) = s.get_as(&bob, &a.id).unwrap();
    assert_eq!(got, a);
    assert_eq!(body, "# Q3\n\nAll good.");
}

#[test]
fn a_person_sees_and_deletes_only_their_own_sandboxes_documents() {
    let s = store();
    let a = s
        .publish(&bobs_sandbox(), file("report.md", "hi"), 1)
        .unwrap();
    let alice = user("alice@example.com", Role::Member);
    assert!(s.list_as(&alice).is_empty());
    // Someone else's document is answered like one that does not exist.
    assert_eq!(
        s.get_as(&alice, &a.id).unwrap_err(),
        s.get_as(&alice, "0123456789abcdef").unwrap_err()
    );
    assert!(s.delete_as(&alice, &a.id).is_err());
    // Nor does an owner-role person: a person sees only their own.
    let owner = user("carol@example.com", Role::Owner);
    assert!(s.list_as(&owner).is_empty());
    assert!(s.delete_as(&owner, &a.id).is_err());
    // The owner at the machine sees and deletes everyone's.
    assert_eq!(s.list_as(&Principal::Owner).len(), 1);
    s.delete_as(&Principal::Owner, &a.id).unwrap();
    assert!(s.list_as(&Principal::Owner).is_empty());
    assert!(s.get_as(&Principal::Owner, &a.id).is_err());
}

#[test]
fn ids_that_are_not_the_machines_own_never_reach_the_disk() {
    let s = store();
    s.publish(&bobs_sandbox(), file("a.md", "x"), 1).unwrap();
    for id in [
        "../../etc/passwd",
        "",
        "ABCDEF0123456789",
        "0123456789abcdef/",
    ] {
        assert!(s.get_as(&Principal::Owner, id).is_err(), "{id}");
        assert!(s.delete_as(&Principal::Owner, id).is_err(), "{id}");
    }
    assert_eq!(s.list_as(&Principal::Owner).len(), 1);
}

#[test]
fn a_document_empty_or_of_another_kind_is_refused_and_not_kept() {
    let s = store();
    assert!(s.publish(&bobs_sandbox(), file("e.md", " \n "), 1).is_err());
    let e = s
        .publish(&bobs_sandbox(), file("run.sh", "echo hi"), 1)
        .unwrap_err();
    assert!(e.contains(".md") && e.contains(".html"), "{e}");
    assert!(s.list_as(&Principal::Owner).is_empty());
}

#[test]
fn a_sandbox_keeps_only_so_many_documents_and_others_are_not_held_back() {
    let s = store();
    for i in 0..MAX_PER_SANDBOX {
        s.publish(&bobs_sandbox(), file("a.md", "x"), i as u64)
            .unwrap();
    }
    let e = s
        .publish(&bobs_sandbox(), file("a.md", "x"), 0)
        .unwrap_err();
    assert!(e.contains("delete"), "{e}");
    let other = Publisher {
        workspace: "other001".parse().unwrap(),
        ..bobs_sandbox()
    };
    s.publish(&other, file("a.md", "x"), 0).unwrap();
}

#[test]
fn the_format_follows_the_extension_and_the_title_the_document() {
    let s = store();
    let pick = |name: &str, content: &str, title: Option<&str>| {
        let p = Publish {
            title: title.map(str::to_owned),
            ..file(name, content)
        };
        let a = s.publish(&bobs_sandbox(), p, 1).unwrap();
        (a.format, a.title)
    };
    assert_eq!(
        pick("r.md", "# Q3 report\n\nbody", None),
        (Format::Markdown, "Q3 report".into())
    );
    assert_eq!(
        pick("NOTES.MARKDOWN", "no heading", None),
        (Format::Markdown, "NOTES".into())
    );
    assert_eq!(
        pick("notes.txt", "plain", None),
        (Format::Markdown, "notes".into())
    );
    assert_eq!(
        pick(
            "p.html",
            "<html><head><TITLE>Sales &amp; costs</TITLE></head><h1>x</h1></html>",
            None
        ),
        (Format::Html, "Sales & costs".into())
    );
    assert_eq!(
        pick("p.htm", "<h1 class=x>Big <b>news</b></h1>", None),
        (Format::Html, "Big news".into())
    );
    assert_eq!(
        pick("dir/p.html", "<p>none</p>", None),
        (Format::Html, "p".into())
    );
    // A given title wins, without control characters, and long ones are cut.
    assert_eq!(
        pick("r.md", "# H", Some(" Weekly\u{1b}[31m ")),
        (Format::Markdown, "Weekly[31m".into())
    );
    let (_, long) = pick("r.md", "x", Some(&"t".repeat(MAX_TITLE + 50)));
    assert_eq!(long.chars().count(), MAX_TITLE);
}

/// An HTML document as the app gets it.
fn shown(html: &str) -> String {
    let s = store();
    let a = s.publish(&bobs_sandbox(), file("p.html", html), 1).unwrap();
    s.get_as(&Principal::Owner, &a.id).unwrap().1
}

#[test]
fn html_is_shown_without_scripts_handlers_frames_objects_or_forms() {
    let h = shown(concat!(
        "<html><head><title>T</title><script>steal()</script><style>body{display:none}</style>",
        "<link rel=stylesheet href=https://evil.example/x.css><meta http-equiv=refresh content=0;url=https://evil.example></head>",
        "<body onload=x()><h1 onclick=\"x()\">Report</h1>",
        "<img src=x onerror=\"alert(1)\"><iframe src=https://evil.example></iframe>",
        "<object data=x></object><embed src=x><form action=https://evil.example><input name=p><button>Go</button></form>",
        "<svg><script>x()</script><a xlink:href=javascript:x()>s</a></svg><math><mi>m</mi></math>",
        "<noscript><p>ns</p></noscript><template><p>tpl</p></template><base href=https://evil.example/>",
        "</body></html>"
    ));
    for bad in [
        "<script",
        "steal",
        "<style",
        "display:none",
        "<link",
        "<meta",
        "onload",
        "onclick",
        "onerror",
        "<iframe",
        "<object",
        "<embed",
        "<form",
        "<input",
        "<button",
        "<svg",
        "<math",
        "<template",
        "<base",
        "evil.example",
        "javascript:",
    ] {
        assert!(!h.to_ascii_lowercase().contains(bad), "{bad} in {h}");
    }
    assert!(h.contains("<h1>Report</h1>"), "{h}");
    // The page's <title> is not body text.
    assert!(!h.contains(">T<") && !h.starts_with('T'), "{h}");
}

#[test]
fn links_never_run_script_and_open_in_a_new_tab_without_a_handle_on_the_app() {
    let h = shown(concat!(
        "<a href=\"javascript:alert(1)\">a</a><a href=\" JaVaScRiPt:alert(1)\">b</a>",
        "<a href=\"vbscript:x\">c</a><a href=\"data:text/html,<script>x()</script>\">d</a>",
        "<a href=\"https://example.com/x\" target=_self>e</a><a href=\"mailto:a@example.com\">f</a>",
        "<a href=\"/settings/users\">g</a>"
    ));
    let lower = h.to_ascii_lowercase();
    for bad in ["javascript:", "vbscript:", "data:", "_self", "/settings"] {
        assert!(!lower.contains(bad), "{bad} in {h}");
    }
    assert!(h.contains("href=\"https://example.com/x\""), "{h}");
    assert!(h.contains("href=\"mailto:a@example.com\""), "{h}");
    let link = h.split("<a").find(|l| l.contains("example.com/x")).unwrap();
    assert!(
        link.contains("target=\"_blank\"") && link.contains("rel=\"noopener noreferrer\""),
        "{link}"
    );
}

/// What publishing says of an HTML document's links the sanitiser takes
/// the address from, so its agent can fix them: each such address, in the
/// document's order, cut short when long. A link it keeps, an anchor with
/// no address and a Markdown document say nothing.
#[test]
fn a_link_whose_address_is_removed_is_named_when_published() {
    let s = store();
    let pdf = format!("data:application/pdf;base64,{}", "JVBERi0xLjQK".repeat(40));
    let html = format!(
        "<p><a href=\"{pdf}\">Download the original PDF</a> <a href=\"https://example.com/x\">ok</a> <a name=top>top</a> <a href=\"javascript:alert(1)\">j</a> <a href=\"report.pdf\">r</a> <a href=\"mailto:alice@example.com\">m</a> <a href=\"report.pdf\">again</a></p>"
    );
    let a = s
        .publish(&bobs_sandbox(), file("p.html", &html), 1)
        .unwrap();
    assert_eq!(
        s.removed_links(&a),
        vec![
            format!("{}...", &pdf[..60]),
            "javascript:alert(1)".to_owned(),
            "report.pdf".to_owned(),
        ]
    );
    let md = s
        .publish(&bobs_sandbox(), file("r.md", "[x](data:text/html,x)"), 1)
        .unwrap();
    assert!(s.removed_links(&md).is_empty());
}

#[test]
fn only_images_over_https_or_inline_are_fetched_and_nothing_else_is_loaded() {
    let h = shown(concat!(
        "<img src=\"https://example.com/a.png\" alt=a><img src=\"http://example.com/b.png\">",
        "<img src=\"/api/c.png\"><img src=\"data:image/png;base64,iVBORw0KGgo=\" alt=d>",
        "<img src=\"data:text/html;base64,PHNjcmlwdD4=\"><img srcset=\"https://example.com/e.png 2x\">",
        "<video src=https://example.com/v.mp4></video><audio src=https://example.com/a.mp3></audio>",
        "<p style=\"background:url(https://example.com/t.png)\">p</p>"
    ));
    assert!(h.contains("src=\"https://example.com/a.png\""), "{h}");
    assert!(
        h.contains("src=\"data:image/png;base64,iVBORw0KGgo=\""),
        "{h}"
    );
    for bad in [
        "http://",
        "/api/",
        "data:text",
        "srcset",
        "<video",
        "<audio",
        "url(",
    ] {
        assert!(!h.contains(bad), "{bad} in {h}");
    }
}

#[test]
fn styles_keep_only_safe_text_properties_and_ids_and_classes_are_dropped() {
    let h = shown(concat!(
        "<p style=\"text-align: center; font-weight: bold; position: fixed; inset: 0; z-index: 9999\" ",
        "class=\"sidebar\" id=\"root\">x</p>",
        "<table><tr><th scope=col>a</th><td colspan=2 style=\"color: #000\">b</td></tr></table>"
    ));
    assert!(h.contains("text-align"), "{h}");
    assert!(h.contains("font-weight"), "{h}");
    for bad in ["position", "inset", "z-index", "sidebar", "root", "color"] {
        assert!(!h.contains(bad), "{bad} in {h}");
    }
    assert!(h.contains("colspan=\"2\""), "{h}");
}

#[test]
fn markdown_comes_back_as_written_for_the_app_to_render() {
    let s = store();
    let raw = "# Hi\n\n<script>x()</script>";
    let a = s.publish(&bobs_sandbox(), file("r.md", raw), 1).unwrap();
    assert_eq!(s.get_as(&Principal::Owner, &a.id).unwrap().1, raw);
}

/// Sends `body` the way `dine artifact publish` does: declared, then in
/// order in pieces of `CHUNK`, then finished.
fn upload(s: &Store, name: &str, body: &[u8]) -> Result<dine_proto::artifacts::Artifact, String> {
    upload_with(s, name, body, &[])
}

/// As `upload`, with the files the document refers to after it, each its
/// own part in order.
fn upload_with(
    s: &Store,
    name: &str,
    body: &[u8],
    files: &[(&str, &[u8])],
) -> Result<dine_proto::artifacts::Artifact, String> {
    let from = bobs_sandbox();
    let begin = Begin {
        file: name.into(),
        size: body.len() as u64,
        title: None,
        files: files
            .iter()
            .map(|(path, bytes)| FileDecl {
                path: (*path).into(),
                size: bytes.len() as u64,
            })
            .collect(),
    };
    let up = s.begin(&from, begin, 1)?;
    let parts = std::iter::once(body).chain(files.iter().map(|(_, b)| *b));
    for (part, bytes) in parts.enumerate() {
        for (i, piece) in bytes.chunks(CHUNK).enumerate() {
            s.put(
                &from.workspace,
                &up,
                part as u32,
                (i * CHUNK) as u64,
                piece,
                1,
            )?;
        }
    }
    s.finish(&from.workspace, &up, 1)
}

/// The whole body as the app reads it: piece after piece from offset 0.
fn read_all(s: &Store, p: &Principal, id: &str) -> Result<Vec<u8>, String> {
    read_file(s, p, id, None)
}

/// File `path` of document `id` (None: the document itself), read whole.
fn read_file(s: &Store, p: &Principal, id: &str, path: Option<&str>) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut version = None;
    loop {
        let c = s.read(p, &users(), id, path, out.len() as u64, version.as_deref())?;
        assert!(c.data.len() <= CHUNK, "a piece must fit in a frame");
        out.extend_from_slice(&c.data);
        version = Some(c.version);
        if out.len() as u64 >= c.size {
            assert_eq!(out.len() as u64, c.size);
            return Ok(out);
        }
        assert!(!c.data.is_empty(), "ended early");
    }
}

/// The upload folder's files: what an unfinished publish left on disk.
fn leftovers(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    match std::fs::read_dir(dir.join("uploads")) {
        Ok(d) => d.flatten().map(|e| e.path()).collect(),
        Err(_) => vec![],
    }
}

fn store_in(dir: &std::path::Path) -> Store {
    Store::new(dir.to_path_buf())
}

fn tmp() -> std::path::PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("dine-artifacts-up-{}-{n}", std::process::id()))
}

#[test]
fn a_document_far_larger_than_a_frame_publishes_and_reads_back_byte_identical() {
    let s = store();
    // 9 MiB plus a bit: more than twice the largest frame, and a last
    // piece that is not whole. Multi-byte characters straddle the pieces.
    let mut body = String::from("# Big report\n\n");
    while body.len() < 9 * (1 << 20) + 123 {
        body.push_str("Ünïcödé line, and some plain text after it ✓\n");
    }
    assert!(body.len() > 2 * dine_proto::frame::MAX_FRAME);
    let a = upload(&s, "big.md", body.as_bytes()).unwrap();
    assert_eq!(
        (a.size, a.title.as_str()),
        (body.len() as u64, "Big report")
    );
    let bob = user("bob@example.com", Role::Member);
    assert_eq!(read_all(&s, &bob, &a.id).unwrap(), body.as_bytes());
    // Read in pieces, someone else's is still answered like a missing one.
    let alice = user("alice@example.com", Role::Member);
    assert_eq!(
        s.read(&alice, &users(), &a.id, None, 0, None).unwrap_err(),
        s.read(&alice, &users(), "0123456789abcdef", None, 0, None)
            .unwrap_err()
    );
}

#[test]
fn an_unfinished_or_broken_upload_keeps_nothing() {
    let dir = tmp();
    let s = store_in(&dir);
    let from = bobs_sandbox();
    let begin = |size| Begin {
        file: "r.md".into(),
        size,
        title: None,
        files: vec![],
    };
    // Half sent, then finished: refused, and nothing is kept.
    let up = s.begin(&from, begin(10), 1).unwrap();
    s.put(&from.workspace, &up, 0, 0, b"# half", 1).unwrap();
    assert!(s.finish(&from.workspace, &up, 1).is_err());
    assert!(s.list_as(&Principal::Owner).is_empty());
    assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
    // A piece out of order, or past the size it declared, ends the upload.
    let up = s.begin(&from, begin(4), 1).unwrap();
    assert!(s.put(&from.workspace, &up, 0, 2, b"ab", 1).is_err());
    assert!(s.put(&from.workspace, &up, 0, 0, b"ab", 1).is_err());
    let up = s.begin(&from, begin(4), 1).unwrap();
    assert!(s.put(&from.workspace, &up, 0, 0, b"abcde", 1).is_err());
    assert!(s.finish(&from.workspace, &up, 1).is_err());
    assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
    // Another sandbox cannot add to it or finish it.
    let up = s.begin(&from, begin(4), 1).unwrap();
    let other: dine_proto::WorkspaceId = "other001".parse().unwrap();
    assert!(s.put(&other, &up, 0, 0, b"abcd", 1).is_err());
    assert!(s.finish(&other, &up, 1).is_err());
    // Abandoned half way: gone once it has been idle long enough.
    s.put(&from.workspace, &up, 0, 0, b"ab", 1).unwrap();
    s.sweep(1 + UPLOAD_IDLE_MS + 1);
    assert!(
        s.put(&from.workspace, &up, 0, 2, b"cd", 1 + UPLOAD_IDLE_MS + 2)
            .is_err()
    );
    assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
    // And one cut off by a restart of dined is gone when it starts again.
    let up = s.begin(&from, begin(4), 1).unwrap();
    s.put(&from.workspace, &up, 0, 0, b"ab", 1).unwrap();
    assert!(!leftovers(&dir).is_empty());
    let s = store_in(&dir);
    assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
    assert!(s.finish(&from.workspace, &up, 1).is_err());
    assert!(s.list_as(&Principal::Owner).is_empty());
}

#[test]
fn a_sandbox_cannot_keep_more_than_its_quota_and_uploads_count_against_it() {
    let dir = tmp();
    let s = Store::with_quota(dir.clone(), 100);
    let from = bobs_sandbox();
    let begin = |size| Begin {
        file: "r.md".into(),
        size,
        title: None,
        files: vec![],
    };
    // Kept documents count.
    let kept = s.publish(&from, file("a.md", &"a".repeat(60)), 1).unwrap();
    let e = s.begin(&from, begin(41), 1).unwrap_err();
    assert!(e.contains("delete"), "{e}");
    // So do uploads still under way, before a byte of them arrives.
    let up = s.begin(&from, begin(30), 1).unwrap();
    assert!(s.begin(&from, begin(11), 1).is_err());
    // Another sandbox has its own.
    let other = Publisher {
        workspace: "other001".parse().unwrap(),
        ..bobs_sandbox()
    };
    s.begin(&other, begin(100), 1).unwrap();
    // A finished upload's room is the document's; a deleted one's is free again.
    s.put(&from.workspace, &up, 0, 0, &[b'b'; 30], 1).unwrap();
    s.finish(&from.workspace, &up, 1).unwrap();
    assert!(s.begin(&from, begin(11), 1).is_err());
    s.delete_as(&Principal::Owner, &kept.id).unwrap();
    s.begin(&from, begin(70), 1).unwrap();
}

#[test]
fn a_large_html_document_is_read_sanitised_in_pieces_from_one_version() {
    let s = store();
    let mut html = String::from("<h1>Big</h1><script>alert(1)</script>");
    while html.len() < 7 * (1 << 20) {
        html.push_str("<p onclick=\"x()\">row of a table</p>\n");
    }
    let a = upload(&s, "big.html", html.as_bytes()).unwrap();
    let got = String::from_utf8(read_all(&s, &Principal::Owner, &a.id).unwrap()).unwrap();
    assert!(got.starts_with("<h1>Big</h1>"), "{}", &got[..80]);
    assert!(!got.contains("script") && !got.contains("onclick"));
    assert!(got.len() > 4 * (1 << 20));
    // A piece asked of another version is refused, never spliced on.
    let first = s
        .read(&Principal::Owner, &users(), &a.id, None, 0, None)
        .unwrap();
    let e = s
        .read(
            &Principal::Owner,
            &users(),
            &a.id,
            None,
            first.data.len() as u64,
            Some("0000"),
        )
        .unwrap_err();
    assert!(e.contains("again"), "{e}");
}

#[test]
fn a_document_that_is_not_utf8_text_is_refused() {
    let s = store();
    let mut body = vec![b'a'; CHUNK + 5];
    body[CHUNK + 2] = 0xff;
    assert!(upload(&s, "bad.md", &body).unwrap_err().contains("UTF-8"));
    assert!(s.list_as(&Principal::Owner).is_empty());
}

/// The smallest real PNG (1 by 1 pixel), and other images' first bytes.
const PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R', 0, 0, 0,
    1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15, 0xc4, 0x89,
];
const SVG: &[u8] = b"<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"><script>alert(1)</script><rect width=\"10\" height=\"10\"/></svg>";

#[test]
fn an_image_is_a_document_of_its_own_kind_kept_as_sent_with_its_type() {
    let s = store();
    let cases: [(&str, &[u8], &str); 5] = [
        ("chart.png", PNG, "image/png"),
        (
            "photo.JPG",
            &[0xff, 0xd8, 0xff, 0xe0, 0, 0x10],
            "image/jpeg",
        ),
        ("anim.gif", b"GIF89a\x01\x00\x01\x00", "image/gif"),
        ("pic.webp", b"RIFF\x10\x00\x00\x00WEBPVP8 ", "image/webp"),
        ("flow.svg", SVG, "image/svg+xml"),
    ];
    for (name, bytes, media) in cases {
        let a = upload(&s, name, bytes).unwrap();
        assert_eq!(a.format, Format::Image, "{name}");
        assert_eq!(a.media.as_deref(), Some(media), "{name}");
        assert_eq!(
            read_all(&s, &Principal::Owner, &a.id).unwrap(),
            bytes,
            "{name}"
        );
    }
    // Named by its file, or as asked.
    assert_eq!(upload(&s, "q3-chart.png", PNG).unwrap().title, "q3-chart");
    // What it says it is, or refused: text named .png, an .svg with no <svg>.
    for (name, bytes) in [
        ("fake.png", &b"<html><script>x()</script>"[..]),
        ("fake.svg", b"<html><body>hi</body></html>"),
        ("fake.gif", PNG),
    ] {
        let e = upload(&s, name, bytes).unwrap_err();
        assert!(e.contains(name), "{name}: {e}");
    }
    // Never sent whole to an older app as text.
    let a = upload(&s, "x.png", PNG).unwrap();
    assert!(s.get_as(&Principal::Owner, &a.id).is_err());
}

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj << /Type /Catalog /OpenAction << /S /JavaScript /JS (app.alert(1)) >> >> endobj\n%%EOF\n";

/// A PDF can carry script, so it is kept as sent and only ever handed over
/// whole, for its reader to save: never sanitised, never sent to an older
/// app as text, never served at the address the app shows images from.
#[test]
fn a_pdf_is_a_document_of_its_own_kind_kept_as_sent_and_never_shown() {
    let s = store();
    let a = upload(&s, "Q3 report.PDF", PDF).unwrap();
    assert_eq!(a.format, Format::Pdf);
    assert_eq!(a.media.as_deref(), Some("application/pdf"));
    assert_eq!(a.title, "Q3 report");
    assert_eq!(read_all(&s, &Principal::Owner, &a.id).unwrap(), PDF);
    assert!(s.get_as(&Principal::Owner, &a.id).is_err());
    assert!(
        s.read_image(&Principal::Owner, &users(), &a.id, None, 0)
            .is_err()
    );
    // What it says it is, or refused; and it brings no files.
    let e = upload(&s, "fake.pdf", b"<html><script>x()</script>").unwrap_err();
    assert!(e.contains("fake.pdf"), "{e}");
    assert!(upload_with(&s, "r.pdf", PDF, &[("chart.png", PNG)]).is_err());
}

#[test]
fn a_documents_own_images_are_kept_with_it_and_read_by_their_path_by_whom_may_see_it() {
    let s = store();
    let md = b"# Flow\n\n![](img/flow.svg) and ![](chart.png)";
    let a = upload_with(&s, "r.md", md, &[("img/flow.svg", SVG), ("chart.png", PNG)]).unwrap();
    let listed: Vec<(&str, u64, &str)> = a
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.size, f.media.as_str()))
        .collect();
    assert_eq!(
        listed,
        [
            ("img/flow.svg", SVG.len() as u64, "image/svg+xml"),
            ("chart.png", PNG.len() as u64, "image/png")
        ]
    );
    let bob = user("bob@example.com", Role::Member);
    assert_eq!(
        read_file(&s, &bob, &a.id, Some("img/flow.svg")).unwrap(),
        SVG
    );
    assert_eq!(read_file(&s, &bob, &a.id, Some("chart.png")).unwrap(), PNG);
    assert_eq!(read_all(&s, &bob, &a.id).unwrap(), md);
    // A path it does not list, and someone who may not see it, get the same answer.
    let alice = user("alice@example.com", Role::Member);
    let missing = s
        .read(&bob, &users(), &a.id, Some("other.png"), 0, None)
        .unwrap_err();
    for (who, path) in [
        (&alice, "chart.png"),
        (&bob, "../chart.png"),
        (&bob, "/etc/passwd"),
        (&bob, ""),
    ] {
        assert_eq!(
            s.read(who, &users(), &a.id, Some(path), 0, None)
                .unwrap_err(),
            missing,
            "{path}"
        );
    }
    // They count against the sandbox's room, and go with it.
    s.delete_as(&Principal::Owner, &a.id).unwrap();
    assert!(read_file(&s, &Principal::Owner, &a.id, Some("chart.png")).is_err());
}

#[test]
fn a_documents_files_must_be_images_named_inside_its_folder_each_once() {
    let s = store();
    let refused =
        |path: &str, bytes: &[u8]| upload_with(&s, "r.md", b"# x", &[(path, bytes)]).unwrap_err();
    for path in [
        "../up.png",
        "/etc/x.png",
        "a/../../x.png",
        "https://example.com/x.png",
        "a\\b.png",
        "",
        "./",
    ] {
        refused(path, PNG);
    }
    // Paths as dine sends them: already clean.
    refused("img/./a.png", PNG);
    refused("run.sh", b"echo hi");
    refused("page.html", b"<p>x</p>");
    refused("x.png", b"not a png");
    let twice = upload_with(&s, "r.md", b"# x", &[("a.png", PNG), ("a.png", PNG)]).unwrap_err();
    assert!(twice.contains("a.png"), "{twice}");
    // An image is a document on its own, not one with files.
    assert!(upload_with(&s, "a.png", PNG, &[("b.png", PNG)]).is_err());
    assert!(s.list_as(&Principal::Owner).is_empty());
}

#[test]
fn files_count_against_the_sandboxs_quota() {
    let s = Store::with_quota(
        std::env::temp_dir().join(format!("dine-artifacts-q-{}", std::process::id())),
        100,
    );
    let from = bobs_sandbox();
    let begin = Begin {
        file: "r.md".into(),
        size: 10,
        title: None,
        files: vec![FileDecl {
            path: "a.png".into(),
            size: 91,
        }],
    };
    assert!(s.begin(&from, begin, 1).unwrap_err().contains("delete"));
}

#[test]
fn html_shows_its_own_images_and_svg_inline_but_no_other_relative_address() {
    let s = store();
    let html = br#"<h1>x</h1>
<img src="img/flow.svg" alt="flow">
<img src="./chart.png">
<img src="missing.png">
<img src="../chart.png">
<img src="data:image/svg+xml;base64,PHN2Zy8+">
<a href="chart.png">the chart</a>"#;
    let a = upload_with(
        &s,
        "p.html",
        html,
        &[("img/flow.svg", SVG), ("chart.png", PNG)],
    )
    .unwrap();
    let shown = String::from_utf8(read_all(&s, &Principal::Owner, &a.id).unwrap()).unwrap();
    assert!(
        shown.contains(r#"<img src="https://dine-file.invalid/img/flow.svg" alt="flow">"#),
        "{shown}"
    );
    assert!(
        shown.contains(r#"<img src="https://dine-file.invalid/chart.png">"#),
        "{shown}"
    );
    assert!(
        shown.contains(r#"<img src="data:image/svg+xml;base64,PHN2Zy8+">"#),
        "{shown}"
    );
    assert_eq!(shown.matches("<img>").count(), 2, "{shown}");
    assert!(
        shown.contains("<a rel=\"noopener noreferrer\" target=\"_blank\">the chart</a>"),
        "{shown}"
    );
}

/// The names of the files the store keeps in `dir`.
fn kept_files(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

#[test]
fn an_html_document_too_large_to_sanitise_in_memory_is_refused_before_a_byte_is_sent() {
    let s = store();
    let begin = |file: &str, size| Begin {
        file: file.into(),
        size,
        title: None,
        files: vec![],
    };
    let e = s
        .begin(&bobs_sandbox(), begin("big.html", MAX_HTML + 1), 1)
        .unwrap_err();
    assert!(e.contains("Markdown"), "{e}");
    // Markdown is never sanitised by dined: it has no such limit.
    s.begin(&bobs_sandbox(), begin("big.md", MAX_HTML + 1), 1)
        .unwrap();
}

#[test]
fn reading_an_image_never_sanitises_or_reads_a_document_and_reads_reuse_one_safe_copy() {
    let dir = tmp();
    let s = store_in(&dir);
    let a = upload(&s, "p.html", b"<h1>x</h1><script>x()</script>").unwrap();
    // An images-only read of an HTML document is refused before anything is made.
    let missing = s
        .read_image(&Principal::Owner, &users(), "0123456789abcdef", None, 0)
        .unwrap_err();
    assert_eq!(
        s.read_image(&Principal::Owner, &users(), &a.id, None, 0)
            .unwrap_err(),
        missing
    );
    assert!(
        !kept_files(&dir).iter().any(|f| f.contains("safe")),
        "{:?}",
        kept_files(&dir)
    );
    // Every read that starts again uses the copy this dined already made.
    read_all(&s, &Principal::Owner, &a.id).unwrap();
    let copy = |d: &std::path::Path| {
        let f = kept_files(d)
            .into_iter()
            .find(|f| f.contains("safe"))
            .unwrap();
        std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(d.join(f)).unwrap())
    };
    let first = copy(&dir);
    read_all(&s, &Principal::Owner, &a.id).unwrap();
    assert_eq!(copy(&dir), first);
    // An image is read as such.
    let png = upload(&s, "c.png", PNG).unwrap();
    let p = s
        .read_image(&Principal::Owner, &users(), &png.id, None, 0)
        .unwrap();
    assert_eq!(
        (p.data.as_slice(), p.media.as_deref()),
        (PNG, Some("image/png"))
    );
}

#[test]
fn a_safe_copy_counts_against_the_sandboxs_quota() {
    let dir = tmp();
    let s = Store::with_quota(dir.clone(), 200);
    let html = format!("<p>{}</p>", ">".repeat(40));
    let a = s
        .publish(&bobs_sandbox(), file("p.html", &html), 1)
        .unwrap();
    let begin = |size| Begin {
        file: "r.md".into(),
        size,
        title: None,
        files: vec![],
    };
    s.begin(&bobs_sandbox(), begin(150), 1).map(drop).unwrap();
    let s = Store::with_quota(dir.clone(), 200);
    read_all(&s, &Principal::Owner, &a.id).unwrap();
    // The copy (each > now &gt;) takes room of its own.
    assert!(s.begin(&bobs_sandbox(), begin(150), 1).is_err());
}

#[test]
fn nothing_is_kept_that_would_leave_the_disk_below_its_floor() {
    let s = store().with_space(|_| Some((10_000, 1_500)));
    let begin = |size| Begin {
        file: "r.md".into(),
        size,
        title: None,
        files: vec![],
    };
    // The machine's floor (5% of 10 000 MiB): 500 MiB must stay free,
    // whoever asks, counting uploads still under way from any sandbox.
    s.begin(&bobs_sandbox(), begin(900 << 20), 1).unwrap();
    let other = Publisher {
        workspace: "other001".parse().unwrap(),
        ..bobs_sandbox()
    };
    let e = s.begin(&other, begin(200 << 20), 1).unwrap_err();
    assert!(e.contains("disk"), "{e}");
    s.begin(&other, begin(50 << 20), 1).unwrap();
}

/// RUSTSEC-2026-0716 (.cargo/audit.toml): a `<set>` with a script address
/// inside `<math>` leaves nothing that runs, as dine's policy keeps neither.
#[test]
fn a_mathml_set_with_a_script_address_leaves_nothing() {
    let h = shown(
        r#"<p>x</p><math xmlns="http://www.w3.org/1998/Math/MathML"><set href="javascript:alert(1)"><mi>x</mi></set></math>"#,
    );
    let lower = h.to_ascii_lowercase();
    for bad in ["javascript:", "<set", "<math", "href"] {
        assert!(!lower.contains(bad), "{bad} in {h}");
    }
}
