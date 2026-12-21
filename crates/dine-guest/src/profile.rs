//! Writes the agent profile into the agent's home: git identity plus the
//! instruction, skill and memory files. A list of what it wrote lets the
//! next profile remove files it no longer has, and nothing else.

use dine_proto::profile::{
    Delivery, Learned, MAX_DELIVERY, MAX_FILE, MAX_LEARNED_JSON, Profile, Seen, allowed_path,
    learnable_path, sha256_hex,
};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::process::Command;

const MANIFEST: &str = ".config/dine/profile-files";
/// The memory files of the last profile written, as written.
const WRITTEN: &str = ".config/dine/profile-memory.json";
/// The most files `collect` looks at, however many an agent creates.
const MAX_LOOKED_AT: usize = 1000;

/// The files the last profile wrote, by path, with the SHA-256 of what is
/// there now. A file the agent changed shows its new hash, so dined sends
/// it again; one that is gone or not a regular file is left out.
pub fn have(home: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for path in written_paths(home) {
        if !allowed_path(&path) {
            continue;
        }
        let at = home.join(&path);
        if std::fs::symlink_metadata(&at).is_ok_and(|m| m.is_file()) {
            out.insert(path, sha256_hex(&std::fs::read(at)?));
        }
    }
    Ok(out)
}

fn written_paths(home: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(home.join(MANIFEST))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Reads what `dine-guest profile apply` gets on stdin and applies it.
pub fn apply_delivery(home: &Path, input: impl io::Read) -> io::Result<()> {
    let bad = |e: String| io::Error::new(io::ErrorKind::InvalidData, e);
    let d: Delivery = serde_json::from_reader(input.take(MAX_DELIVERY as u64))?;
    let mut contents = BTreeMap::new();
    for (hash, b64) in d.contents {
        let body = data_encoding::BASE64
            .decode(b64.as_bytes())
            .map_err(|e| bad(e.to_string()))?;
        contents.insert(hash, body);
    }
    apply(home, &d.profile, &contents)
}

/// Writes profile `p` into `home`. `contents` holds, by SHA-256, the files
/// whose copy in `home` differs; every other file must already be there as
/// the profile says. Nothing is written unless all of it checks out.
pub fn apply(home: &Path, p: &Profile, contents: &BTreeMap<String, Vec<u8>>) -> io::Result<()> {
    // dined checked it, but the profile may come from another machine.
    p.validate()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let bad = |e: String| io::Error::new(io::ErrorKind::InvalidData, e);
    for (hash, body) in contents {
        if sha256_hex(body) != *hash {
            return Err(bad(format!("contents sent as {hash} do not match it")));
        }
    }
    // What to write: every file whose copy here is not what the profile says.
    let here = have(home)?;
    let mut writes = Vec::new();
    for (path, f) in &p.files {
        if here.get(path) == Some(&f.sha256) {
            continue;
        }
        match contents.get(&f.sha256) {
            Some(body) => writes.push((path, body)),
            None => return Err(bad(format!("the contents of {path} were not sent"))),
        }
    }
    let manifest = home.join(MANIFEST);
    let before = written_paths(home);
    for gone in before.iter().filter(|f| !p.files.contains_key(*f)) {
        if allowed_path(gone) {
            match std::fs::remove_file(home.join(gone)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
    }
    for (path, body) in writes {
        let dest = home.join(path);
        std::fs::create_dir_all(dest.parent().expect("has a parent"))?;
        let tmp = dest.with_extension("dine-tmp");
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, &dest)?;
    }
    std::fs::create_dir_all(manifest.parent().expect("has a parent"))?;
    let list: Vec<&str> = p.files.keys().map(String::as_str).collect();
    std::fs::write(&manifest, list.join("\n"))?;
    // What memory looked like as written, so `collect` can tell what the
    // agent changed since.
    let mut written = BTreeMap::new();
    for path in p.files.keys().filter(|path| learnable_path(path)) {
        if let Some(Some(text)) = read_text(&home.join(path)) {
            written.insert(path, text);
        }
    }
    std::fs::write(home.join(WRITTEN), serde_json::to_vec(&written)?)?;
    crate::plugins::apply(home, &p.plugins)?;
    for (key, value) in [("user.name", &p.git_name), ("user.email", &p.git_email)] {
        if let Some(v) = value {
            let ok = Command::new("git")
                .args(["config", "--global", key, v])
                .env("HOME", home)
                .status()?
                .success();
            if !ok {
                return Err(io::Error::other(format!("git config {key} failed")));
            }
        }
    }
    Ok(())
}

/// The memory files (Claude Code's per-project memory) that differ from what the last profile wrote, with both
/// versions. Nothing before a profile was ever written. Symlinks, files
/// that are not text and files over the size limit are skipped, and never
/// reported as deleted.
pub fn collect(home: &Path) -> io::Result<Learned> {
    let written: BTreeMap<String, String> = match std::fs::read(home.join(WRITTEN)) {
        Ok(b) => serde_json::from_slice(&b)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Learned::default()),
        Err(e) => return Err(e),
    };
    let real_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if !real_dir(&home.join(".claude")) {
        return Ok(Learned::default());
    }
    // Path to what is there now (`None`: nothing). Present but skipped
    // files are left out: neither content nor a deletion.
    let mut now = BTreeMap::new();
    let mut looked_at = 0;
    let mut look = |path: String, now: &mut BTreeMap<String, Option<String>>| {
        if looked_at < MAX_LOOKED_AT && learnable_path(&path) {
            looked_at += 1;
            if let Some(found) = read_text(&home.join(&path)) {
                now.insert(path, found);
            }
        }
    };
    let projects = home.join(".claude/projects");
    for key in real_dir_entries(&projects) {
        if !real_dir(&projects.join(&key)) {
            continue;
        }
        let dir = format!(".claude/projects/{key}/memory");
        for name in real_dir_entries(&home.join(&dir)) {
            look(format!("{dir}/{name}"), &mut now);
        }
    }
    // A file the profile wrote that is truly gone was deleted by the agent.
    for path in written.keys() {
        if !now.contains_key(path)
            && matches!(std::fs::symlink_metadata(home.join(path)), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            now.insert(path.clone(), None);
        }
    }
    let mut out = Learned::default();
    let mut size = 0;
    for (path, found) in now {
        let seen = Seen {
            base: written.get(&path).cloned(),
            now: found,
        };
        if seen.base == seen.now {
            continue;
        }
        size += path.len() + serde_json::to_string(&seen)?.len() + 8;
        if size > MAX_LEARNED_JSON - 1024 {
            break;
        }
        out.files.insert(path, seen);
    }
    Ok(out)
}

/// `None`: something is there but it is skipped. `Some(None)`: nothing.
fn read_text(path: &Path) -> Option<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(None),
        Ok(m) if m.is_file() && m.len() <= MAX_FILE as u64 => {
            std::fs::read_to_string(path).ok().map(Some)
        }
        _ => None,
    }
}

/// Names in a directory that is not a symlink, skipping names that are not
/// UTF-8.
fn real_dir_entries(dir: &Path) -> Vec<String> {
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .take(MAX_LOOKED_AT)
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}
