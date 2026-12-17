//! `WorkPack`: a running sandbox's work, packed by dined for another
//! computer. Against the stand-in `msb` of `common::fake`, whose guest
//! commands run for real on the VM's folder.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use data_encoding::BASE64;
use dine_proto::{AgentId, Request, Response};
use std::path::Path;
use std::process::Command;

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

/// The agent's Claude Code session id, from the command dined launched.
fn session_id(w: &World, id: &AgentId) -> String {
    let launched = std::fs::read_to_string(w.guest(id).join(format!("run/sessions/{id}"))).unwrap();
    launched
        .split(|c: char| !(c.is_ascii_hexdigit() || c == '-'))
        .find(|t| t.len() == 36 && dine::work_pack::session_id(t))
        .unwrap_or_else(|| panic!("no session id in {launched}"))
        .to_owned()
}

async fn fetch(w: &World, req: impl Fn(u64) -> Request) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    loop {
        match w.d.request(req(bytes.len() as u64)).await {
            Response::ProfileBlob { data, size } => {
                bytes.extend(BASE64.decode(data.as_bytes()).unwrap());
                if bytes.len() as u64 >= size {
                    return Ok(bytes);
                }
            }
            Response::Error { message } => return Err(message),
            r => panic!("{r:?}"),
        }
    }
}

