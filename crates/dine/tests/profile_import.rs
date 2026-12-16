//! `dine profile import`: which of this machine's agent files go into the profile.

use dine::profile_import::collect;
use dine_proto::profile::MAX_FILE;

#[test]
fn imports_skills_but_not_the_personal_instruction_or_memory_files() {
    let h = std::env::temp_dir().join(format!("dine-import-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    let put = |p: &str, b: &[u8]| {
        let f = h.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, b).unwrap();
    };
    put(".claude/CLAUDE.md", b"Use TDD.");
    put(".claude/skills/review/SKILL.md", b"# Review");
    put(".claude/skills/review/logo.png", b"\x89PNG\x00\xff");
    put(".claude/skills/long/SKILL.md", &vec![b'y'; 71 * 1024]);
    put(".claude/skills/huge/SKILL.md", &vec![b'x'; MAX_FILE + 1]);
    put(".claude/settings.json", b"{}");
    put(".claude/projects/x/memory/a.md", b"private");
    put(".codex/AGENTS.md", b"Be brief.");
    put(".codex/auth.json", b"{\"token\":\"t\"}");
    put(".bashrc", b"alias x=y");
    std::os::unix::fs::symlink("/etc/passwd", h.join(".claude/skills/review/passwd")).unwrap();

    let (files, skipped) = collect(&h, &[]);
    // CLAUDE.md and AGENTS.md here are written for this machine's own
    // sessions; a sandbox gets them only when named (`--claude-md`).
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            ".claude/skills/long/SKILL.md",
            ".claude/skills/review/SKILL.md",
            ".claude/skills/review/logo.png",
        ]
    );
    assert_eq!(files[".claude/skills/review/logo.png"], b"\x89PNG\x00\xff");
    let skipped = skipped.join("\n");
    for s in ["huge/SKILL.md", "passwd"] {
        assert!(
            skipped.contains(s),
            "{s} should be reported as skipped: {skipped}"
        );
    }
    std::fs::remove_dir_all(&h).unwrap();
}

#[test]
fn files_past_the_profile_total_are_skipped_and_said_so() {
    let h = std::env::temp_dir().join(format!("dine-import-total-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    for i in 0..9 {
        let f = h.join(format!(".claude/skills/s{i}/big.bin"));
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, vec![i as u8; MAX_FILE]).unwrap();
    }
    let (files, skipped) = collect(&h, &[]);
    std::fs::remove_dir_all(&h).unwrap();
    let total: usize = files.values().map(Vec::len).sum();
    assert_eq!(files.len(), 8);
    assert!(total <= dine_proto::profile::MAX_TOTAL);
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert!(skipped[0].contains("s8/big.bin"), "{skipped:?}");
}

