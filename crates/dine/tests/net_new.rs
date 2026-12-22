//! A new sandbox boots with its network already set, from `dine new`'s
//! flags or the starter's default (`dine net default`): no restart. A
//! stand-in `msb` (tests/fake-msb.sh) logs the flags each boot gets.

use crate::common;
use common::{Dine, SHELL};
use std::path::{Path, PathBuf};

struct World {
    d: Dine,
    msb: PathBuf,
}

impl World {
    fn start() -> World {
        World::start_with(&[])
    }

    /// As `start`, with dined given the extra variables `extra`.
    fn start_with(extra: &[(&str, &str)]) -> World {
        let msb = std::env::temp_dir().join(format!(
            "dine-net-msb-{}-{}",
            std::process::id(),
            common::unique()
        ));
        std::fs::create_dir_all(&msb).unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-msb.sh");
        let env = vec![
            ("DINE_BACKEND".into(), "msb".into()),
            ("DINE_MSB".into(), script.display().to_string()),
            ("DINE_GUEST".into(), script.display().to_string()),
            ("FAKE_MSB".into(), msb.display().to_string()),
            ("MSB_HOME".into(), msb.display().to_string()),
            // Small, so several fit on the test machine.
            ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
        ];
        let env = env
            .into_iter()
            .chain(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())))
            .collect();
        let d = Dine::start_with(env, offline_fleet);
        World { d, msb }
    }

    /// The flags of every `msb restore`, one line each.
    fn boots(&self) -> Vec<String> {
        std::fs::read_to_string(self.msb.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("restore "))
            .map(str::to_owned)
            .collect()
    }

    fn cli_ok(&self, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.d.cli(args).stdout).into_owned()
    }

    /// `dine args`, expected to fail; what it said.
    fn cli_err(&self, args: &[&str]) -> String {
        let o = std::process::Command::new(common::BIN)
            .args(args)
            .env("DINE_HOME", &self.d.home)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(!o.status.success(), "dine {args:?} succeeded");
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    /// Waits until msb has booted more than `before` VMs.
    async fn booted_again(&self, before: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while self.boots().len() <= before {
            assert!(std::time::Instant::now() < deadline, "never booted again");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Starts a shell agent with `flags` and returns its first boot's flags.
    async fn boot_with(&self, flags: &[&str]) -> String {
        let before = self.boots().len();
        let mut args = vec!["--agent", SHELL];
        args.extend(flags);
        let id = self.d.new_agent(&args);
        self.d.wait_started(&id).await;
        let boots = self.boots();
        assert_eq!(boots.len(), before + 1, "one boot, no restart: {boots:?}");
        boots.last().unwrap().clone()
    }
}

fn offline_fleet(home: &Path) {
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let key = crate::common::machine_key(home);
    let fleet = dine::fleet::Fleet::genesis(&key, "test", "https://relay.example.invalid./", 1);
    std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
}

#[tokio::test]
async fn the_network_is_set_when_the_sandbox_is_created() {
    let w = World::start();
    let boot = w
        .boot_with(&["--net", "only", "--allow", "example.com"])
        .await;
    assert!(boot.contains("--net-default deny"), "{boot}");
    assert!(boot.contains("--net-rule allow@example.com"), "{boot}");
    assert!(
        !boot.contains("allow@public"),
        "only the listed host: {boot}"
    );
}

#[tokio::test]
async fn the_starters_default_network_applies_unless_flags_choose_another() {
    let w = World::start();
    w.cli_ok(&["net", "default", "--net", "none"]);
    assert_eq!(
        w.cli_ok(&["net", "default"]).trim(),
        "no network: only the hosts of the agent's credentials"
    );

    let boot = w.boot_with(&[]).await;
    assert!(boot.contains("--net-default deny"), "{boot}");
    assert!(
        !boot.contains("allow@public"),
        "the default is no network: {boot}"
    );

    let boot = w.boot_with(&["--net", "open"]).await;
    assert!(
        boot.contains("allow@public"),
        "flags win over the default: {boot}"
    );

    w.cli_ok(&["net", "default", "--reset"]);
    let boot = w.boot_with(&[]).await;
    assert!(
        boot.contains("allow@public"),
        "back to the public internet: {boot}"
    );
}

#[tokio::test]
async fn a_bad_host_is_refused_before_anything_boots() {
    let w = World::start();
    let said = w.cli_err(&[
        "new",
        "--agent",
        SHELL,
        "--no-attach",
        "--net",
        "only",
        "--allow",
        "a,b.example.com",
    ]);
    assert!(said.contains("is not a host"), "{said}");
    let said = w.cli_err(&["net", "default", "--allow", "exa mple.com"]);
    assert!(said.contains("is not a host"), "{said}");
    assert!(w.boots().is_empty());
}

// ISO-1 through real dined: no path that sets a network opens a sandbox to
// cloud metadata, the host's loopback, shared address space or a whole
// private network, so nothing boots.
#[tokio::test]
async fn no_path_opens_a_sandbox_to_metadata_loopback_or_a_whole_network() {
    let w = World::start();
    for target in [
        "169.254.169.254",
        "100.64.0.0/10",
        "127.0.0.1",
        "192.168.0.0/16",
    ] {
        let said = w.cli_err(&[
            "new",
            "--agent",
            SHELL,
            "--no-attach",
            "--net",
            "only",
            "--allow",
            target,
        ]);
        assert!(said.contains("cannot be opened to"), "{target}: {said}");
        let said = w.cli_err(&["net", "default", "--allow", target]);
        assert!(said.contains("cannot be opened to"), "{target}: {said}");
    }
    assert!(w.boots().is_empty());
    let id = w.d.new_agent(&["--agent", SHELL]);
    w.d.wait_started(&id).await;
    let ws = id.workspace.to_string();
    let said = w.cli_err(&["net", "allow", &ws, "169.254.169.254"]);
    assert!(said.contains("cannot be opened to"), "{said}");
}

// ISO-2 through real dined: an open-internet sandbox is denied the
// machine's own addresses before msb's "public" lets it out.
#[tokio::test]
async fn an_open_sandbox_is_denied_the_machines_own_addresses() {
    let w = World::start();
    let boot = w.boot_with(&["--net", "open"]).await;
    let own = dine::addrs::own();
    assert!(!own.is_empty(), "this machine has an address");
    let public = boot.find("allow@public").expect("open internet");
    for c in own {
        let deny = format!("--net-rule deny@{} ", c.rule());
        let at = boot
            .find(&deny)
            .unwrap_or_else(|| panic!("{deny}missing: {boot}"));
        assert!(at < public, "{boot}");
    }
    assert!(boot.contains("--net-rule deny@host "), "{boot}");
    assert!(boot.contains("--net-rule deny@168.63.129.16 "), "{boot}");
}

// ISO-8 and ISO-7 through real dined: the owner's credential folders are
// never mounted, and a writable mount, which lets the agent leave files the
// owner's own tools act on (a `.git` whose config runs commands the next
// time git runs there), is refused unless dined was started with
// DINE_WRITABLE_MOUNTS=1.
#[tokio::test]
async fn mounts_refuse_credential_folders_and_writable_by_default() {
    let w = World::start();
    let id = w.d.new_agent(&["--agent", SHELL]);
    w.d.wait_started(&id).await;
    let ws = id.workspace.to_string();
    let home = std::path::PathBuf::from(std::env::var("HOME").unwrap());
    let ssh = home.join(".ssh");
    if ssh.is_dir() {
        let said = w.cli_err(&["mount", &ws, ssh.to_str().unwrap(), "/mnt/ssh", "--ro"]);
        assert!(said.contains("never mounted"), "{said}");
    }
    let notes = std::env::temp_dir().join(format!("dine-notes-{}", common::unique()));
    std::fs::create_dir_all(&notes).unwrap();
    let notes = std::fs::canonicalize(&notes).unwrap();
    let said = w.cli_err(&["mount", &ws, notes.to_str().unwrap(), "/mnt/notes"]);
    assert!(said.contains("DINE_WRITABLE_MOUNTS"), "{said}");
    w.cli_ok(&["mount", &ws, notes.to_str().unwrap(), "/mnt/notes", "--ro"]);
}

// A writable mount an agent turns into a git repository is read-only from
// the next boot on, whichever way the sandbox boots. A plain stop and start
// is one: msb boots a stopped VM with the mounts it was made with, so the
// VM must be made again for the mount to change, and the saved policy says
// read-only so no later boot makes it writable again unasked.
#[tokio::test]
async fn a_writable_mount_turned_into_a_repo_is_read_only_after_a_stop_and_start() {
    let w = World::start_with(&[("DINE_WRITABLE_MOUNTS", "1")]);
    let id = w.d.new_agent(&["--agent", SHELL]);
    w.d.wait_started(&id).await;
    let ws = id.workspace.to_string();
    let notes = std::env::temp_dir().join(format!("dine-notes-{}", common::unique()));
    std::fs::create_dir_all(&notes).unwrap();
    let notes = std::fs::canonicalize(&notes).unwrap();
    let host = notes.to_str().unwrap();
    let before = w.boots().len();
    w.cli_ok(&["mount", &ws, host, "/mnt/notes"]);
    w.booted_again(before).await;
    w.d.wait_started(&id).await;
    let writable = format!("-v {host}:/mnt/notes:uid=1001,gid=1001 ");
    let boot = w.boots().last().cloned().unwrap_or_default();
    assert!(boot.contains(&writable), "{boot}");

    // The agent makes a repository there, and the sandbox stops and starts.
    std::fs::create_dir(notes.join(".git")).unwrap();
    let before = w.boots().len();
    w.cli_ok(&["stop", &ws]);
    w.cli_ok(&["start", &ws]);
    w.d.wait_started(&id).await;

    let boots = w.boots();
    assert!(boots.len() > before, "the VM was made again: {boots:?}");
    let read_only = format!("-v {host}:/mnt/notes:ro,uid=1001,gid=1001 ");
    let boot = boots.last().unwrap();
    assert!(boot.contains(&read_only), "{boot}");
    let (info, _) = w.d.agent(&id).await;
    assert!(
        info.policy
            .mounts
            .iter()
            .any(|m| m.guest == "/mnt/notes" && m.read_only),
        "{:?}",
        info.policy.mounts
    );
    let _ = std::fs::remove_dir_all(&notes);
}

// Two mounts of one folder, or of a folder and one inside it, where either
// is writable: the read-only one would be writable through the other, and
// the agent could delete or replace the inner folder through the outer one
// so that no boot could mount it again. Read-only ones may overlap.
#[tokio::test]
async fn a_writable_mount_never_overlaps_another_mount() {
    let w = World::start_with(&[("DINE_WRITABLE_MOUNTS", "1")]);
    let id = w.d.new_agent(&["--agent", SHELL]);
    w.d.wait_started(&id).await;
    let ws = id.workspace.to_string();
    let outer = std::env::temp_dir().join(format!("dine-outer-{}", common::unique()));
    std::fs::create_dir_all(outer.join("inner")).unwrap();
    let outer = std::fs::canonicalize(&outer).unwrap();
    let inner = outer.join("inner");
    let (outer_s, inner_s) = (outer.to_str().unwrap(), inner.to_str().unwrap());

    w.cli_ok(&["mount", &ws, outer_s, "/mnt/outer", "--ro"]);
    w.cli_ok(&["mount", &ws, inner_s, "/mnt/inner-ro", "--ro"]);
    let said = w.cli_err(&["mount", &ws, inner_s, "/mnt/inner"]);
    assert!(said.contains("overlaps"), "{said}");
    w.cli_ok(&["unmount", &ws, "/mnt/inner-ro"]);
    w.cli_ok(&["mount", &ws, outer_s, "/mnt/outer"]);
    let said = w.cli_err(&["mount", &ws, inner_s, "/mnt/inner", "--ro"]);
    assert!(said.contains("overlaps"), "{said}");
    let said = w.cli_err(&["mount", &ws, outer_s, "/mnt/again", "--ro"]);
    assert!(said.contains("overlaps"), "{said}");
    // Changing the one mount in place is no overlap with itself.
    w.cli_ok(&["mount", &ws, outer_s, "/mnt/outer", "--ro"]);
    let _ = std::fs::remove_dir_all(&outer);
}
