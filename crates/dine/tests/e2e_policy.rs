//! Changing a running sandbox from outside: credentials, network, mounts.

use crate::common;
use common::{Dine, SHELL};
use dine_proto::{PolicyChange, Request, Response};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

fn secret() -> String {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).unwrap();
    format!(
        "real-secret-{}",
        b.iter().map(|x| format!("{x:02x}")).collect::<String>()
    )
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn a_credential_reaches_only_its_hosts_and_never_enters_the_sandbox() {
    let d = Dine::start();
    let value = secret();
    let add = Request::CredAdd {
        name: "echo".into(),
        env: "ECHO_TOKEN".into(),
        hosts: vec!["httpbin.org".into()],
        value: Some(value.clone()),
        headers: vec![],
    };
    assert_eq!(d.request(add).await, Response::Ok);
    let keyed = secret();
    let add = Request::CredAdd {
        name: "keyed".into(),
        env: "KEYED_API_KEY".into(),
        hosts: vec!["httpbin.org".into()],
        value: Some(keyed.clone()),
        headers: vec!["X-Dine-Key".into()],
    };
    assert_eq!(d.request(add).await, Response::Ok);
    let off = Request::CredAdd {
        name: "unused".into(),
        env: "UNUSED_TOKEN".into(),
        hosts: vec!["httpbin.org".into()],
        value: Some(secret()),
        headers: vec![],
    };
    assert_eq!(d.request(off).await, Response::Ok);
    for name in ["echo", "keyed"] {
        let on = Request::CredDefault {
            name: name.into(),
            on: true,
        };
        assert_eq!(d.request(on).await, Response::Ok);
    }
    // No --cred: a new sandbox gets only the credentials set on by default.
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    let unused = t.run("echo unused=[$UNUSED_TOKEN]").await;
    assert!(
        unused.contains("unused=[]"),
        "a credential left off gets no placeholder: {unused}"
    );

    let env = t.run("echo token=$ECHO_TOKEN").await;
    assert!(
        env.contains("token=$MSB_ECHO_TOKEN"),
        "the sandbox holds a placeholder: {env}"
    );
    let sent = t.run(r#"curl -s -m 20 -H "Authorization: Bearer $ECHO_TOKEN" https://httpbin.org/headers | grep -o 'Bearer [a-z0-9-]*'"#).await;
    assert!(
        sent.contains(&format!("Bearer {value}")),
        "the allowed host gets the real value: {sent}"
    );
    let in_its_header = t
        .run(r#"curl -s -m 20 -H "X-Dine-Key: $KEYED_API_KEY" https://httpbin.org/headers | grep -io 'x-dine-key": "[a-z0-9-]*'"#)
        .await;
    assert!(
        in_its_header.contains(&keyed),
        "a header-bound credential is swapped in its header: {in_its_header}"
    );
    let other_header = t
        .run(r#"curl -s -m 20 -H "Authorization: Bearer $KEYED_API_KEY" https://httpbin.org/headers; echo"#)
        .await;
    assert!(
        !other_header.contains(&keyed),
        "and in no other header: {other_header}"
    );
    let elsewhere = t.run(r#"curl -s -m 20 -o /dev/null -w 'code=%{http_code}' -H "Authorization: Bearer $ECHO_TOKEN" https://postman-echo.com/headers"#).await;
    assert!(
        elsewhere.contains("code=403"),
        "another host is refused: {elsewhere}"
    );
    let leaked = t
        .run(&format!(
            "grep -rs {value} /home /etc /tmp /workspace /run | wc -l; env | grep -c {value}"
        ))
        .await;
    assert!(
        leaked.contains("\r\n0\r\n0\r\n"),
        "the real value appears nowhere in the guest: {leaked}"
    );

    let list = d.request(Request::CredList).await;
    assert!(
        !format!("{list:?}").contains(&value),
        "listing never shows values"
    );
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn a_network_rule_applies_to_a_running_sandbox_and_the_agent_resumes() {
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    let probe = "curl -s -m 10 -o /dev/null -w 'code=%{http_code}' https://example.com; echo; curl -s -m 10 -o /dev/null -w 'gh=%{http_code}' https://github.com";
    assert!(t.run(probe).await.contains("code=200"));
    t.type_str("touch /home/dine/kept-across-restart\r").await;
    drop(t);

    let deny = Request::UpdatePolicy {
        workspace: agent.workspace.clone(),
        change: PolicyChange::NetDeny {
            host: "example.com".into(),
        },
    };
    assert_eq!(d.request(deny).await, Response::Ok);
    d.wait_restarted(&agent).await;

    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    let after = t.run(probe).await;
    assert!(
        !after.contains("code=200"),
        "example.com is blocked now: {after}"
    );
    assert!(
        after.contains("gh=200"),
        "the rest of the internet still works: {after}"
    );
    assert!(
        t.run("ls /home/dine/kept-across-restart")
            .await
            .contains("/home/dine/kept-across-restart"),
        "the disk survives"
    );
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn a_host_directory_mounts_read_only_into_a_running_sandbox() {
    let d = Dine::start();
    let dir = std::env::temp_dir().join(format!("dine-mount-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hello.txt"), "from-the-host").unwrap();
    let private = dir.join("private.txt");
    std::fs::write(&private, "for-its-owner").unwrap();
    std::fs::set_permissions(&private, PermissionsExt::from_mode(0o600)).unwrap();
    let host = std::fs::canonicalize(&dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mount = PolicyChange::Mount {
        host: host.clone(),
        guest: "/mnt/data".into(),
        read_only: true,
    };
    assert_eq!(
        d.request(Request::UpdatePolicy {
            workspace: agent.workspace.clone(),
            change: mount
        })
        .await,
        Response::Ok
    );
    d.wait_restarted(&agent).await;

    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    assert!(
        t.run("cat /mnt/data/hello.txt")
            .await
            .contains("from-the-host")
    );
    assert!(
        t.run("cat /mnt/data/private.txt")
            .await
            .contains("for-its-owner"),
        "the agent reads what the folder's owner can"
    );
    assert!(
        t.run("touch /mnt/data/new 2>/dev/null || echo read-only")
            .await
            .contains("read-only")
    );
    assert!(!dir.join("new").exists());

    let state = d.home.join("data").to_string_lossy().into_owned();
    let bad = Request::UpdatePolicy {
        workspace: agent.workspace.clone(),
        change: PolicyChange::Mount {
            host: state,
            guest: "/mnt/x".into(),
            read_only: true,
        },
    };
    assert!(
        matches!(d.request(bad).await, Response::Error { .. }),
        "dine's own state can never be mounted"
    );
    std::fs::create_dir_all(dir.join("repo/.git")).unwrap();
    let repo = std::fs::canonicalize(dir.join("repo"))
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let rw_git = Request::UpdatePolicy {
        workspace: agent.workspace.clone(),
        change: PolicyChange::Mount {
            host: repo,
            guest: "/mnt/repo".into(),
            read_only: false,
        },
    };
    let refused = d.request(rw_git).await;
    assert!(
        matches!(&refused, Response::Error { message } if message.contains("git")),
        "a writable git repo would let the agent plant hooks: {refused:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A dined on a machine whose owner lets sandboxes write to host folders.
fn writable_mounts() -> Dine {
    Dine::start_with(vec![("DINE_WRITABLE_MOUNTS".into(), "1".into())], |_| {})
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn an_unmounted_folder_is_gone_after_the_restart_and_the_agent_resumes() {
    let d = Dine::start();
    let dir = std::env::temp_dir().join(format!("dine-unmount-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hello.txt"), "from-the-host").unwrap();
    let host = std::fs::canonicalize(&dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let change = |change| Request::UpdatePolicy {
        workspace: agent.workspace.clone(),
        change,
    };
    let mount = PolicyChange::Mount {
        host,
        guest: "/mnt/data".into(),
        read_only: true,
    };
    assert_eq!(d.request(change(mount)).await, Response::Ok);
    d.wait_restarted(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    assert!(
        t.run("cat /mnt/data/hello.txt")
            .await
            .contains("from-the-host")
    );
    t.type_str("touch /home/dine/kept-across-restart\r").await;
    drop(t);

    let unmount = PolicyChange::Unmount {
        guest: "/mnt/data".into(),
    };
    assert_eq!(d.request(change(unmount)).await, Response::Ok);
    d.wait_restarted(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    assert!(
        t.run("cat /mnt/data/hello.txt 2>/dev/null || echo gone")
            .await
            .contains("gone")
    );
    assert!(
        t.run("ls /home/dine/kept-across-restart")
            .await
            .contains("/home/dine/kept-across-restart"),
        "the disk survives"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn an_agent_changes_files_in_a_host_directory_mounted_without_ro() {
    let d = writable_mounts();
    let dir = std::env::temp_dir().join(format!("dine-mount-rw-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hello.txt"), "from-the-host\n").unwrap();
    // Only its owner may write here, as in most people's own folders.
    std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o755)).unwrap();
    let host = std::fs::canonicalize(&dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mount = Request::UpdatePolicy {
        workspace: agent.workspace.clone(),
        change: PolicyChange::Mount {
            host,
            guest: "/mnt/data".into(),
            read_only: false,
        },
    };
    assert_eq!(d.request(mount).await, Response::Ok);
    d.wait_restarted(&agent).await;

    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    let edit = t.run("echo from-the-agent >> /mnt/data/hello.txt").await;
    assert_eq!(
        std::fs::read_to_string(dir.join("hello.txt")).unwrap(),
        "from-the-host\nfrom-the-agent\n",
        "{edit}"
    );
    let create = t.run("echo made-there > /mnt/data/new.txt").await;
    assert_eq!(
        std::fs::read_to_string(dir.join("new.txt")).unwrap_or_default(),
        "made-there\n",
        "{create}"
    );
    assert_eq!(
        std::fs::metadata(dir.join("new.txt")).unwrap().uid(),
        std::fs::metadata(&dir).unwrap().uid(),
        "new files belong to the folder's owner on the host"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// An agent that turns a writable mount into a git repository (so a later
/// boot would otherwise refuse it) must not be able to brick its sandbox:
/// an unrelated policy change still applies, and the mount is degraded to
/// read-only rather than failing the boot.
#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn a_git_repo_made_in_a_writable_mount_is_degraded_not_bricked() {
    let d = writable_mounts();
    let dir = std::env::temp_dir().join(format!("dine-mount-degrade-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hello.txt"), "from-the-host\n").unwrap();
    std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o755)).unwrap();
    let host = std::fs::canonicalize(&dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    // Mount it writable: with no repository in it yet, this is allowed.
    assert_eq!(
        d.request(Request::UpdatePolicy {
            workspace: agent.workspace.clone(),
            change: PolicyChange::Mount {
                host: host.clone(),
                guest: "/mnt/data".into(),
                read_only: false,
            },
        })
        .await,
        Response::Ok
    );
    d.wait_restarted(&agent).await;

    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    let wrote = t
        .run("echo mine > /mnt/data/w.txt && cat /mnt/data/w.txt")
        .await;
    assert!(wrote.contains("mine"), "the mount starts writable: {wrote}");
    // The agent turns the mount into a git repository.
    t.run("mkdir -p /mnt/data/.git").await;
    assert!(dir.join(".git").is_dir(), "the repo appears on the host");
    drop(t);

    // An unrelated change must still apply: before the fix the boot-time
    // mount check bailed on the new repository and the sandbox went Failed,
    // so revoke, other changes and plain stop/start all broke.
    assert_eq!(
        d.request(Request::UpdatePolicy {
            workspace: agent.workspace.clone(),
            change: PolicyChange::NetDeny {
                host: "example.com".into(),
            },
        })
        .await,
        Response::Ok,
        "a policy change still works though the mount now holds a repository"
    );
    // wait_restarted asserts the sandbox came back Running, never Failed.
    d.wait_restarted(&agent).await;

    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    let ro = t
        .run("echo blocked > /mnt/data/after.txt 2>/dev/null || echo read-only")
        .await;
    assert!(
        ro.contains("read-only"),
        "the writable git mount was degraded to read-only: {ro}"
    );
    assert!(
        !dir.join("after.txt").exists(),
        "nothing written after the degrade reached the host"
    );
    assert!(
        t.run("cat /mnt/data/hello.txt")
            .await
            .contains("from-the-host"),
        "the mount is still there, and readable"
    );
    let _ = std::fs::remove_dir_all(dir);
}
