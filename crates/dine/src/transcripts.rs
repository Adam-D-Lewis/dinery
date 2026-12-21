//! Turning an agent's harness log into what a transcript keeps
//! (docs/design/transcripts.md): where each harness keeps its log, the log
//! scrubbed of secrets, cut to the limit by whole lines, and the chat made
//! from it (`dine_proto::transcripts::Entry`, one per line).

use dine_proto::Harness;
use dine_proto::transcripts::{Entry, Kind, RESULT_TEXT, Role};
use serde_json::Value;

/// The logs dine reads, by harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogKind {
    Claude,
    Codex,
    Pi,
}

impl LogKind {
    pub fn of(h: &Harness) -> Option<LogKind> {
        match h {
            Harness::Claude => Some(LogKind::Claude),
            Harness::Codex => Some(LogKind::Codex),
            Harness::Preset { id } if id == "pi" => Some(LogKind::Pi),
            _ => None,
        }
    }

    /// The part of a log's name after the agent: `claude`, `codex`, `pi`.
    pub fn word(self) -> &'static str {
        match self {
            LogKind::Claude => "claude",
            LogKind::Codex => "codex",
            LogKind::Pi => "pi",
        }
    }

    /// The folder its logs are in, under the agent's home, for an agent
    /// working in `cwd` (an absolute path).
    pub fn folder(self, cwd: &str) -> anyhow::Result<String> {
        Ok(match self {
            LogKind::Claude => format!(
                ".claude/projects/{}",
                crate::work_pack::claude_project_dir(cwd)?
            ),
            LogKind::Codex => ".codex/sessions".into(),
            LogKind::Pi => format!(
                ".pi/agent/sessions/--{}--",
                cwd.trim_start_matches('/').replace(['/', ':'], "-")
            ),
        })
    }

    /// Whether `path` (relative to `folder`) is one of this agent's logs:
    /// for Claude Code, its session and that session's subagents; for
    /// Codex, a rollout; for Pi, a session.
    pub fn takes(self, path: &str, session_id: &str) -> bool {
        if !path.ends_with(".jsonl") || path.split('/').any(|p| p.is_empty() || p.starts_with('.'))
        {
            return false;
        }
        match self {
            LogKind::Claude => {
                path == format!("{session_id}.jsonl") || path.starts_with(&format!("{session_id}/"))
            }
            LogKind::Codex => path
                .rsplit('/')
                .next()
                .is_some_and(|f| f.starts_with("rollout-")),
            LogKind::Pi => !path.contains('/'),
        }
    }

    /// Whether the chat is made from this log: the session itself, not
    /// a Claude Code subagent's.
    pub fn chat_from(self, path: &str) -> bool {
        match self {
            LogKind::Claude => !path.contains('/'),
            LogKind::Codex | LogKind::Pi => true,
        }
    }
}

/// `raw`'s lines, each kept byte for byte unless it holds a secret, which
/// is masked (`work_pack::scrub`, and for JSON lines the value rewritten
/// by `work_pack::transcript`, so signed thinking holding one is left out).
pub fn scrub_log(raw: &[u8], known: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    for line in raw.split_inclusive(|&b| b == b'\n') {
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        let mut probe = body.to_vec();
        if !crate::work_pack::scrub(&mut probe, known) && !escaped_secret(body, known) {
            out.extend_from_slice(line);
            continue;
        }
        // The project folder is left as it is: `from` and `to` are one.
        let cleaned = crate::work_pack::transcript(body, "/", "/", known);
        out.extend_from_slice(&cleaned);
    }
    out
}

/// A `known` value written escaped inside a JSON string (`\"`, `\\`, `\u..`).
fn escaped_secret(line: &[u8], known: &[Vec<u8>]) -> bool {
    if !line.contains(&b'\\') {
        return false;
    }
    let Ok(v) = serde_json::from_slice::<Value>(line) else {
        return false;
    };
    // Compared as the parsed strings read, not as escaped.
    strings(&v).any(|s| crate::work_pack::scrub(&mut s.as_bytes().to_vec(), known))
}

fn strings(v: &Value) -> Box<dyn Iterator<Item = &str> + '_> {
    match v {
        Value::String(s) => Box::new(std::iter::once(s.as_str())),
        Value::Array(a) => Box::new(a.iter().flat_map(strings)),
        Value::Object(o) => Box::new(
            o.iter()
                .flat_map(|(k, v)| std::iter::once(k.as_str()).chain(strings(v))),
        ),
        _ => Box::new(std::iter::empty()),
    }
}

