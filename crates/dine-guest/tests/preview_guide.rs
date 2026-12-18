//! The previews guide every agent gets, with this sandbox's real preview
//! address when its machine has a preview domain.

use std::path::{Path, PathBuf};
use std::process::Command;

const PLACES: [&str; 3] = [".claude/skills", ".codex/skills", ".agents/skills"];

fn home(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dine-preview-guide-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn guide(home: &Path, args: &[&str]) -> bool {
    Command::new(env!("CARGO_BIN_EXE_dine-guest"))
        .arg("guide")
        .args(args)
        .env("HOME", home)
        .status()
        .unwrap()
        .success()
}

fn read(home: &Path, place: &str) -> String {
    std::fs::read_to_string(home.join(place).join("dine-preview/SKILL.md")).unwrap()
}

#[test]
fn with_a_preview_domain_the_guide_names_this_sandboxs_address() {
    let h = home("domain");
    assert!(guide(
        &h,
        &[
            "--no-delegate",
            "--no-notify",
            "--sandbox",
            "k3x9ab2q",
            "--preview-domain",
            "preview.example.net"
        ]
    ));
    for place in PLACES {
        let text = read(&h, place);
        assert!(text.starts_with("---\nname: dine-preview\n"), "{text}");
        assert!(
            text.contains("https://<port>-k3x9ab2q.preview.example.net/"),
            "{text}"
        );
        assert!(
            text.contains("https://3000-k3x9ab2q.preview.example.net/"),
            "{text}"
        );
        assert!(!text.contains("{{"), "{text}");
        // The plain address opens for the owner, no tap first.
        assert!(text.contains("opens for them directly"), "{text}");
        assert!(!text.contains("after they tap it once"), "{text}");
        assert!(
            !text.contains("shows a refusal page until they do"),
            "{text}"
        );
    }
}

#[test]
fn without_one_the_guide_says_the_page_opens_from_the_ports_panel() {
    let h = home("none");
    assert!(guide(&h, &[]));
    for place in PLACES {
        let text = read(&h, place);
        assert!(text.contains("Ports"), "{text}");
        assert!(!text.contains("https://"), "{text}");
        assert!(!text.contains("{{"), "{text}");
    }
}

#[test]
fn a_domain_or_sandbox_that_is_not_one_is_refused() {
    let h = home("bad");
    for args in [
        &[
            "--sandbox",
            "k3x9ab2q",
            "--preview-domain",
            "evil.example/x",
        ][..],
        &[
            "--sandbox",
            "K3X9AB2Q",
            "--preview-domain",
            "preview.example.net",
        ],
        &["--sandbox", "k3x9ab2q"],
        &["--preview-domain", "preview.example.net"],
    ] {
        assert!(!guide(&h, args), "{args:?}");
    }
}

/// Only the owner's orchestrator gets the orchestration guide, and a
/// sandbox that stops being one loses it.
#[test]
fn the_orchestration_guide_is_written_only_for_an_orchestrator() {
    let h = home("orchestrate");
    let path = |place: &str| h.join(place).join("dine-orchestrate/SKILL.md");
    assert!(guide(&h, &["--orchestrator"]));
    for place in PLACES {
        let text = std::fs::read_to_string(path(place)).unwrap();
        assert!(text.starts_with("---\nname: dine-orchestrate\n"), "{text}");
        assert!(text.contains("dine ask"), "{text}");
    }
    assert!(guide(&h, &[]));
    for place in PLACES {
        assert!(!path(place).exists(), "{place}");
    }
}
