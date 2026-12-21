//! Transcripts: an agent's conversation, kept on the control plane after
//! its sandbox is deleted (docs/design/transcripts.md).

use crate::{AgentMessage, WorkspaceId};
use serde::{Deserialize, Serialize};

/// The most bytes of a log one request or reply carries, so a piece fits
/// in a frame once base64 encoded.
pub const PIECE: usize = 1 << 20;
/// The most bytes one log keeps: past it, its start (`HEAD`) and its end.
pub const MAX_LOG: u64 = 64 << 20;
/// How much of the start of a log over `MAX_LOG` is kept.
pub const HEAD: u64 = 4 << 20;
/// The most bytes one transcript's logs keep, all together.
pub const MAX_TRANSCRIPT: u64 = 256 << 20;
/// The most bytes all transcripts keep, unless the fleet sets another.
pub const DEFAULT_TOTAL: u64 = 20 << 30;
/// The most of a tool's output a chat entry keeps; the raw log keeps all.
pub const RESULT_TEXT: usize = 64 << 10;
/// The longest search text.
pub const MAX_QUERY: usize = 200;

/// What is known of a workspace and its agents, sealed on the control
/// plane as one value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    pub workspace: WorkspaceId,
    pub name: String,
    /// The person it belongs to; `None`: the fleet's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The machine that ran it.
    pub machine: String,
    pub machine_name: String,
    #[serde(default)]
    pub projects: Vec<Project>,
    /// The names of the credentials it held. Never their values.
    #[serde(default)]
    pub credentials: Vec<String>,
    #[serde(default)]
    pub agents: Vec<Agent>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactRef>,
    /// Logs that were not kept, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_kept: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    /// Where it was cloned from, with no user or password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Its checked-out branch, when last seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub index: u32,
    /// `claude`, `codex`, a preset's id, or `command`.
    pub harness: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// What its owner sent it through dine (`dine send`), oldest first.
    #[serde(default)]
    pub messages: Vec<AgentMessage>,
    /// Its last reply: the last assistant text of its chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_report: Option<String>,
    /// Its harness keeps no log dine reads yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_log: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub id: String,
    pub title: String,
}

/// A stored log: `<agent>/chat.jsonl`, or `<agent>/<harness>/<file>`, the
/// harness's own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Log {
    pub name: String,
    pub size: u64,
}

/// A transcript as the control plane gives it out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    pub meta: Meta,
    pub created_ms: u64,
    pub updated_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_ms: Option<u64>,
    #[serde(default)]
    pub logs: Vec<Log>,
}

impl Transcript {
    /// All its logs' bytes.
    pub fn size(&self) -> u64 {
        self.logs.iter().map(|l| l.size).sum()
    }

    /// Whether it holds every word of `query` (case ignored) in its name,
    /// repositories, machine, prompts, messages or final reports.
    pub fn matches(&self, query: &str) -> bool {
        let hay = self.search_text().to_lowercase();
        query
            .split_whitespace()
            .all(|w| hay.contains(&w.to_lowercase()))
    }

    fn search_text(&self) -> String {
        let m = &self.meta;
        let mut s = vec![
            m.workspace.to_string(),
            m.name.clone(),
            m.machine_name.clone(),
        ];
        for p in &m.projects {
            s.push(p.name.clone());
            s.extend(p.repo.clone());
            s.extend(p.branch.clone());
        }
        for a in &m.agents {
            s.push(a.title.clone());
            s.push(a.harness.clone());
            s.extend(a.prompt.clone());
            s.extend(a.final_report.clone());
            s.extend(a.messages.iter().map(|m| m.text.clone()));
        }
        s.join("\n")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Text,
    Thinking,
    /// A tool call: `tool` names it, `text` is its input.
    Tool,
    /// A tool's output.
    Result,
}

/// One entry of a chat (`<agent>/chat.jsonl`, one per line).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Unix milliseconds, when the log says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    pub role: Role,
    pub kind: Kind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// Whether `name` is a log's name: `<agent>/chat.jsonl`, or
/// `<agent>/<harness>/` then at most four more parts, each of letters,
/// digits, `.`, `_`, `-`, not starting with `.` or `-`.
pub fn log_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    let part = |p: &str| {
        !p.is_empty()
            && p.len() <= 200
            && !p.starts_with(['.', '-'])
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    };
    let agent = parts
        .first()
        .is_some_and(|a| !a.is_empty() && a.len() <= 9 && a.bytes().all(|c| c.is_ascii_digit()));
    name.len() <= 512
        && agent
        && match parts.len() {
            2 => parts[1] == "chat.jsonl",
            3..=6 => {
                matches!(parts[1], "claude" | "codex" | "pi") && parts[2..].iter().all(|p| part(p))
            }
            _ => false,
        }
}

