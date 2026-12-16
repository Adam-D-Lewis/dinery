//! `dine profile import`: gathers the skill, agent, command and prompt
//! files from a home directory, text or binary, within the profile's
//! limits, and reads this machine's git identity.
//!
//! The home's own instruction files (`~/.claude/CLAUDE.md`, `AGENTS.md`)
//! and Claude Code's memory are left out: they are written for this
//! machine's sessions with a person at the keyboard, and often hold
//! personal notes. An instruction file for sandboxes is imported only when
//! named.

use dine_proto::profile::{
    MAX_FILE, MAX_FILES, MAX_TOTAL, Profile, TREES, allowed_path, project_memory,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The files to import, and a line for each one left out and why.
/// `named` maps a profile path (`.claude/CLAUDE.md`) to the file to take
/// it from.
pub fn collect(home: &Path, named: &[(&str, &Path)]) -> (BTreeMap<String, Vec<u8>>, Vec<String>) {
    let mut files = BTreeMap::new();
    let mut skipped = Vec::new();
    let mut total = 0;
    let mut found: Vec<(String, PathBuf)> = named
        .iter()
        .map(|(rel, from)| (rel.to_string(), from.to_path_buf()))
        .collect();
    let mut walked = Vec::new();
    for t in TREES {
        walk(home, t.trim_end_matches('/'), &mut walked, &mut skipped);
    }
    found.extend(walked.into_iter().map(|rel| {
        let path = home.join(&rel);
        (rel, path)
    }));
    for (rel, path) in found {
        // A file the person named may be a link to it (dotfiles often are).
        let is_named = named.iter().any(|(r, _)| *r == rel);
        let meta = match is_named {
            true => std::fs::metadata(&path),
            false => std::fs::symlink_metadata(&path),
        };
        let meta = match meta {
            Ok(m) => m,
            Err(e) if is_named => {
                skipped.push(format!("{rel}: {}: {e}", path.display()));
                continue;
            }
            Err(_) => continue,
        };
        if !meta.is_file() {
            skipped.push(format!("{rel}: not a regular file"));
            continue;
        }
        if !allowed_path(&rel) {
            skipped.push(format!("{rel}: not an allowed path"));
            continue;
        }
        if meta.len() as usize > MAX_FILE {
            skipped.push(format!("{rel}: larger than {MAX_FILE} bytes"));
            continue;
        }
        if files.len() == MAX_FILES {
            skipped.push(format!(
                "{rel}: the profile already holds {MAX_FILES} files"
            ));
            continue;
        }
        match std::fs::read(&path) {
            Ok(body) if total + body.len() > MAX_TOTAL => skipped.push(format!(
                "{rel}: the profile's files would exceed {MAX_TOTAL} bytes"
            )),
            Ok(body) => {
                total += body.len();
                files.insert(rel, body);
            }
            Err(e) => skipped.push(format!("{rel}: {e}")),
        }
    }
    (files, skipped)
}

/// Every file and symlink below `rel`, by path relative to `home`.
fn walk(home: &Path, rel: &str, out: &mut Vec<String>, skipped: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(home.join(rel)) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let Some(name) = e.file_name().to_str().map(str::to_owned) else {
            skipped.push(format!("{rel}/{:?}: not a UTF-8 name", e.file_name()));
            continue;
        };
        let child = format!("{rel}/{name}");
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(home, &child, out, skipped),
            Ok(_) => out.push(child),
            Err(_) => {}
        }
    }
}

/// What `dine profile show` says sandboxes get beyond the file list: whose
/// instructions, whether any plugins, and how much memory learned from
/// sandboxes travels along.
pub fn summary(p: &Profile) -> Vec<String> {
    let mut out = Vec::new();
    let theirs: Vec<String> = [".claude/CLAUDE.md", ".codex/AGENTS.md"]
        .into_iter()
        .filter_map(|rel| Some(format!("{rel} ({} bytes)", p.files.get(rel)?.size)))
        .collect();
    out.push(match theirs.is_empty() {
        true => "instructions: dine's sandbox instructions only (add yours with dine profile import --claude-md PATH)".to_owned(),
        false => format!("instructions: dine's sandbox instructions, then your {}", theirs.join(", ")),
    });
    if p.plugins.plugins.is_empty() {
        out.push("plugins: none (add one with dine profile plugins add NAME)".to_owned());
    }
    let memory = p.files.keys().filter(|f| project_memory(f)).count();
    if memory > 0 {
        out.push(format!(
            "memory: {memory} files learned from sandboxes, in every sandbox (drop one with dine profile rm PATH)"
        ));
    }
    out
}

/// The value git itself uses outside any repository, if set. `--global` would
/// skip `~/.config/git/config` once there is a `~/.gitconfig`, and every file
/// either one includes. A repository's own value is never taken, whatever
/// folder dine runs in and whatever `GIT_DIR` or `GIT_CONFIG` names.
pub fn git_config(key: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["config", "--get", key])
        .env("GIT_DIR", "/dev/null")
        .env_remove("GIT_CONFIG")
        .output()
        .ok()?;
    let v = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !v.is_empty()).then_some(v)
}
