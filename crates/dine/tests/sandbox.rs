//! The msb runner against stand-in programs that misbehave.

use dine::sandbox::{As, Modify, MsbCli};
use dine_proto::Resize;
use std::time::{Duration, Instant};

/// A stand-in msb running `script`, which reports the sandboxes these
/// tests use as running when asked (`msb ls`), as dined asks before it
/// runs a command in one.
fn fake_msb(name: &str, script: &str) -> std::path::PathBuf {
    let running = ["x", "dine-abcd1234", "dine-base-builder"]
        .map(|n| format!("{{\"name\":\"{n}\",\"status\":\"running\"}}"))
        .join(",");
    let script =
        &format!("if [ \"$1\" = ls ]; then printf '%s' '[{running}]'; exit 0; fi\n{script}");
    fake_msb_raw(name, script)
}

/// A stand-in msb running only `script`.
fn fake_msb_raw(name: &str, script: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("dine-fake-msb-{name}-{}", std::process::id()));
    // Written by a child process: a file this process holds open for writing
    // leaks into children other tests fork meanwhile, and exec then fails
    // with "Text file busy".
    let ok = std::process::Command::new("sh")
        .args([
            "-c",
            "printf '#!/bin/sh\\n%s\\n' \"$1\" > \"$2\" && chmod 755 \"$2\"",
        ])
        .args(["sh", script])
        .arg(&p)
        .status()
        .unwrap()
        .success();
    assert!(ok, "writing {}", p.display());
    p
}

#[tokio::test]
async fn endless_output_fails_fast_instead_of_filling_memory() {
    let t = Instant::now();
    let err = MsbCli::with_bin(fake_msb_raw("flood", "exec yes"))
        .state("x")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("more than"), "{err}");
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_hanging_command_times_out() {
    let fake = fake_msb("hang", "sleep 30");
    let t = Instant::now();
    let err = MsbCli::with_bin(&fake)
        .exec_limited("x", As::Agent, &["true"], Some(Duration::from_millis(300)))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timed out"), "{err}");
    assert!(t.elapsed() < Duration::from_secs(3));
    let _ = std::fs::remove_file(fake);
}

#[tokio::test]
async fn secrets_reach_msb_only_through_its_environment() {
    let fake = fake_msb("env", r#"printf '%s|%s' "$GH_TOKEN" "$*""#);
    let msb = MsbCli::with_bin(&fake)
        .with_secrets(vec![("GH_TOKEN".into(), "real-value".into())], Vec::new());
    let out = msb
        .exec("dine-abcd1234", As::Agent, &["env"])
        .await
        .unwrap();
    let (env, args) = out.split_once('|').unwrap();
    assert_eq!(env, "real-value");
    assert!(
        !args.contains("real-value"),
        "the value must not appear in msb's arguments: {args}"
    );
    let _ = std::fs::remove_file(fake);
}

#[tokio::test]
async fn a_resize_passes_only_what_changes_and_the_boot_maxima() {
    let log = std::env::temp_dir().join(format!("dine-fake-msb-modify-{}.log", std::process::id()));
    let fake = fake_msb(
        "modify",
        &format!(
            "echo \"$*\" > {}\necho '{{\"applied\": true, \"conflicts\": [], \"changes\": []}}'",
            log.display()
        ),
    );
    let secrets = ["--secret".to_string(), "GH_TOKEN@github.com".to_string()];
    let m = Modify {
        resize: Resize {
            cpus: Some(4),
            memory_mib: Some(2048),
            disk_mib: None,
        },
        boot_max: Some((12, 16384)),
        secrets: &secrets,
        restart: Some(2048),
    };
    MsbCli::with_bin(&fake).modify("dine-x", &m).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().trim(),
        "modify dine-x --format json -c 4 -m 2048M --max-cpus 12 --max-memory 16384M --secret GH_TOKEN@github.com --restart"
    );
    let disk = Modify {
        resize: Resize {
            disk_mib: Some(8192),
            ..Resize::default()
        },
        ..Modify::default()
    };
    MsbCli::with_bin(&fake)
        .modify("dine-x", &disk)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().trim(),
        "modify dine-x --format json --root-disk 8192M"
    );
}

#[tokio::test]
async fn a_resize_msb_did_not_apply_is_an_error_that_says_why() {
    // msb exits 0 and applies nothing when a change needs a restart it was
    // not allowed to do; with a conflict it exits 1.
    let skipped = fake_msb(
        "modify-skipped",
        r#"echo '{"applied": false, "conflicts": [], "changes": [{"field": "cpus", "disposition": "requires restart", "reason": "cpus 20 exceeds the active max capacity 12"}]}'"#,
    );
    let err = MsbCli::with_bin(&skipped)
        .modify("dine-x", &Modify::default())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exceeds the active max"), "{err}");
    let conflict = fake_msb(
        "modify-conflict",
        r#"echo '{"applied": false, "conflicts": [{"field": "root_disk_size", "message": "shrink is not supported"}], "changes": []}'; exit 1"#,
    );
    let err = MsbCli::with_bin(&conflict)
        .modify("dine-x", &Modify::default())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("shrink is not supported"), "{err}");
}

#[tokio::test]
async fn boot_maxima_come_from_the_running_vm() {
    let running = fake_msb(
        "inspect-running",
        r#"echo '{"status": "Running", "active_config": {"resources": {"cpus": 2, "max_cpus": 12, "memory_mib": 1024, "max_memory_mib": 16384}}, "config": {"resources": {"cpus": 2, "max_cpus": 2, "memory_mib": 1024, "max_memory_mib": 1024}}}'"#,
    );
    assert_eq!(
        MsbCli::with_bin(&running).boot_max("dine-x").await.unwrap(),
        Some((12, 16384))
    );
    let stopped = fake_msb(
        "inspect-stopped",
        r#"echo '{"status": "Stopped", "active_config": null, "config": {"resources": {"cpus": 2, "max_cpus": 2, "memory_mib": 1024, "max_memory_mib": 1024}}}'"#,
    );
    assert_eq!(
        MsbCli::with_bin(&stopped).boot_max("dine-x").await.unwrap(),
        None
    );
}

#[tokio::test]
async fn the_base_builder_gets_a_disk_that_holds_the_base() {
    let log = std::env::temp_dir().join(format!("dine-fake-msb-base-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&log);
    // No base yet: `snapshot inspect` fails; everything else succeeds.
    let fake = fake_msb(
        "base",
        &format!(
            r#"echo "$*" >> {log}; [ "$1 $2" = "snapshot inspect" ] && exit 1; exit 0"#,
            log = log.display()
        ),
    );
    let backend = dine::sandbox::Backend::Msb(MsbCli::with_bin(&fake));
    dine::base::ensure(&backend, |_| {}).await.unwrap();
    let calls = std::fs::read_to_string(&log).unwrap();
    let create = calls
        .lines()
        .find(|l| l.starts_with("create "))
        .unwrap_or_else(|| panic!("no builder made: {calls}"));
    assert!(
        create.contains(&format!("--root-disk {}M", dine::base::DISK_MIB)),
        "{create}"
    );
    assert!(calls.contains("snapshot create"), "{calls}");
    let _ = std::fs::remove_file(fake);
}
