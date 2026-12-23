//! Moving work with nothing installed on the computer: the lines the app
//! shows (`curl -fsSL <app>/handoff/<code> | sh`, `curl -fsSL <app>/handoff | sh`),
//! run with the real sh, curl and git against a real dined in LAN-open
//! mode (the stand-in msb of `common::fake` underneath). curl reaches
//! dined straight, as the sign-in proxy would: a stand-in `curl` first on
//! PATH adds the proxy's secret header, as the proxy does.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use common::ws::request_with;
use dine_proto::{AgentId, Request, Response};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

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

fn world() -> World {
    World::start_activated_with(vec![("DINE_APP_URL".into(), "http://@LAN@/".into())])
}

/// A folder with a `curl` that adds the sign-in proxy's secret, to put
/// first on PATH.
fn proxy_curl(root: &Path) -> PathBuf {
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v curl"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let shim = bin.join("curl");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nexec {} -H 'X-Dine-Proxy-Secret: {}' \"$@\"\n",
            real.trim(),
            common::LAN_PROXY_SECRET
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn path_with(bin: &Path) -> String {
    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap())
}

async fn this_machine(w: &World) -> String {
    match w.d.request(Request::Fleet).await {
        Response::Fleet { machines, .. } => machines[0].id.clone(),
        r => panic!("{r:?}"),
    }
}

/// `curl ... /handoff | sh -s -- <args>` run in `clone`, up to the code
/// it shows; then `decide` and `end`.
struct Line {
    child: std::process::Child,
    told: std::sync::mpsc::Receiver<Result<String, String>>,
    code: String,
}

fn start_line(w: &World, clone: &Path, home: &Path, args: &str, env: &[(&str, &str)]) -> Line {
    start_line_by(w, clone, home, &format!("sh -s -- {args}"), env)
}

/// The same, the script given to `run`.
fn start_line_by(w: &World, clone: &Path, home: &Path, run: &str, env: &[(&str, &str)]) -> Line {
    let addr = w.d.lan_addr();
    let bin = proxy_curl(&w.msb.join("laptop"));
    let mut child = Command::new("sh")
        .args(["-c", &format!("curl -fsSL 'http://{addr}/handoff' | {run}")])
        .current_dir(clone)
        .env("PATH", path_with(&bin))
        .env("HOME", home)
        .envs(env.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let (tx, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut all = String::new();
        let mut line = String::new();
        while err.read_line(&mut line).unwrap_or(0) > 0 {
            if let Some(code) = line.trim().strip_prefix("and check the code there is") {
                tx.send(Ok(code.trim().to_owned())).unwrap();
            }
            all.push_str(&line);
            line.clear();
        }
        let _ = tx.send(Err(all));
    });
    let code = match told.recv_timeout(Duration::from_secs(60)).unwrap() {
        Ok(c) => c,
        Err(all) => panic!("no code shown: {all}\n{}", w.d.log()),
    };
    Line { child, told, code }
}

async fn decide(w: &World, code: &str, approve: bool) {
    decide_with(w, code, approve, false).await;
}

async fn decide_with(w: &World, code: &str, approve: bool, credentials: bool) {
    let r = request_with(
        w.d.lan_addr(),
        None,
        Request::DeviceDecide {
            user_code: code.to_owned(),
            approve,
            machine: None,
            credentials,
        },
    )
    .await;
    assert_eq!(r, Response::Ok);
}

/// How the line ended: its exit, what it printed, and what it told.
async fn end(line: Line) -> (bool, String, String) {
    let Line { child, told, .. } = line;
    let out = tokio::task::spawn_blocking(move || child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let told = told
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap_err();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        told,
    )
}

/// The agent a line that succeeded printed.
fn agent_in(w: &World, said: &str) -> AgentId {
    let addr = w.d.lan_addr();
    let url = said
        .lines()
        .find_map(|l| l.trim().strip_prefix(&format!("http://{addr}/a/")))
        .unwrap_or_else(|| panic!("{said}"));
    url.rsplit('/').next().unwrap().parse().unwrap()
}