#[test]
fn an_instruction_file_named_for_sandboxes_is_imported_in_place_of_the_home_one() {
    let h = std::env::temp_dir().join(format!("dine-import-named-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    std::fs::create_dir_all(h.join(".claude")).unwrap();
    std::fs::write(h.join(".claude/CLAUDE.md"), b"Delegate everything.").unwrap();
    let mine = h.join("sandbox.md");
    std::fs::write(&mine, b"Run the tests with make check.").unwrap();
    let huge = h.join("huge.md");
    std::fs::write(&huge, vec![b'x'; MAX_FILE + 1]).unwrap();

    let (files, skipped) = collect(&h, &[(".claude/CLAUDE.md", mine.as_path())]);
    assert_eq!(
        files[".claude/CLAUDE.md"],
        b"Run the tests with make check."
    );

    let (files, skipped_huge) = collect(&h, &[(".codex/AGENTS.md", huge.as_path())]);
    std::fs::remove_dir_all(&h).unwrap();
    assert!(files.is_empty(), "{files:?}");
    assert!(skipped.is_empty(), "{skipped:?}");
    assert!(
        skipped_huge.iter().any(|s| s.contains(".codex/AGENTS.md")),
        "{skipped_huge:?}"
    );
}

#[test]
fn show_says_which_instructions_and_how_much_memory_sandboxes_get() {
    use dine_proto::profile::{FileRef, Profile};
    let mut p = Profile::default();
    let lines = dine::profile_import::summary(&p).join("\n");
    assert!(
        lines.contains("dine's sandbox instructions only"),
        "{lines}"
    );
    assert!(!lines.contains("memory"), "{lines}");
    assert!(lines.contains("plugins: none"), "{lines}");

    p.files
        .insert(".claude/CLAUDE.md".into(), FileRef::of(b"Run make check."));
    for name in ["MEMORY.md", "a.md"] {
        p.files.insert(
            format!(".claude/projects/-workspace-app/memory/{name}"),
            FileRef::of(b"note"),
        );
    }
    let lines = dine::profile_import::summary(&p).join("\n");
    assert!(
        lines.contains("then your .claude/CLAUDE.md (15 bytes)"),
        "{lines}"
    );
    assert!(lines.contains("memory: 2 files"), "{lines}");
}

/// The identity `dine profile import` takes is the one git itself uses
/// outside any repository, wherever the home keeps it.
#[test]
fn the_git_identity_is_found_wherever_git_itself_finds_it() {
    const ALICE: &str = "[user]\n\tname = Alice Example\n\temail = alice@example.com\n";
    const BOB: &str = "[user]\n\tname = Bob Example\n\temail = bob@example.com\n";
    const HELPER: &str = "[credential \"https://github.com\"]\n\thelper = store\n";
    const XDG: &str = ".config/git/config";
    let alice = Some("git: Alice Example <alice@example.com>");
    type Files = &'static [(&'static str, &'static str)];
    let cases: [(&str, Files, Option<&str>); 6] = [
        ("in ~/.gitconfig", &[(".gitconfig", ALICE)], alice),
        ("in ~/.config/git/config", &[(XDG, ALICE)], alice),
        (
            "there, beside a ~/.gitconfig that has none",
            &[(XDG, ALICE), (".gitconfig", HELPER)],
            alice,
        ),
        (
            "in a file ~/.gitconfig includes",
            &[
                ("me.inc", ALICE),
                (".gitconfig", "[include]\n\tpath = ~/me.inc\n"),
            ],
            alice,
        ),
        (
            "in both: ~/.gitconfig wins",
            &[(XDG, BOB), (".gitconfig", ALICE)],
            alice,
        ),
        (
            "nowhere but the repository",
            &[(".gitconfig", HELPER)],
            None,
        ),
    ];
    let root = std::env::temp_dir().join(format!("dine-import-git-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    // Run from a repository with an identity of its own, which is for that
    // repository only: agents must never commit with it.
    let repo = root.join("repo");
    for dir in ["objects", "refs"] {
        std::fs::create_dir_all(repo.join(".git").join(dir)).unwrap();
    }
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(repo.join(".git/config"), BOB).unwrap();
    // With nothing naming that repository, then each variable that can.
    for named in [
        None,
        Some(("GIT_DIR", repo.join(".git"))),
        Some(("GIT_CONFIG", repo.join(".git/config"))),
    ] {
        for (i, (what, files, want)) in cases.into_iter().enumerate() {
            let home = root.join(format!("home{i}"));
            for (path, text) in files {
                let f = home.join(path);
                std::fs::create_dir_all(f.parent().unwrap()).unwrap();
                std::fs::write(f, text).unwrap();
            }
            let out = std::process::Command::new(env!("CARGO_BIN_EXE_dine"))
                .args(["profile", "import", "--dry-run"])
                .current_dir(&repo)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .envs(named.clone())
                .output()
                .unwrap();
            assert!(out.status.success(), "{what}, {named:?}: {out:?}");
            let said = String::from_utf8(out.stdout).unwrap();
            let got = said.lines().find(|l| l.starts_with("git: "));
            assert_eq!(got, want, "{what}, {named:?}");
        }
    }
    std::fs::remove_dir_all(&root).unwrap();
}
