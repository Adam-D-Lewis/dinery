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
//!   program's folder count (one without a folder counts for none). It
//!   skips a prompt the same as the one before.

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
        "amp-history" => {
            let data = std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| home.map(|h| h.join(".local/share")))?;
            (
                data.join("amp/history.jsonl"),
                Format::AmpHistory(cwd.to_owned()),
            )
        }
        _ => return None,
    };
    let mut log = PromptLog {
        path,
        format,
        file: None,
        offset: 0,
        carry: Vec::new(),
        block: Vec::new(),
    };
    log.read_from_end();
    Some(log)
}

/// The most a line may grow to before it is dropped as no prompt.
const LINE_MAX: usize = 1 << 20;

enum Format {
    AiderChat,
    /// Its entries for this folder only.
    AmpHistory(PathBuf),
}

/// Reads what is appended to such a file, prompt by prompt.
pub struct PromptLog {
    path: PathBuf,
    format: Format,
    /// The file read (device and inode): another one there is read from
    /// its end.
    file: Option<(u64, u64)>,
    offset: u64,
    carry: Vec<u8>,
    block: Vec<String>,
}

impl PromptLog {
    /// Reads on from the file's end now, what it holds being no prompt of
    /// now.
    fn read_from_end(&mut self) {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(&self.path).ok();
        self.file = m.as_ref().map(|m| (m.dev(), m.ino()));
        self.offset = m.map_or(0, |m| m.len());
        self.carry.clear();
        self.block.clear();
    }

    /// The prompts appended since the last look. An aider prompt is done at
    /// the first line after it that is not one of its own, or when nothing
    /// more came since the last look (aider writes it in one go); an Amp
    /// prompt at the end of its line.
    pub fn poll(&mut self) -> Vec<String> {
        use std::os::unix::fs::MetadataExt;
        let mut new = Vec::new();
        // Only a regular file: opening a FIFO a repository ships would
        // block for good.
        if let Some(m) = std::fs::metadata(&self.path).ok().filter(|m| m.is_file()) {
            // Shrunk (a checkout of a repository that tracks it) or another
            // file: nothing it holds now is new.
            if m.len() < self.offset || self.file.is_some_and(|f| f != (m.dev(), m.ino())) {
                self.read_from_end();
                return Vec::new();
            }
            self.file = Some((m.dev(), m.ino()));
            if let Ok(mut f) = std::fs::File::open(&self.path)
                && f.seek(SeekFrom::Start(self.offset)).is_ok()
            {
                let _ = (&mut f).take(1 << 20).read_to_end(&mut new);
            }
        }
        self.offset += new.len() as u64;
        self.carry.extend_from_slice(&new);
        let mut done = Vec::new();
        while let Some(i) = self.carry.iter().position(|b| *b == b'\n') {
            let bytes: Vec<u8> = self.carry.drain(..=i).collect();
            let line = String::from_utf8_lossy(&bytes);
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
                    let here = v["cwd"].as_str().is_some_and(|c| Path::new(c) == cwd);
                    if let (Some(text), true) = (v["text"].as_str(), here) {
                        done.push(text.to_owned());
                    }
                }
            }
        }
        if self.carry.len() > LINE_MAX {
            self.carry.clear();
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

    /// A history that shrinks (a checkout of a repository that tracks it)
    /// or is replaced tells nothing it held: read from its end again. A
    /// character cut by an append in two parts arrives whole, and anything
    /// but a regular file (a FIFO a repository ships) is not read.
    #[test]
    fn a_history_that_shrinks_or_is_replaced_tells_nothing_old() {
        let dir = std::env::temp_dir().join(format!("dine-aider-old-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        let f = dir.join(".aider.chat.history.md");
        std::fs::write(
            &f,
            "#### one  \n#### two  \n\nDone.\n#### three  \n\nDone.\n",
        )
        .unwrap();
        let mut log = open("aider-chat", &dir, None).unwrap();
        std::fs::write(&f, "#### one  \n\nDone.\n").unwrap();
        assert!(log.poll().is_empty() && log.poll().is_empty(), "replayed");
        let tmp = dir.join("new");
        std::fs::write(
            &tmp,
            "#### a  \n#### b  \n#### c  \n#### d  \n#### e  \n#### f  \n",
        )
        .unwrap();
        std::fs::rename(&tmp, &f).unwrap();
        assert!(
            log.poll().is_empty() && log.poll().is_empty(),
            "read a new file mid-way"
        );
        use std::io::Write;
        let mut a = std::fs::OpenOptions::new().append(true).open(&f).unwrap();
        let word = "caf\u{e9} \u{1f600}\n".as_bytes();
        a.write_all(b"\n#### ").unwrap();
        a.write_all(&word[..4]).unwrap();
        assert!(log.poll().is_empty());
        a.write_all(&word[4..]).unwrap();
        a.write_all(b"\nDone.\n").unwrap();
        assert_eq!(log.poll(), vec!["caf\u{e9} \u{1f600}".to_string()]);
        std::fs::remove_file(&f).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &f,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        let mut log = open("aider-chat", &dir, None).unwrap();
        assert!(log.poll().is_empty(), "a FIFO is not read (nor blocks)");
        std::fs::remove_dir_all(&dir).unwrap();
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
        add("{\"text\":\"another folder\",\"cwd\":\"/workspace/other\"}\n");
        add("{\"text\":\"no folder\"}\n{\"text\":\"half");
        assert_eq!(log.poll(), vec!["line one\nline two".to_string()]);
        add("\",\"cwd\":\"/workspace/widget\"}\n");
        assert_eq!(log.poll(), vec!["half".to_string()]);
        std::fs::remove_dir_all(&home).unwrap();
    }
}