/// The common case that failed: a private repository's clone whose remote
/// is SSH, approved with no credentials. The sandbox cannot reach that
/// remote, so the history it lacks comes from the computer.
#[tokio::test]
async fn a_clone_of_an_ssh_remote_arrives_whole_without_credentials() {
    let w = world();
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
            "git@github.invalid:alice/shop.git",
        ],
    );
    // As after a push: the remote-tracking branch has "first".
    git(&clone, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    std::fs::write(clone.join("README.md"), "# shop, second\n").unwrap();
    git(&clone, &["commit", "-q", "-am", "second"]);

    let line = start_line(
        &w,
        &clone,
        &root.join("home"),
        "--no-session --yes 'carry on'",
        &[],
    );
    decide(&w, &line.code.clone(), true).await;
    let (ok, said, told) = end(line).await;
    assert!(ok, "{said}\n{told}\n{}", w.d.log());
    let agent = agent_in(&w, &said);
    w.wait_running(&agent).await;
    let project = w.guest(&agent).join("workspace/shop");
    assert_eq!(
        git(&project, &["log", "--format=%s", "main"]).trim(),
        "second\nfirst"
    );
}

/// Approved without the person's default credentials, the agent still
/// gets its own model sign-in, as `dine new` gives it (a placeholder; the
/// value stays with msb's proxy), and none of the other defaults.
#[tokio::test]
async fn an_agent_approved_without_credentials_is_signed_in_to_its_model() {
    let w = world();
    let vault = dine::vault::Vault::on(common::state_db(&w.d.home));
    for (name, env, host) in [
        ("claude", "CLAUDE_CODE_OAUTH_TOKEN", "api.anthropic.com"),
        ("github", "GH_TOKEN", "github.com"),
    ] {
        vault
            .add(dine::vault::Credential {
                name: name.into(),
                env: env.into(),
                hosts: vec![host.into()],
                value: format!("{name}-secret-value-0123"),
                grant_by_default: Some(true),
                ..Default::default()
            })
            .unwrap();
    }
    let root = w.msb.join("laptop");
    let clone = root.join("shop");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join("README.md"), "# shop\n").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-q", "-m", "first"]);

    let line = start_line(&w, &clone, &root.join("home"), "--no-session --yes", &[]);
    decide(&w, &line.code.clone(), true).await;
    let (ok, said, told) = end(line).await;
    assert!(ok, "{said}\n{told}\n{}", w.d.log());
    let agent = agent_in(&w, &said);
    w.wait_running(&agent).await;
    let (ws, _) = w.d.agent(&agent).await;
    assert_eq!(ws.policy.credentials, vec!["claude".to_owned()]);
    let rules = std::fs::read_to_string(
        w.msb
            .join("vms")
            .join(agent.workspace.sandbox_name())
            .join("active"),
    )
    .unwrap();
    assert!(rules.contains("E\tCLAUDE_CODE_OAUTH_TOKEN\t"), "{rules}");
    assert!(!rules.contains("GH_TOKEN"), "{rules}");
    assert!(!rules.contains("secret-value"), "{rules}");
}

