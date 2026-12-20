//! A working agent's model calls keep their credential across dined
//! restarts on a worker whose control plane does not answer for a while.
//! The agent holds a placeholder; msb's proxy swaps in the value it holds
//! for the VM (the stand-in keeps it in `vms/<name>/values`) on the way to
//! the model API, here a local server that answers 401 to anything but the
//! real token. dined is restarted again and again, SIGTERM and SIGKILL,
//! while the control plane is down, then frozen, then answering; a call
//! goes out every 20 ms throughout.

use crate::common;
use common::fake::{PROMPT, WIDGET};
use common::fleet::{Fleet, fleet_env};
use dine_proto::{AgentId, SandboxState};
use rustix::process::{Pid, Signal, kill_process};
use sha2::Digest;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The variable Claude Code reads its token from.
const TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// What the model API received in each call: the bearer token, and
/// whether it was the real one.
type Received = Arc<Mutex<Vec<(String, bool)>>>;

/// A stand-in for api.anthropic.com: 200 for the real token, else 401
/// "Invalid bearer token", as the real API answers.
async fn model_api(real: String) -> (u16, Received) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let got: Received = Arc::default();
    let seen = got.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let (real, seen) = (real.clone(), seen.clone());
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&head).to_string();
                // Only the agent's calls; any other connection is not one.
                if !head.starts_with("POST /v1/messages ") {
                    return;
                }
                let token = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("authorization")
                            .then(|| v.trim().trim_start_matches("Bearer ").to_owned())
                    })
                    .unwrap_or_default();
                let ok = token == real;
                seen.lock().unwrap().push((token, ok));
                let (status, body) = match ok {
                    true => ("200 OK", r#"{"type":"message"}"#),
                    false => (
                        "401 Unauthorized",
                        r#"{"type":"error","error":{"type":"authentication_error","message":"Invalid bearer token"}}"#,
                    ),
                };
                let r = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(r.as_bytes()).await;
            });
        }
    });
    (port, got)
}

/// The tab-separated lines of VM file `name` whose first field is `kind`.
fn lines(vm: &Path, name: &str, kind: &str) -> Vec<Vec<String>> {
    std::fs::read_to_string(vm.join(name))
        .unwrap_or_default()
        .lines()
        .map(|l| l.split('\t').map(str::to_owned).collect::<Vec<_>>())
        .filter(|f| f.first().is_some_and(|k| k == kind))
        .collect()
}

/// What msb's proxy sends in place of the agent's placeholder: the value
/// the running VM holds for that secret, else the placeholder as it is.
fn swapped(vm: &Path) -> Result<String, String> {
    if std::fs::read_to_string(vm.join("status"))
        .unwrap_or_default()
        .trim()
        != "running"
    {
        return Err("the VM is not running".into());
    }
    let placeholder = lines(vm, "active", "E")
        .into_iter()
        .find(|f| f[1] == TOKEN_ENV)
        .map(|f| f[2].clone())
        .ok_or("the VM has no placeholder for the token")?;
    let name = placeholder.trim_start_matches("$MSB_").to_owned();
    let values = std::fs::read_to_string(vm.join("values")).unwrap_or_default();
    Ok(values
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(n, v)| *n == name && !v.is_empty())
        .map_or(placeholder, |(_, v)| v.to_owned()))
}

/// One model call from the agent, through the swap.
async fn model_call(vm: &Path, api: u16) -> Result<(), String> {
    let token = swapped(vm)?;
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", api))
        .await
        .map_err(|e| e.to_string())?;
    let req = format!(
        "POST /v1/messages HTTP/1.1\r\nhost: api.anthropic.com\r\nauthorization: Bearer {token}\r\ncontent-length: 0\r\n\r\n"
    );
    s.write_all(req.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let mut out = String::new();
    s.read_to_string(&mut out)
        .await
        .map_err(|e| e.to_string())?;
    match out.split_whitespace().nth(1) {
        Some("200") => Ok(()),
        _ => Err(out.lines().last().unwrap_or_default().to_owned()),
    }
}

fn hash(v: &str) -> String {
    data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(v.as_bytes()))[..16].to_owned()
}