/// A chat as Markdown: who said what, tool calls and their output in
/// fenced blocks.
pub fn markdown(t: &Transcript, chats: &[(u32, Vec<Entry>)]) -> String {
    let m = &t.meta;
    let mut out = format!("# {}\n\n", m.name);
    out.push_str(&format!("- Workspace: `{}`\n", m.workspace));
    out.push_str(&format!("- Machine: {}\n", m.machine_name));
    for p in &m.projects {
        out.push_str(&format!(
            "- Project: {}{}{}\n",
            p.name,
            p.repo
                .as_ref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default(),
            p.branch
                .as_ref()
                .map(|b| format!(", branch `{b}`"))
                .unwrap_or_default(),
        ));
    }
    if !m.credentials.is_empty() {
        out.push_str(&format!("- Credentials: {}\n", m.credentials.join(", ")));
    }
    for a in &m.agents {
        out.push_str(&format!(
            "\n## Agent {}: {} ({})\n\n",
            a.index, a.title, a.harness
        ));
        let entries = chats
            .iter()
            .find(|(i, _)| *i == a.index)
            .map(|(_, e)| e.as_slice());
        // The chat says the prompt itself when it holds the person's words.
        let said = entries.is_some_and(|e| {
            e.iter()
                .any(|e| e.role == Role::User && e.kind == Kind::Text)
        });
        if let Some(p) = a.prompt.as_ref().filter(|_| !said) {
            out.push_str(&format!("**Prompt**\n\n{p}\n\n"));
        }
        match entries {
            Some(entries) => {
                for e in entries {
                    out.push_str(&entry_markdown(e));
                }
            }
            None if a.no_log => out.push_str("_Its harness keeps no log dine reads yet._\n\n"),
            None => out.push_str("_No conversation was captured._\n\n"),
        }
        if !a.messages.is_empty() {
            out.push_str("### Messages sent through dine\n\n");
            for msg in &a.messages {
                let state = match (msg.delivered_ms, msg.read_ms) {
                    (_, Some(_)) => "read",
                    (Some(_), None) => "delivered",
                    (None, None) => "not delivered",
                };
                out.push_str(&format!("- ({state}) {}\n", msg.text));
            }
            out.push('\n');
        }
    }
    out
}

fn fence(text: &str) -> String {
    let mut ticks = "```".to_owned();
    while text.contains(&ticks) {
        ticks.push('`');
    }
    format!("{ticks}\n{}\n{ticks}\n\n", text.trim_end())
}

/// One entry of a chat as Markdown.
pub fn entry_markdown(e: &Entry) -> String {
    match (e.role, e.kind) {
        (Role::User, Kind::Text) => format!("**User**\n\n{}\n\n", e.text.trim_end()),
        (Role::System, _) => format!("_{}_\n\n", e.text.trim_end()),
        (_, Kind::Text) => format!("**Assistant**\n\n{}\n\n", e.text.trim_end()),
        (_, Kind::Thinking) => format!(
            "<details><summary>Thinking</summary>\n\n{}\n\n</details>\n\n",
            e.text.trim_end()
        ),
        (_, Kind::Tool) => format!(
            "**Tool: {}**\n\n{}",
            e.tool.as_deref().unwrap_or("tool"),
            fence(&e.text)
        ),
        (_, Kind::Result) => format!("**Result**\n\n{}", fence(&e.text)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The app writes an entry as Markdown the same way (web/src/transcripts-view.ts).
    #[test]
    fn an_entry_is_written_as_markdown_as_the_app_writes_it() {
        #[derive(Deserialize)]
        struct Case {
            entry: Entry,
            markdown: String,
        }
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../../web/src/transcript-md-cases.json"))
                .unwrap();
        assert!(!cases.is_empty());
        for c in cases {
            assert_eq!(entry_markdown(&c.entry), c.markdown, "{:?}", c.entry);
        }
    }

    #[test]
    fn log_names_are_fixed_shapes_with_no_way_out() {
        for ok in [
            "0/chat.jsonl",
            "3/claude/0b5b8f1e-1c1d-4c1b-9b1a-2f1e1d1c1b1a.jsonl",
            "0/claude/0b5b8f1e-1c1d-4c1b-9b1a-2f1e1d1c1b1a/subagents/agent-a1.jsonl",
            "1/codex/2026/12/20/rollout-x.jsonl",
            "0/pi/s.jsonl",
        ] {
            assert!(log_name(ok), "{ok}");
        }
        for bad in [
            "",
            "0",
            "chat.jsonl",
            "x/chat.jsonl",
            "0/../chat.jsonl",
            "0/claude/../../etc/passwd",
            "0/claude/.hidden",
            "0/claude/a/b/c/d/e",
            "0/other/x.jsonl",
            "/0/chat.jsonl",
            "0/claude/",
            "0/claude/a b",
            "0/chat.jsonl/x",
            "0/pi/-n.jsonl",
        ] {
            assert!(!log_name(bad), "{bad}");
        }
    }
}
