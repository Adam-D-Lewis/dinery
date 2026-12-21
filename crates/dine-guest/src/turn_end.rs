//! What an agent's turn ending means: done, waiting for the person, or
//! waiting for background work of its own that wakes it again.
//!
//! An agent that ends its turn by asking the person something in plain text
//! ("Want me to deploy it?", "Holding for your notes on cut 3.") is waiting
//! just as much as one at a permission prompt, but its harness reports only
//! that the turn ended. The turn's last message decides, read by fixed rules
//! (no model, nothing leaves the sandbox): its closing sentences ask the
//! person a question, ask for notes, approval or a decision, or say the
//! agent is holding for them. An offer after finished work ("Done. Next I
//! could add caching.") is not waiting.

use dine_proto::AgentStatus;

/// The status a turn-end hook's input (its JSON on stdin) means. Claude
/// Code's Stop hook lists background work still in flight
/// (`background_tasks`): then the agent is working. The turn's last
/// message comes from the hook (`last_assistant_message`, Gemini CLI's
/// `prompt_response`, Codex's `last-assistant-message`), else from the
/// transcript it names (`transcript_path`, Claude Code's format).
pub fn status(hook: &str) -> AgentStatus {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(hook) else {
        return AgentStatus::Idle;
    };
    if v["background_tasks"]
        .as_array()
        .is_some_and(|t| !t.is_empty())
    {
        return AgentStatus::Working;
    }
    let message = [
        "last_assistant_message",
        "prompt_response",
        "last-assistant-message",
    ]
    .iter()
    .find_map(|k| v[*k].as_str().map(str::to_owned))
    .or_else(|| {
        let t = std::fs::read_to_string(v["transcript_path"].as_str()?).ok()?;
        crate::answer::claude(&t, 0)
    });
    match message.is_some_and(|m| waits_for_person(&m)) {
        true => AgentStatus::NeedsInput,
        false => AgentStatus::Idle,
    }
}

/// Whether a turn's last message ends waiting for the person.
pub fn waits_for_person(message: &str) -> bool {
    let sentences = sentences(message);
    let n = sentences.len();
    sentences
        .iter()
        .enumerate()
        .skip(n.saturating_sub(2))
        .any(|(i, s)| asks(s, i + 1 == n))
}

/// The message's sentences, lower case, without code blocks or Markdown
/// marks. A line break ends a sentence, so each list item is one.
fn sentences(message: &str) -> Vec<String> {
    let mut prose = String::new();
    let mut in_code = false;
    for line in message.lines() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        if !in_code {
            prose.push_str(line);
            prose.push('\n');
        }
    }
    let prose = prose
        .to_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'")
        .replace(['*', '_', '`', '#', '>'], "");
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = prose.chars().peekable();
    while let Some(c) = chars.next() {
        let end = match c {
            '\n' => true,
            '.' | '!' | '?' => {
                cur.push(c);
                chars.peek().is_none_or(|n| n.is_whitespace())
            }
            _ => {
                cur.push(c);
                false
            }
        };
        if end {
            let s = cur
                .trim()
                .trim_start_matches(['-', '+', ' '])
                .trim()
                .to_owned();
            if s.chars().any(char::is_alphanumeric) {
                out.push(s);
            }
            cur.clear();
        }
    }
    let s = cur.trim().trim_start_matches(['-', '+', ' ']).trim();
    if s.chars().any(char::is_alphanumeric) {
        out.push(s.to_owned());
    }
    out
}

/// What the person is asked for in a request or a hold.
const WANTED: &[&str] = &[
    "note",
    "feedback",
    "review",
    "approval",
    "go-ahead",
    "go ahead",
    "green light",
    "sign-off",
    "decision",
    "answer",
    "reply",
    "response",
    "input",
    "confirmation",
    "instruction",
    "direction",
    "choice",
    "thoughts",
    "call",
    "ok",
    "okay",
    "preference",
];

/// What the person is asked to do after "once you" or "until you".
const ACTS: &[&str] = &[
    "approve",
    "confirm",
    "decide",
    "reply",
    "respond",
    "answer",
    "review",
    "say",
    "tell",
    "give",
    "let me",
    "pick",
    "choose",
    "sign off",
    "check",
    "look",
    "send",
    "share",
    "are happy",
    "are ready",
    "'re ready",
    "'re happy",
];

