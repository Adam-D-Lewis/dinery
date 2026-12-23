//! Prompts an agent records in a file of its own, for an agent with no
//! prompt hook (`TermFrame::PromptLog`). aider 0.86.2 appends each prompt
//! it takes to `.aider.chat.history.md` at the top of its repository, as
//! one line `#### <line>` per line, before it calls its model; its own
//! output there has no such lines.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Where `kind`'s file is for a program started in `cwd`.
pub fn path(kind: &str, cwd: &Path) -> Option<PathBuf> {
    match kind {
        "aider-chat" => {
            let top = cwd
                .ancestors()
                .find(|d| d.join(".git").exists())
                .unwrap_or(cwd);
            Some(top.join(".aider.chat.history.md"))
        }
        _ => None,
    }
}

/// Reads what is appended to a chat history, prompt by prompt.
pub struct AiderChat {
    path: PathBuf,
    offset: u64,
    carry: String,
    block: Vec<String>,
}

impl AiderChat {
    /// From the file's end now: what it held is no prompt of now.
    pub fn from_now(path: PathBuf) -> AiderChat {
        let offset = std::fs::metadata(&path).map_or(0, |m| m.len());
        AiderChat {
            path,
            offset,
            carry: String::new(),
            block: Vec::new(),
        }
    }

    /// The prompts appended since the last look. A prompt is done at the
    /// first line after it that is not one of its own, or when nothing more
    /// came since the last look (aider writes it in one go).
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
            match line.strip_prefix("####") {
                Some(rest) => self
                    .block
                    .push(rest.strip_prefix(' ').unwrap_or(rest).trim_end().to_owned()),
                None => done.extend(self.end()),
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
        let f = path("aider-chat", &dir.join("src")).unwrap();
        assert_eq!(f, dir.join(".aider.chat.history.md"));
        std::fs::write(&f, "#### old  \n").unwrap();
        let mut log = AiderChat::from_now(f.clone());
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
}