fn events(msb: &Path) -> Vec<String> {
    std::fs::read_to_string(msb.join("events"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Everything after the agent was up that boots, stops or relaunches
/// it, or gives msb a secret value.
fn disturbances(msb: &Path, id: &AgentId, from: usize) -> Vec<String> {
    let vm = id.workspace.sandbox_name();
    let agent = id.to_string();
    events(msb)
        .into_iter()
        .skip(from)
        .filter(|e| {
            let mut w = e.split_whitespace();
            match (w.next(), w.next()) {
                (Some("launch" | "end" | "reap" | "kill"), Some(who)) => who == agent,
                (Some("start" | "restore"), Some(who)) => who == vm,
                (Some("modify"), Some(who)) => who == vm,
                (Some("secret-value"), _) => true,
                _ => false,
            }
        })
        .collect()
}

async fn wait_running(f: &Fleet, id: &AgentId) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let (w, _) = f.worker.d.agent(id).await;
        assert_ne!(
            w.state,
            SandboxState::Failed,
            "{:?}\n{}",
            w.detail,
            f.worker.d.log()
        );
        if w.state == SandboxState::Running {
            return;
        }
        assert!(Instant::now() < deadline, "{w:?}\n{}", f.worker.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn restart(f: &mut Fleet, n: usize) {
    match n % 2 {
        0 => {
            f.worker.d.restart();
        }
        _ => f.worker.d.crash_and_restart(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_calls_keep_the_real_token_across_restarts_while_the_control_plane_is_away() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let nanos = std::time::SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap()
        .as_nanos();
    let token = format!("sk-ant-oat01-test-{}-{nanos}", std::process::id());
    let env = vec![("DINE_WATCHDOG_MS".into(), "150".into())];
    let mut f = fleet_env(env, |_| {}, |_| {});
    let add = f.worker.d.run(
        &["cred", "add", "claude", "--preset", "claude"],
        &format!("{token}\n"),
    );
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let id = common::device::new_on_worker(
        &f,
        &[WIDGET, PROMPT, "--agent", "claude", "--cred", "claude"],
    )
    .await;
    wait_running(&f, &id).await;
    let vm = f.worker.msb.join("vms").join(id.workspace.sandbox_name());
    let session = |ext: &str| vm.join(format!("fs/run/sessions/{id}{ext}"));
    std::fs::write(session(".status"), "working").unwrap();
    let pid = std::fs::read_to_string(session(".pid")).unwrap();
    let (api, received) = model_api(token.clone()).await;
    model_call(&vm, api)
        .await
        .unwrap_or_else(|e| panic!("the first call failed: {e}\n{}", f.worker.d.log()));
    let up = events(&f.worker.msb).len();

    let stop = Arc::new(AtomicBool::new(false));
    let calls = tokio::spawn({
        let (vm, stop) = (vm.clone(), stop.clone());
        async move {
            let (mut ok, mut failed) = (0, Vec::new());
            while !stop.load(Ordering::SeqCst) {
                match model_call(&vm, api).await {
                    Ok(()) => ok += 1,
                    Err(e) => failed.push(e),
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            (ok, failed)
        }
    });

    // The control plane gone, then frozen (it holds connections and never
    // answers), then back: the worker's dined restarts throughout.
    f.cp.d.crash();
    let mut n = 0;
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(400)).await;
        tokio::task::block_in_place(|| restart(&mut f, n));
        n += 1;
    }
    f.cp.d.come_back();
    f.write_peers();
    let cp = Pid::from_raw(f.cp.d.pid() as i32).unwrap();
    kill_process(cp, Signal::STOP).unwrap();
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(400)).await;
        tokio::task::block_in_place(|| restart(&mut f, n));
        f.write_peers();
        n += 1;
    }
    kill_process(cp, Signal::CONT).unwrap();
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        tokio::task::block_in_place(|| restart(&mut f, n));
        f.write_peers();
        n += 1;
    }
    // Long enough for the credentials to load and the watchdog to check
    // the VM's secret rules several times.
    tokio::time::sleep(Duration::from_secs(8)).await;
    stop.store(true, Ordering::SeqCst);
    let (ok, failed) = calls.await.unwrap();

    let log = f.worker.d.log();
    let wrong: Vec<String> = received
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, ok)| !ok)
        .map(|(t, _)| {
            if t.starts_with("$MSB_") {
                t.clone()
            } else {
                format!("a wrong value {}", hash(t))
            }
        })
        .collect();
    assert!(
        failed.is_empty() && wrong.is_empty(),
        "{} of {} model calls failed: {failed:?}; the API got {wrong:?}\n{log}",
        failed.len(),
        ok + failed.len(),
    );
    assert!(ok > 100, "only {ok} calls");
    assert_eq!(
        disturbances(&f.worker.msb, &id, up),
        Vec::<String>::new(),
        "the VM was restarted or its secrets changed\n{log}"
    );
    let (w, a) = f.worker.d.agent(&id).await;
    assert_eq!(w.state, SandboxState::Running, "{:?}\n{log}", w.detail);
    assert_eq!(a.status, dine_proto::AgentStatus::Working, "{log}");
    assert_eq!(
        std::fs::read_to_string(session(".pid")).unwrap(),
        pid,
        "the agent's program was replaced"
    );
}