/// Generic closing questions that ask for nothing.
const CLOSERS: &[&str] = &["anything else", "any other question", "any questions"];

/// Whether one of the closing sentences waits for the person. A question
/// counts when it is the last sentence or is put to the person.
fn asks(s: &str, last: bool) -> bool {
    if [
        "no need",
        "don't need",
        "not need",
        "without wait",
        "nothing",
    ]
    .iter()
    .any(|n| s.contains(n))
    {
        return false;
    }
    let words: Vec<&str> = s
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '-'))
        .filter(|w| !w.is_empty())
        .collect();
    let has = |w: &str| words.contains(&w);
    if s.trim_end_matches([')', '"', '\'', ' ']).ends_with('?') {
        if CLOSERS.iter().any(|c| s.contains(c)) {
            return false;
        }
        if last || ["you", "your", "me", "i", "we"].iter().any(|w| has(w)) {
            return true;
        }
    }
    // "Holding for your notes", "waiting on your go-ahead", "I need your
    // approval", "pending your review".
    let wanted_after = |lead: &str| {
        s.match_indices(lead).any(|(i, _)| {
            let rest = &s[i + lead.len()..];
            let rest: Vec<&str> = rest.split_whitespace().take(5).collect();
            rest.iter().any(|w| {
                let w = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
                WANTED
                    .iter()
                    .any(|x| w == *x || w.strip_suffix('s') == Some(x))
            })
        })
    };
    let leads = [
        "holding for",
        "holding on",
        "holding off",
        "waiting for",
        "waiting on",
        "wait for",
        "wait on",
        "awaiting",
        "pending",
        "need your",
        "needs your",
        "want your",
        "would like your",
        "'d like your",
    ];
    if leads.iter().any(|l| wanted_after(l)) {
        return true;
    }
    // "until you confirm", "once you approve", "when you're ready".
    for lead in ["until you ", "once you ", "when you ", "after you "] {
        if s.match_indices(lead)
            .any(|(i, _)| ACTS.iter().any(|a| s[i + lead.len()..].starts_with(a)))
        {
            return true;
        }
    }
    // "Let me know which cut to master", but not "let me know if you need
    // anything".
    if s.match_indices("let me know").any(|(i, _)| {
        let rest = s[i + "let me know".len()..].trim_start();
        rest.is_empty()
            || [
                "which", "what", "whether", "how", "when", "your", "once", "before", "and", ".",
            ]
            .iter()
            .any(|w| rest.starts_with(w))
    }) {
        return true;
    }
    [
        "standing by",
        "i'll wait",
        "i will wait",
        "i'll hold",
        "i will hold",
        "i'm holding",
        "i am holding",
        "on hold until",
        "paused until",
        "please confirm",
        "please approve",
        "please choose",
        "please pick",
        "please decide",
        "please review",
        "please advise",
        "please reply",
        "please let me know",
        "your call",
        "up to you",
        "before i proceed",
        "before i continue",
        "before i go ahead",
        "before i start",
    ]
    .iter()
    .any(|p| s.contains(p))
}

/// How Pi's turn ended, for Pi running in `cwd`: its turn-end hook says
/// only that the turn ended, so the turn's last message comes from its
/// session file, the newest in `~/.pi/agent/sessions/--<cwd>--/` (Pi's own
/// naming; the one just written is the turn that just ended). `None` when
/// there is no such file: the program is not Pi.
pub fn pi(home: &std::path::Path, cwd: &std::path::Path) -> Option<AgentStatus> {
    let folder = cwd
        .to_str()?
        .trim_start_matches('/')
        .replace(['/', ':'], "-");
    let dir = home
        .join(".pi/agent/sessions")
        .join(format!("--{folder}--"));
    let newest = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e == "jsonl"))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f.path())))
        .max()?
        .1;
    let text = std::fs::read_to_string(newest).ok()?;
    Some(match crate::answer::pi(&text, 0) {
        Some(m) if waits_for_person(&m) => AgentStatus::NeedsInput,
        _ => AgentStatus::Idle,
    })
}
