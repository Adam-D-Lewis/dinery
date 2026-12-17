//! An agent's message, written in Markdown, as HTML for an email: prose in
//! the reader's font, with lists, quotes, tables, `code` and code blocks.
//! The text may come from anyone, so nothing in it becomes markup on its
//! own: raw HTML is shown as text, a link is clickable only to an http or
//! https address (anything else shows as written), and images never load
//! (one shows as a link to its picture). Every element is styled inline,
//! as mail apps drop style sheets.

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Names the style sheet's dark-mode rules match (see `email`).
pub const MUTED: &str = "dm";
pub const CODE: &str = "dc";
pub const LINK: &str = "dl";
pub const RULE: &str = "dr";

pub const MONO: &str = "ui-monospace,SFMono-Regular,Menlo,Consolas,'Liberation Mono',monospace";
pub const ACCENT: &str = "#2d4fc0";
pub const LINE: &str = "#e3e6ea";
const CODE_BG: &str = "#f3f4f6";

/// `md` as a run of HTML blocks.
pub fn html(md: &str) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_TASKLISTS);
    let mut out = String::new();
    // Inside a link or image that is shown as written: how deep.
    let mut skip = 0usize;
    let mut in_head = false;
    for (ev, range) in Parser::new_ext(md, opts).into_offset_iter() {
        if skip > 0 {
            match ev {
                Event::Start(_) => skip += 1,
                Event::End(_) => skip -= 1,
                _ => {}
            }
            continue;
        }
        match ev {
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. })
                if !web(&dest_url) =>
            {
                out.push_str(&esc(&md[range]));
                skip = 1;
            }
            Event::Start(Tag::CodeBlock(_)) => out.push_str(&pre()),
            Event::End(TagEnd::CodeBlock) => out.push_str("</pre>"),
            Event::Start(Tag::TableHead) => {
                in_head = true;
                out.push_str("<tr>");
            }
            Event::End(TagEnd::TableHead) => {
                in_head = false;
                out.push_str("</tr>");
            }
            Event::Start(Tag::TableCell) => out.push_str(&format!(
                "<{} class=\"{RULE}\" style=\"padding:6px 10px;border:1px solid {LINE};text-align:left;vertical-align:top{}\">",
                cell(in_head),
                if in_head { ";font-weight:600" } else { "" }
            )),
            Event::End(TagEnd::TableCell) => out.push_str(&format!("</{}>", cell(in_head))),
            Event::Start(t) => out.push_str(&open(t)),
            Event::End(t) => out.push_str(close(t)),
            Event::Text(t) => out.push_str(&esc(&t)),
            Event::Code(t) => out.push_str(&format!(
                "<code class=\"{CODE}\" style=\"font-family:{MONO};font-size:0.9em;background:{CODE_BG};border-radius:4px;padding:1px 5px\">{}</code>",
                esc(&t)
            )),
            Event::Html(t) | Event::InlineHtml(t) => out.push_str(&esc(&t)),
            Event::SoftBreak => out.push('\n'),
            Event::HardBreak => out.push_str("<br>"),
            Event::Rule => out.push_str(&format!(
                "<hr class=\"{RULE}\" style=\"border:none;border-top:1px solid {LINE};margin:20px 0\">"
            )),
            Event::TaskListMarker(done) => out.push_str(if done { "&#9745; " } else { "&#9744; " }),
            Event::InlineMath(t) | Event::DisplayMath(t) | Event::FootnoteReference(t) => {
                out.push_str(&esc(&t))
            }
        }
    }
    out
}

/// Text shown as it is, in monospace: a code block.
pub fn code_block(text: &str) -> String {
    format!("{}{}</pre>", pre(), esc(text))
}

fn pre() -> String {
    format!(
        "<pre class=\"{CODE}\" style=\"margin:0 0 16px;padding:12px 14px;background:{CODE_BG};border:1px solid {LINE};border-radius:8px;font-family:{MONO};font-size:13px;line-height:1.5;white-space:pre-wrap;word-break:break-word;overflow-wrap:anywhere\">"
    )
}

fn cell(head: bool) -> &'static str {
    if head { "th" } else { "td" }
}

fn open(t: Tag) -> String {
    match t {
        Tag::Paragraph => "<p style=\"margin:0 0 16px\">".into(),
        Tag::Heading { level, .. } => {
            let size = match level {
                HeadingLevel::H1 => 20,
                HeadingLevel::H2 => 18,
                _ => 16,
            };
            format!(
                "<p style=\"margin:24px 0 8px;font-size:{size}px;line-height:1.3;font-weight:600\">"
            )
        }
        Tag::BlockQuote(_) => format!(
            "<blockquote class=\"{MUTED} {RULE}\" style=\"margin:0 0 16px;padding:0 0 0 14px;border-left:3px solid {LINE};color:#5d6570\">"
        ),
        Tag::List(Some(1)) => "<ol style=\"margin:0 0 16px;padding:0 0 0 24px\">".into(),
        Tag::List(Some(n)) => {
            format!("<ol start=\"{n}\" style=\"margin:0 0 16px;padding:0 0 0 24px\">")
        }
        Tag::List(None) => "<ul style=\"margin:0 0 16px;padding:0 0 0 24px\">".into(),
        Tag::Item => "<li style=\"margin:0 0 6px\">".into(),
        Tag::Table(_) => format!(
            "<table role=\"presentation\" class=\"{RULE}\" cellpadding=\"0\" cellspacing=\"0\" style=\"border-collapse:collapse;margin:0 0 16px;font-size:14px;border:1px solid {LINE}\">"
        ),
        Tag::TableRow => "<tr>".into(),
        Tag::Emphasis => "<em>".into(),
        Tag::Strong => "<strong style=\"font-weight:600\">".into(),
        Tag::Strikethrough => "<s>".into(),
        Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => format!(
            "<a class=\"{LINK}\" href=\"{}\" style=\"color:{ACCENT};text-decoration:underline\">",
            esc(&dest_url)
        ),
        _ => String::new(),
    }
}

fn close(t: TagEnd) -> &'static str {
    match t {
        TagEnd::Paragraph | TagEnd::Heading(_) => "</p>",
        TagEnd::BlockQuote(_) => "</blockquote>",
        TagEnd::List(true) => "</ol>",
        TagEnd::List(false) => "</ul>",
        TagEnd::Item => "</li>",
        TagEnd::Table => "</table>",
        TagEnd::TableRow => "</tr>",
        TagEnd::Emphasis => "</em>",
        TagEnd::Strong => "</strong>",
        TagEnd::Strikethrough => "</s>",
        TagEnd::Link | TagEnd::Image => "</a>",
        _ => "",
    }
}

/// An address a mail reader can safely open: http or https only.
fn web(url: &str) -> bool {
    let u = url.trim_start().to_ascii_lowercase();
    u.starts_with("https://") || u.starts_with("http://")
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