/// The line put where a log's middle was left out.
pub fn cut_note(left_out: u64) -> Vec<u8> {
    let note = serde_json::json!({
        "type": "dine_note",
        "text": format!("{left_out} bytes of this log were left out here: it was over the limit"),
    });
    let mut b = serde_json::to_vec(&note).expect("a value serializes");
    b.push(b'\n');
    b
}

/// `head` (a log's first bytes) and `tail` (its last), cut to whole lines
/// and joined with a note of what is left out between them, in at most
/// `max` bytes. `size` is the whole log's.
pub fn head_and_tail(head: &[u8], tail: &[u8], size: u64, max: u64) -> Vec<u8> {
    let head = &head[..head.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)];
    let tail = match tail.iter().position(|&b| b == b'\n') {
        // A tail read from the log's start is whole.
        _ if tail.len() as u64 >= size => tail,
        Some(i) => &tail[i + 1..],
        None => &[],
    };
    let note_room = 200;
    let room = (max as usize).saturating_sub(head.len() + note_room);
    let tail = match tail.len() > room {
        true => {
            let from = tail.len() - room;
            match tail[from..].iter().position(|&b| b == b'\n') {
                Some(i) => &tail[from + i + 1..],
                None => &[],
            }
        }
        false => tail,
    };
    let left_out = size.saturating_sub((head.len() + tail.len()) as u64);
    let mut out = head.to_vec();
    out.extend(cut_note(left_out));
    out.extend_from_slice(tail);
    out
}

/// A log cut to at most `max` bytes by whole lines, keeping its start
/// (`head`) and its end.
pub fn cap(log: Vec<u8>, head: u64, max: u64) -> Vec<u8> {
    if log.len() as u64 <= max {
        return log;
    }
    let h = (head as usize).min(log.len());
    head_and_tail(&log[..h], &log[h..], log.len() as u64, max)
}

/// The chat entries of a log's lines, one JSON per line.
pub fn chat_lines(kind: LogKind, raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in raw.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let entries = match v.get("type").and_then(Value::as_str) {
            Some("dine_note") => vec![Entry {
                at: None,
                role: Role::System,
                kind: Kind::Text,
                text: str_of(&v, "text"),
                tool: None,
            }],
            _ => match kind {
                LogKind::Claude => claude(&v),
                LogKind::Codex => codex(&v),
                LogKind::Pi => pi(&v),
            },
        };
        for e in entries {
            out.extend(serde_json::to_vec(&e).expect("an entry serializes"));
            out.push(b'\n');
        }
    }
    out
}

/// The last thing the assistant said in a chat.
pub fn final_report(chat: &[u8]) -> Option<String> {
    chat.split(|&b| b == b'\n')
        .rev()
        .filter_map(|l| serde_json::from_slice::<Entry>(l).ok())
        .find(|e| e.role == Role::Assistant && e.kind == Kind::Text && !e.text.trim().is_empty())
        .map(|e| e.text)
}

fn str_of(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn at(v: &Value) -> Option<u64> {
    let ts = v.get("timestamp")?;
    if let Some(ms) = ts.as_u64() {
        return Some(ms);
    }
    let t: jiff::Timestamp = ts.as_str()?.parse().ok()?;
    u64::try_from(t.as_millisecond()).ok()
}

fn cut(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut i = max;
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        let more = s.len() - i;
        s.truncate(i);
        s.push_str(&format!("\n... {more} more bytes in the raw log"));
    }
    s
}

/// A tool's input for people: a shell command as it is, else its JSON.
fn input_text(input: &Value) -> String {
    let input = match input {
        // Codex sends its arguments as a JSON string.
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.clone())),
        v => v.clone(),
    };
    for k in ["command", "cmd"] {
        match input.get(k) {
            Some(Value::String(c)) => return c.clone(),
            Some(Value::Array(a)) => {
                let words: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
                return words.join(" ");
            }
            _ => {}
        }
    }
    match input {
        Value::String(s) => s,
        v => serde_json::to_string_pretty(&v).unwrap_or_default(),
    }
}