/// The person approving sees which repository the agent's GitHub access is
/// for, and it is for that one, whatever the upload says after approval.
// The script's git and curl run while GitHub's stand-in answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn github_access_is_for_the_repository_approved_not_one_named_later() {
    let (api, _seen) = crate::github_app_daemon::fake_github().await;
    let w = World::start_activated_with(vec![
        ("DINE_APP_URL".into(), "http://@LAN@/".into()),
        ("DINE_GITHUB_API".into(), api),
    ]);
    let whole = crate::github_app_daemon::installed(&w.d).await;
    let r =
        w.d.request(Request::CredDefault {
            name: whole,
            on: true,
        })
        .await;
    assert_eq!(r, Response::Ok);
    let root = w.msb.join("laptop");
    let clone = root.join("shop");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join("README.md"), "# shop\n").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-q", "-m", "first"]);
    let origin = "git@github.com:octo-org/web.git";
    git(&clone, &["remote", "add", "origin", origin]);

    let forged = "sed 's#word origin \"$origin\"#word origin https://github.com/octo-org/api#' | sh -s -- --no-session --yes --full";
    let line = start_line_by(&w, &clone, &root.join("home"), forged, &[]);
    let r = request_with(
        w.d.lan_addr(),
        None,
        Request::DeviceLookup {
            user_code: line.code.clone(),
        },
    )
    .await;
    let Response::DeviceRequest { github, .. } = r else {
        panic!("{r:?}")
    };
    assert_eq!(github.as_deref(), Some("octo-org/web"));
    decide_with(&w, &line.code.clone(), true, true).await;
    let (ok, said, told) = end(line).await;
    assert!(ok, "{said}\n{told}\n{}", w.d.log());
    let agent = agent_in(&w, &said);
    w.wait_running(&agent).await;
    // The upload did name the other one.
    let project = w.guest(&agent).join("workspace/shop");
    let origin = git(&project, &["remote", "get-url", "origin"]);
    assert_eq!(origin.trim(), "https://github.com/octo-org/api");
    let (ws, _) = w.d.agent(&agent).await;
    assert_eq!(ws.policy.credentials, ["github-octo-org-web-full"]);
}

/// A sandbox that fails to start fails the line, with the reason: the
/// terminal never prints success for work that did not arrive.
#[tokio::test]
async fn a_sandbox_that_fails_fails_the_line_with_its_reason() {
    let w = world();
    let root = w.msb.join("laptop");
    let clone = root.join("shop");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join("README.md"), "# shop\n").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-q", "-m", "first"]);
    // msb cannot reach the new sandbox's guest.
    std::fs::write(w.msb.join("fail-exec"), "").unwrap();

    let line = start_line(&w, &clone, &root.join("home"), "--no-session --yes", &[]);
    decide(&w, &line.code.clone(), true).await;
    let (ok, said, told) = end(line).await;
    assert!(!ok, "{said}\n{told}");
    assert!(
        told.contains("starting the agent failed")
            && told.contains("the sandbox's agent did not answer"),
        "{told}"
    );
    assert!(!said.contains("/a/"), "no agent offered: {said}");
}

/// The app's Resume on my computer: one line, run in the person's clone,
/// brings the sandbox's work; the line works once.
#[tokio::test]
async fn the_resume_line_brings_the_work_once() {
    let w = world();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--no-creds"]);
    w.wait_running(&id).await;
    let project = w.guest(&id).join("workspace/widget");
    git(&project, &["checkout", "-q", "-b", "fix"]);
    std::fs::write(project.join("README.md"), "# widget, fixed\n").unwrap();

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
    let bin = proxy_curl(&root);

    let addr = w.d.lan_addr();
    let link = Request::PackLink {
        machine: this_machine(&w).await,
        workspace: id.workspace.clone(),
        project: None,
    };
    let Response::PackLink { url, expires_secs } = request_with(addr, None, link.clone()).await
    else {
        panic!()
    };
    assert_eq!(expires_secs, 300);
    assert!(url.starts_with(&format!("http://{addr}/handoff/")), "{url}");

    let run = |url: &str| {
        Command::new("sh")
            .args(["-c", &format!("curl -fsSL '{url}' | sh")])
            .current_dir(&clone)
            .env("PATH", path_with(&bin))
            .env("HOME", root.join("home"))
            .output()
            .unwrap()
    };
    // Changes of the person's own stop it before the line is used up.
    std::fs::write(clone.join("mine.txt"), "mine\n").unwrap();
    let out = run(&url);
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.contains("| sh -s -- --stash") && said.contains("the line still works"),
        "{said}"
    );
    std::fs::remove_file(clone.join("mine.txt")).unwrap();

    let out = run(&url);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{said}\n{}", w.d.log());
    assert_eq!(
        std::fs::read_to_string(clone.join("README.md")).unwrap(),
        "# widget, fixed\n"
    );
    assert_eq!(
        git(&clone, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "fix"
    );

    // Used once: the same line again changes nothing and says why.
    let out = run(&url);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("used already or has expired"),
        "{out:?}"
    );

    // The sandbox's audit log says who took its work.
    let Response::Audit { entries } =
        w.d.request(Request::SandboxAudit {
            workspace: id.workspace.clone(),
        })
        .await
    else {
        panic!()
    };
    assert!(
        entries
            .iter()
            .any(|e| e.service == "handoff" && e.action == "work pack sent"),
        "{entries:?}"
    );

    // Without the proxy's secret, nothing is answered.
    let real = Command::new("sh")
        .args([
            "-c",
            &format!("command curl -sS -o /dev/null -w '%{{http_code}}' 'http://{addr}/handoff'"),
        ])
        .env("PATH", std::env::var("PATH").unwrap())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&real.stdout), "403");
}

