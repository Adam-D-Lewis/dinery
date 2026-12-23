//! Prompts an agent records in a file of its own, for an agent with no
//! prompt hook dine can use (`TermFrame::PromptLog`), each checked live on
//! the pinned version:
//! - `aider-chat`: aider 0.86.2 appends each prompt it takes to
//!   `.aider.chat.history.md` at the top of its repository, as one line
//!   `#### <line>` per line, before it calls its model; its own output
//!   there has no such lines.
//! - `amp-history`: Amp appends each prompt it takes, queued ones too, to
//!   `~/.local/share/amp/history.jsonl` as `{"text":..,"cwd":..}`, one
//!   line each; the agents of one sandbox share it, so only those of this
//!   program's folder count. It skips a prompt the same as the one before.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The file of `kind` for a program started in `cwd` with home `home`,
/// read from its end now: what it held is no prompt of now.
pub fn open(kind: &str, cwd: &Path, home: Option<&Path>) -> Option<PromptLog> {
    let (path, format) = match kind {
        "aider-chat" => {
            let top = cwd
                .ancestors()
                .find(|d| d.join(".git").exists())
                .unwrap_or(cwd);
            (top.join(".aider.chat.history.md"), Format::AiderChat)
        }
        "amp-history" => (
            home?.join(".local/share/amp/history.jsonl"),
            Format::AmpHistory(cwd.to_owned()),
        ),
        _ => return None,
    };
    let offset = std::fs::metadata(&path).map_or(0, |m| m.len());
    Some(PromptLog {
        path,
        format,
        offset,
        carry: String::new(),
        block: Vec::new(),
    })
}

enum Format {
    AiderChat,
    /// Its entries for this folder only.
    AmpHistory(PathBuf),
}

/// Reads what is appended to such a file, prompt by prompt.
pub struct PromptLog {
    path: PathBuf,
    format: Format,
    offset: u64,
    carry: String,
    block: Vec<String>,
}

impl PromptLog {
    /// The prompts appended since the last look. An aider prompt is done at
    /// the first line after it that is not one of its own, or when nothing
    /// more came since the last look (aider writes it in one go); an Amp
    /// prompt at the end of its line.
    pub fn poll(&mut self) -> Vec<String> {
        let mut new = Vec::new();
        if let Ok(mut f) = std::fs::File::open(&self.path) {
            let len = f.metadata().map_or(0, |m| m.len());
            // A file started over (or removed and made again).
            if len < self.offset {
                self.offset = 0;
                self.carry.clear();
            }
            if f.seek(SeekFrom::Start(self.offset)).is_ok() {
                let _ = (&mut f).take(1 << 20).read_to_end(&mut new);
            }
        }
        self.offset += new.len() as u64;
        self.carry.push_str(&String::from_utf8_lossy(&new));
        let mut done = Vec::new();
        while let Some(i) = self.carry.find('\n') {
            let line: String = self.carry.drain(..=i).collect();
            let line = line.trim_end_matches(['\n', '\r']);
            match &self.format {
                Format::AiderChat => match line.strip_prefix("####") {
                    Some(rest) => self
                        .block
                        .push(rest.strip_prefix(' ').unwrap_or(rest).trim_end().to_owned()),
                    None => done.extend(self.end()),
                },
                Format::AmpHistory(cwd) => {
                    let v: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
                    let here = v["cwd"].as_str().is_none_or(|c| Path::new(c) == cwd);
                    if let (Some(text), true) = (v["text"].as_str(), here) {
                        done.push(text.to_owned());
                    }
                }
            }
        }
        if new.is_empty() {
            done.extend(self.end());
        }
        done
    }

    fn end(&mut self) -> Option<String> {
        (!self.block.is_empty()).then(|| std::mem::take(&mut self.block).join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_are_read_as_aider_appends_them() {
        let dir = std::env::temp_dir().join(format!("dine-aider-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        let f = dir.join(".aider.chat.history.md");
        std::fs::write(&f, "#### old  \n").unwrap();
        let mut log = open("aider-chat", &dir.join("src"), None).unwrap();
        let add = |s: &str| {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .append(true)
                .open(&f)
                .unwrap()
                .write_all(s.as_bytes())
                .unwrap();
        };
        add("\n#### one  \n####   \n#### two  \n");
        assert!(log.poll().is_empty(), "more may come");
        assert_eq!(
            log.poll(),
            vec!["one\n\ntwo".to_string()],
            "done when nothing more came"
        );
        add("\nDone.\n\n#### three  \n\n");
        assert_eq!(log.poll(), vec!["three".to_string()]);
        assert!(log.poll().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(log.poll().is_empty());
    }

    #[test]
    fn amps_history_tells_the_prompts_of_this_folder() {
        let home = std::env::temp_dir().join(format!("dine-amp-{}", std::process::id()));
        let f = home.join(".local/share/amp/history.jsonl");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, "{\"text\":\"old\",\"cwd\":\"/workspace/widget\"}\n").unwrap();
        let mut log = open("amp-history", Path::new("/workspace/widget"), Some(&home)).unwrap();
        let add = |s: &str| {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .append(true)
                .open(&f)
                .unwrap()
                .write_all(s.as_bytes())
                .unwrap();
        };
        add("{\"text\":\"line one\\nline two\",\"cwd\":\"/workspace/widget\"}\n");
        add("{\"text\":\"another folder\",\"cwd\":\"/workspace/other\"}\n{\"text\":\"half");
        assert_eq!(log.poll(), vec!["line one\nline two".to_string()]);
        add("\",\"cwd\":\"/workspace/widget\"}\n");
        assert_eq!(log.poll(), vec!["half".to_string()]);
        std::fs::remove_dir_all(&home).unwrap();
    }
}