/// The text of a tool's output: a string, or its text blocks.
fn output_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                Some("text" | "input_text" | "output_text") => {
                    b.get("text").and_then(Value::as_str).map(str::to_owned)
                }
                Some("image") => Some("[image]".into()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(o) => o
            .get("content")
            .or_else(|| o.get("output"))
            .map(output_text)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn entry(at: Option<u64>, role: Role, kind: Kind, text: String, tool: Option<String>) -> Entry {
    let text = match kind {
        Kind::Result | Kind::Tool => cut(text, RESULT_TEXT),
        _ => text,
    };
    Entry {
        at,
        role,
        kind,
        text,
        tool,
    }
}

fn claude(v: &Value) -> Vec<Entry> {
    let role = match v.get("type").and_then(Value::as_str) {
        Some("user") => Role::User,
        Some("assistant") => Role::Assistant,
        _ => return Vec::new(),
    };
    let meta = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
    if meta("isMeta") || meta("isSidechain") {
        return Vec::new();
    }
    let at = at(v);
    let Some(content) = v.get("message").and_then(|m| m.get("content")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match content {
        Value::String(s) if !s.trim().is_empty() => {
            out.push(entry(at, role, Kind::Text, s.clone(), None))
        }
        Value::Array(blocks) => {
            for b in blocks {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let t = str_of(b, "text");
                        if !t.trim().is_empty() {
                            out.push(entry(at, role, Kind::Text, t, None));
                        }
                    }
                    Some("thinking") => {
                        let t = str_of(b, "thinking");
                        if !t.trim().is_empty() {
                            out.push(entry(at, role, Kind::Thinking, t, None));
                        }
                    }
                    Some("tool_use") => out.push(entry(
                        at,
                        Role::Assistant,
                        Kind::Tool,
                        input_text(b.get("input").unwrap_or(&Value::Null)),
                        Some(str_of(b, "name")),
                    )),
                    Some("tool_result") => out.push(entry(
                        at,
                        Role::User,
                        Kind::Result,
                        output_text(b.get("content").unwrap_or(&Value::Null)),
                        None,
                    )),
                    Some("image") => out.push(entry(at, role, Kind::Text, "[image]".into(), None)),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

fn pi(v: &Value) -> Vec<Entry> {
    if v.get("type").and_then(Value::as_str) != Some("message") {
        return Vec::new();
    }
    let at = at(v);
    let Some(m) = v.get("message") else {
        return Vec::new();
    };
    let content = m.get("content").unwrap_or(&Value::Null);
    match m.get("role").and_then(Value::as_str) {
        Some("toolResult") => {
            return vec![entry(
                at,
                Role::User,
                Kind::Result,
                output_text(content),
                m.get("toolName").and_then(Value::as_str).map(str::to_owned),
            )];
        }
        Some("user") | Some("assistant") => {}
        _ => return Vec::new(),
    }
    let role = match m.get("role").and_then(Value::as_str) {
        Some("user") => Role::User,
        _ => Role::Assistant,
    };
    let mut out = Vec::new();
    match content {
        Value::String(s) if !s.trim().is_empty() => {
            out.push(entry(at, role, Kind::Text, s.clone(), None))
        }
        Value::Array(blocks) => {
            for b in blocks {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let t = str_of(b, "text");
                        if !t.trim().is_empty() {
                            out.push(entry(at, role, Kind::Text, t, None));
                        }
                    }
                    Some("thinking") => {
                        let t = str_of(b, "thinking");
                        if !t.trim().is_empty() {
                            out.push(entry(at, role, Kind::Thinking, t, None));
                        }
                    }
                    Some("toolCall") => out.push(entry(
                        at,
                        Role::Assistant,
                        Kind::Tool,
                        input_text(b.get("arguments").unwrap_or(&Value::Null)),
                        Some(str_of(b, "name")),
                    )),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

/// What Codex puts in a user message that its user never typed.
fn codex_context(text: &str) -> bool {
    let t = text.trim_start();
    [
        "<environment_context>",
        "<user_instructions>",
        "<permissions",
        "# AGENTS.md",
    ]
    .iter()
    .any(|p| t.starts_with(p))
}

fn codex(v: &Value) -> Vec<Entry> {
    if v.get("type").and_then(Value::as_str) != Some("response_item") {
        return Vec::new();
    }
    let at = at(v);
    let Some(p) = v.get("payload") else {
        return Vec::new();
    };
    match p.get("type").and_then(Value::as_str) {
        Some("message") => {
            let role = match p.get("role").and_then(Value::as_str) {
                Some("user") => Role::User,
                Some("assistant") => Role::Assistant,
                _ => return Vec::new(),
            };
            let text = output_text(p.get("content").unwrap_or(&Value::Null));
            match text.trim().is_empty() {
                true => Vec::new(),
                false if role == Role::User && codex_context(&text) => {
                    vec![entry(at, Role::System, Kind::Text, text, None)]
                }
                false => vec![entry(at, role, Kind::Text, text, None)],
            }
        }
        Some("reasoning") => {
            let text = p
                .get("summary")
                .and_then(Value::as_array)
                .map(|s| {
                    s.iter()
                        .filter_map(|x| x.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n\n")
                })
                .unwrap_or_default();
            match text.trim().is_empty() {
                true => Vec::new(),
                false => vec![entry(at, Role::Assistant, Kind::Thinking, text, None)],
            }
        }
        Some("function_call" | "custom_tool_call" | "local_shell_call") => {
            let input = p
                .get("arguments")
                .or_else(|| p.get("input"))
                .or_else(|| p.get("action"))
                .unwrap_or(&Value::Null);
            let name = p.get("name").and_then(Value::as_str).unwrap_or("shell");
            vec![entry(
                at,
                Role::Assistant,
                Kind::Tool,
                input_text(input),
                Some(name.to_owned()),
            )]
        }
        Some("function_call_output" | "custom_tool_call_output") => {
            let out = p.get("output").unwrap_or(&Value::Null);
            let text = match out {
                // Its output is often JSON in a string: `{"output": ...}`.
                Value::String(s) => serde_json::from_str::<Value>(s)
                    .ok()
                    .filter(Value::is_object)
                    .map(|o| output_text(&o))
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| s.clone()),
                o => output_text(o),
            };
            vec![entry(at, Role::User, Kind::Result, text, None)]
        }
        _ => Vec::new(),
    }
}

/// The folder a Codex rollout's first line (`session_meta`) names.
pub fn codex_cwd(first_line: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(first_line).ok()?;
    (v.get("type")?.as_str()? == "session_meta")
        .then(|| v.get("payload")?.get("cwd")?.as_str().map(str::to_owned))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(kind: LogKind, raw: &str) -> Vec<Entry> {
        chat_lines(kind, raw.as_bytes())
            .split(|&b| b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_slice(l).unwrap())
            .collect()
    }

    #[test]
    fn claude_code_s_session_becomes_a_chat() {
        let raw = include_str!("../../dine-guest/src/fixtures/claude.jsonl");
        let e = entries(LogKind::Claude, raw);
        assert_eq!(e[0].role, Role::User);
        assert_eq!(e[0].text, "Say hi");
        assert!(e[0].at.is_some());
        let tool = e.iter().find(|e| e.kind == Kind::Tool).unwrap();
        assert_eq!(
            (tool.tool.as_deref(), tool.text.as_str()),
            (Some("Bash"), "cargo test")
        );
        let result = e.iter().find(|e| e.kind == Kind::Result).unwrap();
        assert_eq!(result.text, "test result: ok. 12 passed");
        // A subagent's note and the meta caveat are not the conversation.
        assert!(
            !e.iter()
                .any(|e| e.text.contains("subagent") || e.text.contains("Caveat"))
        );
        assert_eq!(
            final_report(&chat_lines(LogKind::Claude, raw.as_bytes())).as_deref(),
            Some("| crate | tests |\n|---|---|\n| dine | 12 |")
        );
    }

    #[test]
    fn pi_s_session_becomes_a_chat() {
        let raw = include_str!("../../dine-guest/src/fixtures/pi.jsonl");
        let e = entries(LogKind::Pi, raw);
        let kinds: Vec<(Role, Kind)> = e.iter().map(|e| (e.role, e.kind)).collect();
        assert_eq!(
            kinds,
            [
                (Role::User, Kind::Text),
                (Role::Assistant, Kind::Thinking),
                (Role::Assistant, Kind::Text),
                (Role::Assistant, Kind::Tool),
                (Role::User, Kind::Result),
                (Role::Assistant, Kind::Text),
            ]
        );
        assert_eq!(e[3].text, "npm test");
    }

    #[test]
    fn codex_s_rollout_becomes_a_chat() {
        let raw = [
            r#"{"timestamp":"2026-12-20T09:00:00.000Z","type":"session_meta","payload":{"id":"r-1","cwd":"/workspace/widget"}}"#,
            r#"{"timestamp":"2026-12-20T09:00:00.100Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>cwd</environment_context>"}]}}"#,
            r#"{"timestamp":"2026-12-20T09:00:00.200Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"fix the build"}]}}"#,
            r#"{"timestamp":"2026-12-20T09:00:01.000Z","type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"Look at the error."}]}}"#,
            r#"{"timestamp":"2026-12-20T09:00:02.000Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"bash\",\"-lc\",\"make\"]}","call_id":"c1"}}"#,
            r#"{"timestamp":"2026-12-20T09:00:03.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"{\"output\":\"ok\",\"metadata\":{\"exit_code\":0}}"}}"#,
            r#"{"timestamp":"2026-12-20T09:00:04.000Z","type":"event_msg","payload":{"type":"agent_message","message":"Fixed."}}"#,
            r#"{"timestamp":"2026-12-20T09:00:04.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Fixed."}]}}"#,
        ]
        .join("\n");
        assert_eq!(
            codex_cwd(raw.lines().next().unwrap().as_bytes()).as_deref(),
            Some("/workspace/widget")
        );
        let e = entries(LogKind::Codex, &raw);
        let shown: Vec<(Role, Kind, &str)> = e
            .iter()
            .map(|e| (e.role, e.kind, e.text.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    Role::System,
                    Kind::Text,
                    "<environment_context>cwd</environment_context>"
                ),
                (Role::User, Kind::Text, "fix the build"),
                (Role::Assistant, Kind::Thinking, "Look at the error."),
                (Role::Assistant, Kind::Tool, "bash -lc make"),
                (Role::User, Kind::Result, "ok"),
                (Role::Assistant, Kind::Text, "Fixed."),
            ]
        );
    }

    #[test]
    fn a_line_with_no_secret_is_kept_byte_for_byte() {
        let raw = b"{\"b\":1,  \"a\":\"x\"}\n{\"msg\":\"token: ghp_abcdefghijklmnopqrstuvwxyz\"}\nnot json\n";
        let out = scrub_log(raw, &[]);
        let lines: Vec<&[u8]> = out.split_inclusive(|&b| b == b'\n').collect();
        assert_eq!(lines[0], b"{\"b\":1,  \"a\":\"x\"}\n");
        assert!(!String::from_utf8_lossy(lines[1]).contains("abcdefghij"));
        assert_eq!(lines[2], b"not json\n");
    }

    #[test]
    fn a_known_value_escaped_in_json_is_masked() {
        let known = vec![b"pa\"ss-wo\"rd".to_vec()];
        let raw = br#"{"text":"the value is pa\"ss-wo\"rd"}"#;
        let out = String::from_utf8(scrub_log(raw, &known)).unwrap();
        assert!(!out.contains("ss-wo"), "{out}");
    }

    #[test]
    fn a_capped_log_keeps_whole_lines_at_both_ends() {
        let mut log = Vec::new();
        for i in 0..1000 {
            log.extend(format!("{{\"n\":{i}}}\n").into_bytes());
        }
        let out = cap(log.clone(), 100, 1000);
        assert!(out.len() <= 1000, "{}", out.len());
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("{\"n\":0}\n"));
        assert!(s.ends_with("{\"n\":999}\n"));
        assert!(s.contains("left out"));
        for l in s.lines() {
            serde_json::from_str::<Value>(l).unwrap();
        }
        assert_eq!(cap(log.clone(), 100, 1 << 20), log);
    }

    #[test]
    fn only_the_agent_s_own_files_are_its_logs() {
        let sid = "0b5b8f1e-1c1d-4c1b-9b1a-2f1e1d1c1b1a";
        assert!(LogKind::Claude.takes(&format!("{sid}.jsonl"), sid));
        assert!(LogKind::Claude.takes(&format!("{sid}/subagents/agent-a1.jsonl"), sid));
        assert!(!LogKind::Claude.takes("00000000-0000-0000-0000-000000000000.jsonl", sid));
        assert!(!LogKind::Claude.takes(&format!("{sid}/../x.jsonl"), sid));
        assert!(LogKind::Codex.takes("2026/12/20/rollout-1.jsonl", ""));
        assert!(!LogKind::Codex.takes("2026/12/20/history.jsonl", ""));
        assert!(LogKind::Pi.takes("s.jsonl", ""));
        assert!(!LogKind::Pi.takes(".s.jsonl", ""));
    }
}