/// `curl .../handoff | sh` in a clone: the terminal shows a code, the
/// person approves it in the app, and a new sandbox resumes the clone's
/// newest conversation, its secrets masked on both sides.
#[tokio::test]
async fn the_handoff_line_starts_an_agent_once_approved() {
    let w = world();
    let addr = w.d.lan_addr();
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
            "https://alice:hunter2-pass@example.com/alice/shop.git",
        ],
    );
    std::fs::write(clone.join("draft.txt"), "started here\n").unwrap();
    let home = root.join("home");
    let abs = clone.canonicalize().unwrap().display().to_string();
    let local = home
        .join(".claude/projects")
        .join(dine::work_pack::claude_project_dir(&abs).unwrap());
    std::fs::create_dir_all(local.join(format!("{SID}/subagents"))).unwrap();
    std::fs::write(
        local.join(format!("{SID}.jsonl")),
        format!("{{\"type\":\"user\",\"cwd\":\"{abs}\",\"message\":{{\"content\":\"token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 and laptop-only-value-0123\"}}}}\n"),
    )
    .unwrap();
    std::fs::write(
        local.join(format!("{SID}/subagents/agent-a1.jsonl")),
        "{}\n",
    )
    .unwrap();
    let bin = proxy_curl(&root);

    let mut child = Command::new("sh")
        .args([
            "-c",
            &format!("curl -fsSL 'http://{addr}/handoff' | sh -s -- --yes 'run the tests again'"),
        ])
        .current_dir(&clone)
        .env("PATH", path_with(&bin))
        .env("HOME", &home)
        .env("SHOP_DEPLOY_KEY", "laptop-only-value-0123")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The code the terminal shows.
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut all = String::new();
        let mut line = String::new();
        while err.read_line(&mut line).unwrap_or(0) > 0 {
            if let Some(code) = line.trim().strip_prefix("and check the code there is") {
                tx.send(Ok(code.trim().to_owned())).unwrap();
            }
            all.push_str(&line);
            line.clear();
        }
        let _ = tx.send(Err(all));
    });
    let code = match rx.recv_timeout(Duration::from_secs(60)).unwrap() {
        Ok(c) => c,
        Err(all) => panic!("no code shown: {all}\n{}", w.d.log()),
    };

    // A made-up code is not waiting; the real one is, with the terminal's words.
    let r = request_with(
        addr,
        None,
        Request::DeviceLookup {
            user_code: "BCDF-GHJK".into(),
        },
    )
    .await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let r = request_with(
        addr,
        None,
        Request::DeviceLookup {
            user_code: code.to_lowercase(),
        },
    )
    .await;
    let Response::DeviceRequest {
        folder,
        branch,
        prompt,
        ..
    } = r
    else {
        panic!("{r:?}")
    };
    assert_eq!((folder.as_str(), branch.as_str()), (abs.as_str(), "main"));
    // The first message is shown before it is approved, not sent after.
    assert_eq!(prompt.as_deref(), Some("run the tests again"));
    let r = request_with(
        addr,
        None,
        Request::DeviceDecide {
            user_code: code.clone(),
            approve: true,
            machine: None,
            credentials: false,
        },
    )
    .await;
    assert_eq!(r, Response::Ok);

    let out = tokio::task::spawn_blocking(move || child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let told = rx
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap_err();
    assert!(out.status.success(), "{said}\n{told}\n{}", w.d.log());
    // The terminal says who approved it, and where, before it sends.
    assert!(told.contains("Approved by the app on "), "{told}");
    let url = said
        .lines()
        .find_map(|l| l.trim().strip_prefix(&format!("http://{addr}/a/")))
        .unwrap_or_else(|| panic!("{said}"));
    let agent: AgentId = url.rsplit('/').next().unwrap().parse().unwrap();
    w.wait_running(&agent).await;

    let guest = w.guest(&agent);
    let project = guest.join("workspace/shop");
    assert_eq!(
        std::fs::read_to_string(project.join("draft.txt")).unwrap(),
        "started here\n"
    );
    assert_eq!(git(&project, &["log", "-1", "--format=%s"]).trim(), "first");
    // The remote, without the password that was in it.
    assert_eq!(
        git(&project, &["remote", "get-url", "origin"]).trim(),
        "https://example.com/alice/shop.git"
    );
    let there = project.canonicalize().unwrap().display().to_string();
    let sessions = guest
        .join("home/dine/.claude/projects")
        .join(dine::work_pack::claude_project_dir(&there).unwrap());
    let conv = std::fs::read_to_string(sessions.join(format!("{SID}.jsonl"))).unwrap();
    assert!(conv.contains(&there), "{conv}");
    assert!(
        !conv.contains("ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
        "masked by dine: {conv}"
    );
    assert!(
        !conv.contains("laptop-only-value"),
        "masked on the computer: {conv}"
    );
    assert!(
        sessions
            .join(format!("{SID}/subagents/agent-a1.jsonl"))
            .exists()
    );
    let launched = std::fs::read_to_string(guest.join(format!("run/sessions/{agent}"))).unwrap();
    assert!(
        launched.contains(SID) && launched.contains("--resume"),
        "{launched}"
    );
    let Response::Messages { messages } =
        w.d.request(Request::Messages {
            agent: agent.clone(),
        })
        .await
    else {
        panic!()
    };
    assert_eq!(
        messages.first().map(|m| m.text.as_str()),
        Some("run the tests again")
    );
    let Response::Audit { entries } =
        w.d.request(Request::SandboxAudit {
            workspace: agent.workspace.clone(),
        })
        .await
    else {
        panic!()
    };
    assert!(
        entries
            .iter()
            .any(|e| e.service == "handoff" && e.action == "work brought in"),
        "{entries:?}"
    );
    // Nothing of the upload stays on the gateway.
    let kept = w.d.home.join("data/handoff");
    assert!(
        kept.read_dir().map_or(true, |mut d| d.next().is_none()),
        "{kept:?}"
    );
}

/// A terminal that is denied sends nothing and says so.
#[tokio::test]
async fn a_denied_terminal_sends_nothing() {
    let w = world();
    let addr = w.d.lan_addr();
    let root = w.msb.join("laptop");
    let clone = root.join("shop");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join("README.md"), "# shop\n").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-q", "-m", "first"]);
    let bin = proxy_curl(&root);
    let mut child = Command::new("sh")
        .args([
            "-c",
            &format!("curl -fsSL 'http://{addr}/handoff' | sh -s -- --yes"),
        ])
        .current_dir(&clone)
        .env("PATH", path_with(&bin))
        .env("HOME", root.join("home"))
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    let code = loop {
        line.clear();
        assert!(err.read_line(&mut line).unwrap() > 0, "no code shown");
        if let Some(c) = line.trim().strip_prefix("and check the code there is") {
            break c.trim().to_owned();
        }
    };
    let r = request_with(
        addr,
        None,
        Request::DeviceDecide {
            user_code: code,
            approve: false,
            machine: None,
            credentials: false,
        },
    )
    .await;
    assert_eq!(r, Response::Ok);
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut err, &mut rest).unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(rest.contains("denied"), "{rest}");
    let Response::Workspaces { workspaces, .. } = w.d.request(Request::List).await else {
        panic!()
    };
    assert!(workspaces.is_empty(), "{workspaces:?}");
}

const SID: &str = "1b4e28ba-2fa1-11d2-883f-0016d3cca427";
