//! Checkpoints of a project, run with real git: what the guest scripts
//! save and restore, that they never reach a remote, and the host's copy.

use dine::checkpoint::{self, Saved, Store};
use dine_proto::WorkspaceId;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn tmp(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "dine-ckpt-{}-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "alice")
        .env("GIT_AUTHOR_EMAIL", "alice@example.com")
        .env("GIT_COMMITTER_NAME", "alice")
        .env("GIT_COMMITTER_EMAIL", "alice@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Runs a guest script as dined does: `sh -c SCRIPT sh ARGS...`.
fn script(s: &str, args: &[&str], input: Option<&[u8]>) -> Vec<u8> {
    let mut c = Command::new("sh")
        .args(["-c", s, "sh"])
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(i) = input {
        use std::io::Write;
        c.stdin.take().unwrap().write_all(i).unwrap();
    }
    let out = c.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn save(dir: &Path, stamp: &str) -> Saved {
    let out = script(checkpoint::SAVE, &[dir.to_str().unwrap(), stamp], None);
    checkpoint::parse_save(&String::from_utf8(out).unwrap())
}

/// A project with one commit on `main`, then work not yet committed: a
/// change, a new file, a deleted file and a staged one.
fn project() -> PathBuf {
    let d = tmp("proj");
    git(&d, &["init", "-q", "-b", "main"]);
    std::fs::write(d.join("a.txt"), "one\n").unwrap();
    std::fs::write(d.join("gone.txt"), "bye\n").unwrap();
    std::fs::write(d.join(".gitignore"), "target/\n").unwrap();
    git(&d, &["add", "-A"]);
    git(&d, &["commit", "-q", "-m", "first"]);
    std::fs::write(d.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(d.join("new.txt"), "fresh\n").unwrap();
    std::fs::remove_file(d.join("gone.txt")).unwrap();
    std::fs::write(d.join("staged.txt"), "staged\n").unwrap();
    git(&d, &["add", "staged.txt"]);
    std::fs::create_dir_all(d.join("target")).unwrap();
    std::fs::write(d.join("target/build.o"), "ignored").unwrap();
    d
}

fn state(d: &Path) -> (String, String, String) {
    (
        git(d, &["rev-parse", "HEAD"]),
        git(d, &["diff", "--cached", "--name-status"]),
        git(d, &["status", "--porcelain"]),
    )
}

#[test]
fn a_checkpoint_holds_uncommitted_work_and_changes_nothing() {
    let d = project();
    let before = state(&d);
    let Saved::New(c) = save(&d, "1700000000001") else {
        panic!("no checkpoint");
    };
    assert_eq!(state(&d), before, "HEAD, index and files are untouched");
    assert_eq!(
        git(&d, &["rev-parse", "refs/dine/checkpoints/1700000000001"]).trim(),
        c
    );
    assert_eq!(
        git(&d, &["rev-parse", &format!("{c}^")]),
        before.0,
        "its parent is HEAD"
    );
    let files = git(&d, &["ls-tree", "-r", "--name-only", &c]);
    for f in ["a.txt", "new.txt", "staged.txt", ".gitignore"] {
        assert!(files.lines().any(|l| l == f), "{f} missing: {files}");
    }
    assert!(
        !files.contains("gone.txt") && !files.contains("target/"),
        "{files}"
    );
    assert_eq!(git(&d, &["show", &format!("{c}:a.txt")]), "one\ntwo\n");
    assert!(
        matches!(save(&d, "1700000000002"), Saved::Same { commit, reference }
            if commit == c && reference == "refs/dine/checkpoints/1700000000001"),
        "unchanged: no new one"
    );
    std::fs::write(d.join("a.txt"), "three\n").unwrap();
    assert!(matches!(save(&d, "1700000000003"), Saved::New(n) if n != c));
}

#[test]
fn a_folder_that_is_not_a_repository_has_no_checkpoint() {
    let d = tmp("plain");
    std::fs::write(d.join("x"), "x").unwrap();
    assert_eq!(save(&d, "1"), Saved::NotARepository);
    assert_eq!(save(&d.join("missing"), "1"), Saved::NotARepository);
}

#[test]
fn checkpoints_never_reach_the_remote() {
    let remote = tmp("remote");
    git(&remote, &["init", "-q", "--bare"]);
    let d = project();
    git(&d, &["remote", "add", "origin", remote.to_str().unwrap()]);
    save(&d, "1700000000001");
    git(&d, &["push", "-q", "origin", "main"]);
    git(&d, &["push", "-q", "--all", "origin"]);
    git(&d, &["push", "-q", "--tags", "origin"]);
    let refs = git(
        &remote,
        &["--git-dir=.", "for-each-ref", "--format=%(refname)"],
    );
    assert_eq!(refs.trim(), "refs/heads/main", "{refs}");
}

#[test]
fn restoring_brings_back_the_files_and_keeps_head() {
    let d = project();
    let Saved::New(c) = save(&d, "1700000000001") else {
        panic!()
    };
    let head = git(&d, &["rev-parse", "HEAD"]);
    // The agent then wrecks the work.
    std::fs::write(d.join("a.txt"), "wrecked\n").unwrap();
    std::fs::remove_file(d.join("new.txt")).unwrap();
    script(checkpoint::RESTORE, &[d.to_str().unwrap(), &c], None);
    assert_eq!(
        std::fs::read_to_string(d.join("a.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert_eq!(
        std::fs::read_to_string(d.join("new.txt")).unwrap(),
        "fresh\n"
    );
    assert!(!d.join("gone.txt").exists());
    assert_eq!(git(&d, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&d, &["diff", "--cached"]), "", "the index is HEAD's");
}

/// The host keeps each checkpoint, taking only what is new each time, and
/// can make the project again from it or hand out its files, with the
/// sandbox gone.
#[test]
fn the_host_copy_rebuilds_the_project_and_serves_its_files() {
    let d = project();
    let ws: WorkspaceId = "abcd1234".parse().unwrap();
    let store = Store::new(tmp("store"));
    let take = |stamp: &str| {
        let Saved::New(_) = save(&d, stamp) else {
            panic!()
        };
        let basis = store
            .latest(&ws, "proj")
            .map(|c| c.commit)
            .unwrap_or("-".into());
        let r = format!("refs/dine/checkpoints/{stamp}");
        let bundle = script(checkpoint::BUNDLE, &[d.to_str().unwrap(), &r, &basis], None);
        let f = store.scratch(&ws, "in").unwrap();
        std::fs::write(&f, &bundle).unwrap();
        store.take(&ws, "proj", &f).unwrap();
        bundle.len()
    };
    let full = take("1700000000001");
    std::fs::write(d.join("later.txt"), "later\n").unwrap();
    let thin = take("1700000000002");
    assert!(
        thin < full,
        "the second bundle holds only what is new ({thin} vs {full})"
    );
    let list = store.of(&ws, "proj");
    assert_eq!(
        list.iter().map(|c| c.at_ms).collect::<Vec<_>>(),
        [1700000000002, 1700000000001]
    );
    assert_eq!(list[0].branch.as_deref(), Some("main"));

    let bundle = store.scratch(&ws, "out").unwrap();
    store.bundle(&ws, "proj", "1700000000002", &bundle).unwrap();
    let again = tmp("again").join("proj");
    let url = "https://example.com/alice/proj";
    script(
        checkpoint::CLONE,
        &[
            bundle.to_str().unwrap(),
            again.to_str().unwrap(),
            &list[0].commit,
            "main",
            url,
        ],
        None,
    );
    assert_eq!(
        std::fs::read_to_string(again.join("later.txt")).unwrap(),
        "later\n"
    );
    assert_eq!(
        std::fs::read_to_string(again.join("a.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert_eq!(
        git(&again, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "main"
    );
    assert_eq!(git(&again, &["log", "--format=%s"]).trim(), "first");
    assert_eq!(git(&again, &["remote", "get-url", "origin"]).trim(), url);
    let status = git(&again, &["status", "--porcelain"]);
    assert!(
        status.contains("later.txt") && status.contains("a.txt"),
        "uncommitted again: {status}"
    );

    let out = store.download(&ws);
    store
        .archive(&ws, &["proj".into(), "never".into()], &out)
        .unwrap();
    let listing = Command::new("tar").arg("-tzf").arg(&out).output().unwrap();
    let names = String::from_utf8(listing.stdout).unwrap();
    assert!(
        names.contains("./proj/later.txt") && names.contains("./proj/new.txt"),
        "{names}"
    );
}

/// A sandbox produces the file `Store::take` ingests, so it is untrusted.
/// `git fetch <path>` reads a file whose contents are a gitfile pointer
/// (`gitdir: <path>`) as another repository, not a bundle. Left unchecked, a
/// malicious sandbox could point it at a different workspace's checkpoint
/// store and fetch that workspace's work into its own. `take` must require a
/// real git bundle and reject anything else, fetching nothing.
#[test]
fn take_rejects_anything_that_is_not_a_bundle() {
    let store = Store::new(tmp("store"));

    // A victim sandbox with a real checkpoint holding a secret file.
    let victim: WorkspaceId = "11111111".parse().unwrap();
    let d = project();
    std::fs::write(d.join("secret.txt"), "TOPSECRET-victim-data\n").unwrap();
    let Saved::New(_) = save(&d, "1700000000001") else {
        panic!()
    };
    let r = "refs/dine/checkpoints/1700000000001";
    let bundle = script(checkpoint::BUNDLE, &[d.to_str().unwrap(), r, "-"], None);
    let vf = store.scratch(&victim, "in").unwrap();
    std::fs::write(&vf, &bundle).unwrap();
    store.take(&victim, "proj", &vf).unwrap();

    let attacker: WorkspaceId = "22222222".parse().unwrap();

    // Asserts `take` refused `bytes` and fetched nothing into the attacker
    // store: no checkpoint refs, and the victim's secret served by nothing.
    let refused = |bytes: &[u8]| {
        let f = store.scratch(&attacker, "in").unwrap();
        std::fs::write(&f, bytes).unwrap();
        assert!(
            store.take(&attacker, "proj", &f).is_err(),
            "take accepted {:?}",
            String::from_utf8_lossy(&bytes[..bytes.len().min(32)])
        );
        assert!(
            store.of(&attacker, "proj").is_empty(),
            "the attacker store gained a checkpoint"
        );
        let out = store.download(&attacker);
        store.archive(&attacker, &["proj".into()], &out).unwrap();
        let dump = Command::new("tar").arg("-xzOf").arg(&out).output().unwrap();
        assert!(
            !String::from_utf8_lossy(&dump.stdout).contains("TOPSECRET"),
            "the victim's secret reached the attacker store"
        );
    };

    // A gitfile pointer at the victim's repo, a plain-text file, a file
    // shorter than a bundle signature, and an empty file are all rejected.
    refused(b"gitdir: ../11111111/proj.git\n");
    refused(b"not a bundle at all\n");
    refused(b"# v2");
    refused(b"");
}

#[test]
fn session_files_go_out_and_back() {
    let home = tmp("home");
    let conv = home.join(".claude/projects/-workspace-proj");
    std::fs::create_dir_all(&conv).unwrap();
    std::fs::write(conv.join("s-1.jsonl"), "{\"turn\":1}\n").unwrap();
    let tar = script(checkpoint::HOME_STATE, &[home.to_str().unwrap()], None);
    let other = tmp("home2");
    script(
        checkpoint::HOME_RESTORE,
        &[other.to_str().unwrap()],
        Some(&tar),
    );
    assert_eq!(
        std::fs::read_to_string(other.join(".claude/projects/-workspace-proj/s-1.jsonl")).unwrap(),
        "{\"turn\":1}\n"
    );
    let empty = tmp("home3");
    assert!(script(checkpoint::HOME_STATE, &[empty.to_str().unwrap()], None).is_empty());
}

// ISO-F1: the guest's own git config cannot make a checkpoint run its
// commands: clean filters, a process filter and fsmonitor are switched
// off for the save, so a filter that never returns does not hang it, and
// the checkpoint holds the files as they are.
#[test]
fn a_checkpoint_runs_none_of_the_projects_git_commands() {
    let d = project();
    let marker = d.join("ran");
    let hang = format!("touch {}; sleep 600", marker.display());
    git(&d, &["config", "filter.h.clean", &hang]);
    git(&d, &["config", "filter.h.smudge", &hang]);
    git(&d, &["config", "filter.h.required", "true"]);
    git(&d, &["config", "filter.p.process", &hang]);
    git(&d, &["config", "core.fsmonitor", &hang]);
    std::fs::write(d.join(".gitattributes"), "*.txt filter=h\n*.md filter=p\n").unwrap();
    std::fs::write(d.join("notes.md"), "plain\n").unwrap();
    let started = std::time::Instant::now();
    let mut c = Command::new("timeout")
        .args(["30", "sh", "-c", checkpoint::SAVE, "sh"])
        .arg(&d)
        .arg("0000000000001")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = c.wait().unwrap();
    let mut out = String::new();
    std::io::Read::read_to_string(&mut c.stdout.take().unwrap(), &mut out).unwrap();
    assert!(
        status.success() && started.elapsed().as_secs() < 25,
        "the save hung or failed: {status:?} {out}"
    );
    assert!(!marker.exists(), "a command of the project's config ran");
    let Saved::New(commit) = checkpoint::parse_save(&out) else {
        panic!("{out}")
    };
    assert_eq!(git(&d, &["show", &format!("{commit}:a.txt")]), "one\ntwo\n");
    assert_eq!(git(&d, &["show", &format!("{commit}:notes.md")]), "plain\n");
}

/// Takes the project's checkpoint `stamp` (a ref already in it) into
/// `store` as dined does: bundled in the guest, fetched on the host.
fn take_ref(store: &Store, ws: &WorkspaceId, d: &Path, stamp: &str) {
    let r = format!("refs/dine/checkpoints/{stamp}");
    let bundle = script(checkpoint::BUNDLE, &[d.to_str().unwrap(), &r, "-"], None);
    let f = store.scratch(ws, "in").unwrap();
    std::fs::write(&f, &bundle).unwrap();
    store.take(ws, "proj", &f).unwrap();
}

// ISO-F3: a checkpoint is a few KB that names one big blob many times. The
// files download never unpacks it on the host and stops at its budget.
#[test]
fn files_archive_stops_at_its_budget() {
    let d = project();
    let zeros = d.join("zeros");
    std::fs::write(&zeros, vec![0u8; 10 << 20]).unwrap();
    let blob = git(&d, &["hash-object", "-w", zeros.to_str().unwrap()]);
    std::fs::remove_file(&zeros).unwrap();
    let listing: String = (0..300)
        .map(|i| format!("100644 blob {}\tz{i}\n", blob.trim()))
        .collect();
    let mut mk = Command::new("git")
        .arg("-C")
        .arg(&d)
        .arg("mktree")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    mk.stdin
        .take()
        .unwrap()
        .write_all(listing.as_bytes())
        .unwrap();
    let tree = String::from_utf8(mk.wait_with_output().unwrap().stdout).unwrap();
    let commit = git(&d, &["commit-tree", tree.trim(), "-m", "dine checkpoint"]);
    git(
        &d,
        &[
            "update-ref",
            "refs/dine/checkpoints/1700000000001",
            commit.trim(),
        ],
    );
    let ws: WorkspaceId = "abcd1235".parse().unwrap();
    let store = Store::new(tmp("bomb"));
    take_ref(&store, &ws, &d, "1700000000001");
    let out = store.download(&ws);
    let started = std::time::Instant::now();
    let r = store.archive_within(&ws, &["proj".into()], &out, 64 << 20);
    let e = r.expect_err("past its budget");
    assert!(format!("{e:#}").contains("more than"), "{e:#}");
    assert!(started.elapsed().as_secs() < 30);
    assert!(!out.exists(), "nothing handed out");
    // Nothing was unpacked under the store.
    let du = Command::new("du")
        .arg("-sk")
        .arg(store.dir(&ws))
        .output()
        .unwrap();
    let kb: u64 = String::from_utf8(du.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(kb < 32 * 1024, "{kb} KB on disk");
}

// ISO-F5: the guest's .gitattributes do not steer host git: `export-subst`
// is not expanded and `export-ignore` hides nothing from the download.
#[test]
fn files_download_ignores_guest_attributes() {
    let d = project();
    std::fs::write(
        d.join(".gitattributes"),
        "v.txt export-subst\nsecret.txt export-ignore\n",
    )
    .unwrap();
    std::fs::write(d.join("v.txt"), "$Format:%H$\n").unwrap();
    std::fs::write(d.join("secret.txt"), "kept\n").unwrap();
    let Saved::New(_) = save(&d, "1700000000003") else {
        panic!()
    };
    let ws: WorkspaceId = "abcd1236".parse().unwrap();
    let store = Store::new(tmp("attrs"));
    take_ref(&store, &ws, &d, "1700000000003");
    let out = store.download(&ws);
    store.archive(&ws, &["proj".into()], &out).unwrap();
    let x = tmp("attrs-out");
    let ok = Command::new("tar")
        .arg("-xzf")
        .arg(&out)
        .arg("-C")
        .arg(&x)
        .status()
        .unwrap();
    assert!(ok.success());
    assert_eq!(
        std::fs::read_to_string(x.join("proj/v.txt")).unwrap(),
        "$Format:%H$\n"
    );
    assert_eq!(
        std::fs::read_to_string(x.join("proj/secret.txt")).unwrap(),
        "kept\n"
    );
}

// ISO-F4: the host's copy of a sandbox's checkpoints has a quota. A guest
// that writes fresh data each turn cannot grow it past the quota: older
// checkpoints are dropped and their objects pruned first, and what still
// does not fit is refused. A bundle carrying more than the one checkpoint
// taken is refused.
#[test]
fn checkpoint_store_keeps_its_quota() {
    let d = project();
    let ws: WorkspaceId = "abcd1237".parse().unwrap();
    let store = Store::new(tmp("quota"));
    let quota = 6 << 20;
    let mut refused = 0;
    for i in 0..8 {
        let mut noise = vec![0u8; 2 << 20];
        use std::io::Read;
        std::fs::File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut noise)
            .unwrap();
        std::fs::write(d.join("noise.bin"), noise).unwrap();
        let stamp = format!("17000000000{:02}", 10 + i);
        let Saved::New(_) = save(&d, &stamp) else {
            panic!()
        };
        let r = format!("refs/dine/checkpoints/{stamp}");
        let bundle = script(checkpoint::BUNDLE, &[d.to_str().unwrap(), &r, "-"], None);
        let f = store.scratch(&ws, "in").unwrap();
        std::fs::write(&f, &bundle).unwrap();
        if let Err(e) = store.take_within(&ws, "proj", &f, quota) {
            assert!(format!("{e:#}").contains("quota"), "{e:#}");
            refused += 1;
        }
        let _ = std::fs::remove_file(&f);
        let du = Command::new("du")
            .arg("-sb")
            .arg(store.dir(&ws))
            .output()
            .unwrap();
        let used: u64 = String::from_utf8(du.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(used <= quota, "turn {i}: the store holds {used} bytes");
    }
    assert!(refused > 0, "never held to its quota");
    assert!(
        store.latest(&ws, "proj").is_some(),
        "the latest that fit is kept"
    );

    // A bundle with every ref of the guest's, not just the one taken.
    let all = script(
        "cd \"$1\" && exec git bundle create -q - --all",
        &[d.to_str().unwrap()],
        None,
    );
    let f = store.scratch(&ws, "in").unwrap();
    std::fs::write(&f, &all).unwrap();
    let e = store
        .take_within(&ws, "proj", &f, 1 << 30)
        .expect_err("more than one ref");
    assert!(format!("{e:#}").contains("one checkpoint"), "{e:#}");
}

// Found by the independent review of ISO-F4: a guest could name its
// checkpoint so it sorted first for good (the latest one, kept when
// others go). A checkpoint must be named by a time no later than now.
#[test]
fn a_checkpoint_named_in_the_future_is_refused() {
    let d = project();
    let Saved::New(_) = save(&d, "9999999999999") else {
        panic!()
    };
    let ws: WorkspaceId = "abcd1238".parse().unwrap();
    let store = Store::new(tmp("future"));
    let r = "refs/dine/checkpoints/9999999999999";
    let bundle = script(checkpoint::BUNDLE, &[d.to_str().unwrap(), r, "-"], None);
    let f = store.scratch(&ws, "in").unwrap();
    std::fs::write(&f, &bundle).unwrap();
    let e = store
        .take(&ws, "proj", &f)
        .expect_err("a stamp in the future");
    assert!(format!("{e:#}").contains("one checkpoint"), "{e:#}");
    assert!(store.latest(&ws, "proj").is_none());
}