#[tokio::test]
async fn a_running_sandboxs_work_and_conversation_reach_a_clone_with_no_secret() {
    let w = World::start_with(Vec::new());
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    let guest = w.guest(&id);
    let project = guest.join("workspace/widget");
    std::fs::write(project.join("work.txt"), "half done\n").unwrap();
    let sid = session_id(&w, &id);
    let sessions = guest.join("home/dine/.claude/projects/-workspace-widget");
    std::fs::create_dir_all(sessions.join(&sid).join("subagents")).unwrap();
    std::fs::write(
        sessions.join(format!("{sid}.jsonl")),
        "{\"type\":\"user\",\"uuid\":\"u-1\",\"cwd\":\"/workspace/widget\",\"message\":{\"content\":\"the key is placeholder-test-value\"}}\n",
    )
    .unwrap();
    std::fs::write(
        sessions.join(&sid).join("subagents/agent-a1.jsonl"),
        "{\"cwd\":\"/workspace/widget\"}\n",
    )
    .unwrap();
    // Another session in the folder, not the agent's: left out.
    std::fs::write(
        sessions.join("00000000-0000-0000-0000-000000000000.jsonl"),
        "{}\n",
    )
    .unwrap();

    let ws = id.workspace.clone();
    let pack = fetch(&w, |offset| Request::WorkPack {
        workspace: ws.clone(),
        project: None,
        offset,
        haves: None,
    })
    .await
    .unwrap();

    // Nothing of it stays on the host once it is all handed out.
    let kept = w.d.home.join("data/checkpoints").join(ws.to_string());
    let left: Vec<_> = std::fs::read_dir(&kept)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(
        !left.iter().any(|n| n.to_string_lossy().contains("resume") || n.to_string_lossy().contains("pack")),
        "{left:?}"
    );
    let root = w.msb.join("laptop");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("resume.sh");
    std::fs::write(&file, &pack).unwrap();
    let home = root.join("home");
    let out = Command::new("sh")
        .arg(&file)
        .current_dir(&root)
        .env("HOME", &home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{said}");

    let clone = root.join("widget");
    assert_eq!(
        std::fs::read_to_string(clone.join("work.txt")).unwrap(),
        "half done\n"
    );
    assert!(git(&clone, &["status", "--porcelain"]).contains("?? work.txt"));
    let abs = clone.canonicalize().unwrap().display().to_string();
    let dir = home
        .join(".claude/projects")
        .join(dine::work_pack::claude_project_dir(&abs).unwrap());
    let conv = std::fs::read_to_string(dir.join(format!("{sid}.jsonl"))).unwrap();
    assert!(conv.contains(&format!("\"cwd\":\"{abs}\"")), "{conv}");
    assert!(!conv.contains("placeholder-test-value"), "{conv}");
    assert!(
        conv.lines()
            .last()
            .unwrap()
            .contains(dine::work_pack::NOTICE),
        "{conv}"
    );
    assert!(dir.join(&sid).join("subagents/agent-a1.jsonl").exists());
    assert!(
        !dir.join("00000000-0000-0000-0000-000000000000.jsonl")
            .exists()
    );
    assert!(said.contains(&format!("claude --resume {sid}")), "{said}");
}

/// `dine pull WS` in the person's clone: the same pack, fetched and run.
/// It passes the pack's options on, and says why when it stops.
#[tokio::test]
async fn dine_pull_puts_the_work_in_the_clone_it_runs_in() {
    let w = World::start_with(Vec::new());
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--no-creds"]);
    w.wait_running(&id).await;
    let project = w.guest(&id).join("workspace/widget");
    git(&project, &["checkout", "-q", "-b", "fix"]);
    std::fs::write(project.join("README.md"), "# widget, fixed\n").unwrap();

    // The person's clone: the sandbox's upstream commit, a change of their own.
    let root = w.msb.join("laptop");
    let clone = root.join("widget");
    std::fs::create_dir_all(&root).unwrap();
    git(
        &root,
        &[
            "clone",
            "-q",
            project.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, &["checkout", "-q", "main"]);
    std::fs::write(clone.join("mine.txt"), "mine\n").unwrap();
    let pull = |args: &[&str]| {
        Command::new(common::BIN)
            .arg("pull")
            .arg(id.workspace.to_string())
            .args(args)
            .current_dir(&clone)
            .env("DINE_HOME", &w.d.home)
            .env("HOME", root.join("home"))
            .output()
            .unwrap()
    };
    let out = pull(&[]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--stash"),
        "{out:?}"
    );
    assert!(clone.join("mine.txt").exists());

    let out = pull(&["--stash"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(clone.join("README.md")).unwrap(),
        "# widget, fixed\n"
    );
    assert_eq!(
        git(&clone, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "fix"
    );
}

/// `dine handoff` in the person's clone: a new sandbox gets the clone's
/// work and its newest Claude Code conversation, and its agent resumes it.
#[tokio::test]
async fn dine_handoff_starts_a_sandbox_that_resumes_the_local_conversation() {
    let w = World::start_with(Vec::new());
    let root = w.msb.join("laptop");
    let clone = root.join("shop");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join("README.md"), "# shop\n").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-q", "-m", "first"]);
    git(
        &clone,
        &[
            "remote",
            "add",
            "origin",
            "https://example.com/alice/shop.git",
        ],
    );
    std::fs::write(clone.join("draft.txt"), "started here\n").unwrap();
    let home = root.join("home");
    let abs = clone.canonicalize().unwrap().display().to_string();
    let local = home
        .join(".claude/projects")
        .join(dine::work_pack::claude_project_dir(&abs).unwrap());
    std::fs::create_dir_all(&local).unwrap();
    const SID: &str = "1b4e28ba-2fa1-11d2-883f-0016d3cca427";
    std::fs::write(
        local.join(format!("{SID}.jsonl")),
        format!("{{\"type\":\"user\",\"cwd\":\"{abs}\",\"message\":{{\"content\":\"token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 and laptop-only-value-0123\"}}}}\n"),
    )
    .unwrap();

    let out = Command::new(common::BIN)
        .args([
            "handoff",
            "--no-attach",
            "--no-creds",
            "--yes",
            "run the tests again",
        ])
        .current_dir(&clone)
        .env("DINE_HOME", &w.d.home)
        // A secret of this computer's, by its variable's name.
        .env("SHOP_DEPLOY_KEY", "laptop-only-value-0123")
        .env("HOME", &home)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}\n{}", w.d.log());
    let id: AgentId = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .find_map(|t| t.parse().ok())
        .unwrap_or_else(|| panic!("no agent id in {out:?}"));
    w.wait_running(&id).await;

    let guest = w.guest(&id);
    let project = guest.join("workspace/shop");
    assert_eq!(
        std::fs::read_to_string(project.join("draft.txt")).unwrap(),
        "started here\n"
    );
    assert_eq!(git(&project, &["log", "-1", "--format=%s"]).trim(), "first");
    assert_eq!(
        git(&project, &["remote", "get-url", "origin"]).trim(),
        "https://example.com/alice/shop.git"
    );
    // The stand-in msb runs guest commands on the VM's folder, so the
    // session lands in the folder named after that path.
    let there = project.canonicalize().unwrap().display().to_string();
    let conv = std::fs::read_to_string(
        guest
            .join("home/dine/.claude/projects")
            .join(dine::work_pack::claude_project_dir(&there).unwrap())
            .join(format!("{SID}.jsonl")),
    )
    .unwrap();
    assert!(!conv.contains("ABCDEFGHIJKLMNOPQRSTUVWXYZ"), "{conv}");
    assert!(!conv.contains("laptop-only-value"), "{conv}");
    // The agent was started on that session, to resume it.
    let launched = std::fs::read_to_string(guest.join(format!("run/sessions/{id}"))).unwrap();
    assert!(
        launched.contains(SID) && launched.contains("--resume"),
        "{launched}"
    );
    // The prompt waits for it as a message, not as a new conversation's.
    let Response::Messages { messages } =
        w.d.request(Request::Messages { agent: id.clone() }).await
    else {
        panic!()
    };
    assert_eq!(
        messages.first().map(|m| m.text.as_str()),
        Some("run the tests again")
    );
    assert!(
        !project
            .parent()
            .unwrap()
            .join(".dine/uploads")
            .read_dir()
            .is_ok_and(|mut d| d.next().is_some()),
        "the pack is left in the sandbox"
    );
}

/// A running Claude Code sandbox whose session folder holds, next to a
/// subagent's file, the AppleDouble file a Mac's tar packs for a file with
/// extended attributes (`._agent-a1.jsonl`), and an uncommitted file. Its
/// agent, its session, and the person's computer: an empty folder.
async fn sandbox_with_appledouble(w: &World) -> (AgentId, String, std::path::PathBuf) {
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--no-creds"]);
    w.wait_running(&id).await;
    let guest = w.guest(&id);
    std::fs::write(guest.join("workspace/widget/work.txt"), "half done\n").unwrap();
    let sid = session_id(w, &id);
    let sessions = guest.join("home/dine/.claude/projects/-workspace-widget");
    let subagents = sessions.join(&sid).join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    std::fs::write(
        sessions.join(format!("{sid}.jsonl")),
        "{\"type\":\"user\",\"uuid\":\"u-1\",\"cwd\":\"/workspace/widget\",\"message\":{\"content\":\"hi\"}}\n",
    )
    .unwrap();
    std::fs::write(
        subagents.join("agent-a1.jsonl"),
        "{\"cwd\":\"/workspace/widget\"}\n",
    )
    .unwrap();
    std::fs::write(
        subagents.join("._agent-a1.jsonl"),
        b"\x00\x05\x16\x07\x00\x02\x00\x00Mac OS X        ",
    )
    .unwrap();
    let root = w.msb.join("laptop");
    std::fs::create_dir_all(root.join("home")).unwrap();
    (id, sid, root)
}

/// `dine pull` run in `root`, with `args`.
fn dine_pull(w: &World, id: &AgentId, root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(common::BIN)
        .arg("pull")
        .arg(id.workspace.to_string())
        .args(args)
        .current_dir(root)
        .env("DINE_HOME", &w.d.home)
        .env("HOME", root.join("home"))
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap()
}

/// `dine pull --no-session` brings the code without reading the
/// conversation, so a session folder dined could not pack stops nothing.
#[tokio::test]
async fn dine_pull_no_session_does_not_read_the_session_folder() {
    let w = World::start_with(Vec::new());
    let (id, _sid, root) = sandbox_with_appledouble(&w).await;
    let into = root.join("widget");
    let out = dine_pull(
        &w,
        &id,
        &root,
        &["--no-session", "--into", into.to_str().unwrap()],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(into.join("work.txt")).unwrap(),
        "half done\n"
    );
    assert!(!root.join("home/.claude").exists());
}

/// `dine pull --save FILE` writes FILE whole or not at all: when dined
/// cannot make the pack, no file is left, and a file already there stays.
#[tokio::test]
async fn dine_pull_save_leaves_no_file_when_the_pack_fails() {
    let w = World::start_with(Vec::new());
    let (id, _sid, root) = sandbox_with_appledouble(&w).await;
    let file = root.join("pack.sh");
    let out = dine_pull(&w, &id, &root, &["nope", "--save", file.to_str().unwrap()]);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no project nope"),
        "{out:?}"
    );
    assert!(!file.exists(), "{out:?}");
    assert_eq!(
        std::fs::read_dir(&root).unwrap().count(),
        1,
        "only home/ is left"
    );

    std::fs::write(&file, "mine\n").unwrap();
    let out = dine_pull(&w, &id, &root, &["--save", file.to_str().unwrap()]);
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine\n");
}

/// A file in the session folder that is no session's (the AppleDouble
/// `._agent-a1.jsonl` an older handoff from a Mac left there) is left
/// out: `dine pull` brings the code and the conversation without it.
#[tokio::test]
async fn dine_pull_leaves_out_files_in_the_session_folder_that_are_no_sessions() {
    let w = World::start_with(Vec::new());
    let (id, sid, root) = sandbox_with_appledouble(&w).await;
    let into = root.join("widget");
    let out = dine_pull(&w, &id, &root, &["--into", into.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(into.join("work.txt")).unwrap(),
        "half done\n"
    );
    let abs = into.canonicalize().unwrap().display().to_string();
    let dir = root
        .join("home/.claude/projects")
        .join(dine::work_pack::claude_project_dir(&abs).unwrap());
    assert!(dir.join(format!("{sid}.jsonl")).is_file());
    let subagents = dir.join(&sid).join("subagents");
    assert!(subagents.join("agent-a1.jsonl").is_file());
    assert!(!subagents.join("._agent-a1.jsonl").exists());
}

/// `dine pull --no-session --save FILE` saves a pack of the code only:
/// the conversation is not in it, and running it brings the code.
#[tokio::test]
async fn dine_pull_no_session_save_saves_the_code_only() {
    let w = World::start_with(Vec::new());
    let (id, _sid, root) = sandbox_with_appledouble(&w).await;
    let file = root.join("pack.sh");
    let out = dine_pull(
        &w,
        &id,
        &root,
        &["--no-session", "--save", file.to_str().unwrap()],
    );
    assert!(out.status.success(), "{out:?}");
    let listed = Command::new("sh")
        .arg("-c")
        .arg(r#"skip=$(sed -n 's/^skip=//p' "$1"); tail -n +"$skip" "$1" | tar -tzf -"#)
        .arg("sh")
        .arg(&file)
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout);
    assert!(listed.contains("repo.bundle"), "{listed}");
    assert!(!listed.contains("claude"), "{listed}");

    let into = root.join("widget");
    let ran = Command::new("sh")
        .arg(&file)
        .args(["--into", into.to_str().unwrap()])
        .current_dir(&root)
        .env("HOME", root.join("home"))
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    assert!(ran.status.success(), "{ran:?}");
    assert_eq!(
        std::fs::read_to_string(into.join("work.txt")).unwrap(),
        "half done\n"
    );
    assert!(!root.join("home/.claude").exists());
}

/// A handoff from a Mac whose tar packs an AppleDouble `._<name>` beside
/// every file (as bsdtar does for files with extended attributes, such as
/// `com.apple.provenance`) leaves none in the sandbox, and the work pulls
/// back into a new folder. (The stand-in msb puts the session under the
/// VM folder's own path, not `/workspace/shop`, so it is not pulled here.)
#[tokio::test]
async fn a_handoff_packed_by_a_macs_tar_pulls_back() {
    let w = World::start_with(Vec::new());
    let root = w.msb.join("laptop");
    let clone = root.join("shop");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join("README.md"), "# shop\n").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-q", "-m", "first"]);
    // Its remote, which a new folder fetches what the pack builds on from.
    let up = root.join("upstream.git");
    git(&root, &["init", "-q", "--bare", up.to_str().unwrap()]);
    git(&clone, &["remote", "add", "origin", up.to_str().unwrap()]);
    git(&clone, &["push", "-q", "origin", "main"]);
    std::fs::write(clone.join("draft.txt"), "started here\n").unwrap();
    let home = root.join("home");
    let abs = clone.canonicalize().unwrap().display().to_string();
    let local = home
        .join(".claude/projects")
        .join(dine::work_pack::claude_project_dir(&abs).unwrap());
    const SID: &str = "1b4e28ba-2fa1-11d2-883f-0016d3cca427";
    std::fs::create_dir_all(local.join(format!("{SID}/subagents"))).unwrap();
    std::fs::write(
        local.join(format!("{SID}.jsonl")),
        format!("{{\"type\":\"user\",\"uuid\":\"u-1\",\"cwd\":\"{abs}\",\"message\":{{\"content\":\"hi\"}}}}\n"),
    )
    .unwrap();
    std::fs::write(
        local.join(format!("{SID}/subagents/agent-a1.jsonl")),
        format!("{{\"cwd\":\"{abs}\"}}\n"),
    )
    .unwrap();
    // The Mac's tar, ahead of the real one on PATH.
    let real = Command::new("sh")
        .args(["-c", "command -v tar"])
        .output()
        .unwrap();
    let real = String::from_utf8(real.stdout).unwrap().trim().to_owned();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("tar"),
        format!(
            r#"#!/bin/sh
if [ "$1" = -czf ] && [ "$3" = -C ]; then
  find "$4" -type f ! -name '._*' | while IFS= read -r f; do
    printf '\000\005\026\007\000\002\000\000Mac OS X        ' >"$(dirname "$f")/._$(basename "$f")"
  done
fi
exec {real} "$@"
"#
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(bin.join("tar"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());

    let out = Command::new(common::BIN)
        .args(["handoff", "--no-attach", "--no-creds", "--yes"])
        .current_dir(&clone)
        .env("DINE_HOME", &w.d.home)
        .env("HOME", &home)
        .env("PATH", &path)
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}\n{}", w.d.log());
    let id: AgentId = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .find_map(|t| t.parse().ok())
        .unwrap_or_else(|| panic!("no agent id in {out:?}"));
    w.wait_running(&id).await;
    let guest = w.guest(&id);
    let there = guest
        .join("workspace/shop")
        .canonicalize()
        .unwrap()
        .display()
        .to_string();
    let sessions = guest
        .join("home/dine/.claude/projects")
        .join(dine::work_pack::claude_project_dir(&there).unwrap());
    assert!(
        sessions
            .join(format!("{SID}/subagents/agent-a1.jsonl"))
            .is_file()
    );
    assert!(
        !sessions
            .join(format!("{SID}/subagents/._agent-a1.jsonl"))
            .exists()
    );
    assert!(!sessions.join(format!("._{SID}.jsonl")).exists());

    let into = root.join("back");
    let out = dine_pull(&w, &id, &root, &["--into", into.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(into.join("draft.txt")).unwrap(),
        "started here\n"
    );
}
