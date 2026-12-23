//! Real gVisor sandboxes whose network is dine-net (`DINE_GVISOR_CREDS=1`,
//! docs/design/credential-proxy.md), made by dined's own gVisor backend.
//! Run by `scripts/e2e-gvisor-net.sh`, which gives them root or a user
//! namespace, runsc, dine-net and a root filesystem for the base
//! (`E2E_LOWER`).

use dine::sandbox::{As, Backend};
use std::path::{Path, PathBuf};

/// Every file under `dir` (not following links) whose bytes hold `needle`.
fn files_holding(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(p),
                Ok(t) if t.is_file() => {
                    if let Ok(b) = std::fs::read(&p)
                        && b.windows(needle.len()).any(|w| w == needle)
                    {
                        hits.push(p);
                    }
                }
                _ => {}
            }
        }
    }
    hits
}

/// Dumps, inside the sandbox, every process's variables, command line and
/// readable memory to `/var/tmp/dine-scan/`, which the test then reads
/// from the sandbox's disk, outside.
const DUMP: &str = r#"
import os
out = "/var/tmp/dine-scan"
os.makedirs(out, exist_ok=True)
for pid in [p for p in os.listdir("/proc") if p.isdigit()]:
    for f in ("environ", "cmdline"):
        try: open(f"{out}/{pid}.{f}", "wb").write(open(f"/proc/{pid}/{f}", "rb").read())
        except OSError: pass
    try:
        maps = open(f"/proc/{pid}/maps").read().splitlines()
        mem = open(f"/proc/{pid}/mem", "rb", 0)
        with open(f"{out}/{pid}.mem", "wb") as o:
            for line in maps:
                a, b = (int(x, 16) for x in line.split()[0].split("-"))
                if "r" not in line.split()[1]: continue
                try:
                    mem.seek(a); o.write(mem.read(b - a))
                except (OSError, ValueError, OverflowError): pass
    except OSError: pass
print("dumped")
"#;

/// The store (`DINE_GVISOR_DIR`), with a base of `E2E_LOWER` as its one
/// layer, as `ensure_base` would leave it.
fn store_with_base() -> PathBuf {
    let lower = std::env::var("E2E_LOWER").expect("E2E_LOWER");
    let store = PathBuf::from(std::env::var("DINE_GVISOR_DIR").expect("DINE_GVISOR_DIR"));
    let base = store.join("base").join(dine::base::BASE.replace(':', "-"));
    std::fs::create_dir_all(base.join("layers")).unwrap();
    std::fs::create_dir_all(base.join("build")).unwrap();
    let _ = std::fs::remove_file(base.join("layers/0"));
    std::os::unix::fs::symlink(&lower, base.join("layers/0")).unwrap();
    std::fs::write(base.join("ready"), "e2e").unwrap();
    store
}

/// Granted a GitHub token (`E2E_GH_TOKEN`), `gh api user` works inside, and
/// the token is nowhere the sandbox can read. Needs the internet.
#[tokio::test]
#[ignore = "needs runsc, dine-net, root and the internet: run scripts/e2e-gvisor-net.sh"]
async fn a_gvisor_sandbox_uses_its_github_token_without_holding_it() {
    let token = std::env::var("E2E_GH_TOKEN").expect("E2E_GH_TOKEN");
    let store = store_with_base();
    let gv = dine::gvisor::Gvisor::from_env();
    assert!(gv.creds(), "DINE_GVISOR_CREDS=1");
    // `GITHUB_TOKEN`, which gh also reads: where this test runs inside a
    // dine sandbox, the token it is handed is that sandbox's placeholder
    // for GH_TOKEN, the same string dine-net's would be for GH_TOKEN.
    let github = dine::vault::Credential {
        name: "github".into(),
        env: "GITHUB_TOKEN".into(),
        hosts: vec!["github.com".into(), "api.github.com".into()],
        headers: vec!["Authorization".into()],
        value: token.clone(),
        ..Default::default()
    };
    let policy = dine::policy::apply(
        &Default::default(),
        &dine_proto::PolicyChange::Grant {
            credential: "github".into(),
        },
    )
    .unwrap();
    let ca = dine::gvisor_net::Ca::make().unwrap();
    let plan =
        dine::gvisor_net::NetPlan::new(dine::policy::net_secrets(&policy, &[github]).unwrap(), &ca);
    let backend = Backend::Gvisor(gv).with_net(std::sync::Arc::new(plan));
    let name = "dine-gvnete2e";
    let _ = backend.remove(name).await;
    backend
        .create_from_base(name, None, &policy, Vec::new(), &[], None)
        .await
        .unwrap();
    let result = async {
        backend
            .exec_input(name, As::Root, &dine::gvisor_net::TRUST_CA, ca.cert_pem.as_bytes())
            .await?;
        // The sandbox sees the placeholder.
        let seen = backend
            .exec(name, As::Agent, &["sh", "-c", "printf %s \"$GITHUB_TOKEN\""])
            .await?;
        anyhow::ensure!(
            seen.starts_with("$MSB_DINE_SECRET_") && seen != token,
            "GITHUB_TOKEN is {seen:?}"
        );
        // And GitHub takes it: dine-net put the token in on the way.
        let login = backend
            .exec(name, As::Agent, &["gh", "api", "user", "--jq", ".login"])
            .await?;
        println!("gh api user inside the sandbox: {}", login.trim());
        anyhow::ensure!(!login.trim().is_empty(), "no login");
        // The same placeholder to another host is not swapped.
        let echo = backend
            .exec(
                name,
                As::Agent,
                &["sh", "-c", "curl -sS --max-time 20 -H \"Authorization: Bearer $GITHUB_TOKEN\" https://postman-echo.com/headers"],
            )
            .await?;
        anyhow::ensure!(echo.contains("$MSB_DINE_SECRET_"), "postman-echo saw {echo}");
        // Private addresses and cloud metadata are refused.
        for a in ["169.254.169.254", "10.0.0.1", "192.168.1.1"] {
            let code = backend
                .exec(
                    name,
                    As::Agent,
                    &["sh", "-c", &format!("curl -s --max-time 6 -o /dev/null -w '%{{http_code}}' http://{a}/ || true")],
                )
                .await?;
            anyhow::ensure!(code == "403" || code == "000", "{a} answered {code}");
        }
        // Everything the sandbox can read: its disk (the dump of every
        // process's variables, command line and memory lands there too).
        backend
            .exec(name, As::Root, &["python3", "-I", "-c", DUMP])
            .await?;
        let disk = store.join("sandboxes").join(name).join("rootfs");
        let hits = files_holding(&disk.join("var/tmp/dine-scan"), token.as_bytes());
        let who: Vec<String> = hits
            .iter()
            .map(|h| {
                let env = std::fs::read(h.with_extension("environ")).unwrap_or_default();
                let names: Vec<String> = env
                    .split(|b| *b == 0)
                    .filter_map(|v| v.split(|b| *b == b'=').next())
                    .map(|n| String::from_utf8_lossy(n).into_owned())
                    .collect();
                eprintln!("{}: variables {names:?}", h.display());
                let cmd = h.with_extension("cmdline");
                let c = std::fs::read(&cmd).unwrap_or_default();
                format!("{}: {}", h.display(), String::from_utf8_lossy(&c).replace('\0', " "))
            })
            .collect();
        anyhow::ensure!(hits.is_empty(), "the token is inside: {who:#?}");
        let upper = store.join("sandboxes").join(name).join("upper");
        let hits = files_holding(&upper, token.as_bytes());
        anyhow::ensure!(hits.is_empty(), "the token is on the sandbox's disk: {hits:?}");
        let key: String = ca.key_pem.lines().filter(|l| !l.starts_with("-----")).collect();
        let hits = files_holding(&upper, key.as_bytes());
        anyhow::ensure!(hits.is_empty(), "the CA key is on the sandbox's disk: {hits:?}");
        let dumps = std::fs::read_dir(disk.join("var/tmp/dine-scan"))?.count();
        println!("searched {dumps} dumps and the sandbox's disk: no token, no CA key");
        Ok(())
    }
    .await;
    let _ = backend.remove(name).await;
    result.unwrap();
}

/// The way out is dine-net's, behind the host's firewall: a public server
/// answers (`E2E_PUBLIC`), but no address of the host itself does
/// (`E2E_HOST_ADDRS`, where a server listens on `E2E_HOST_PORT`), nor a
/// private or metadata address. Needs no internet: the script makes a
/// stand-in host and server in network namespaces of their own.
#[tokio::test]
#[ignore = "needs runsc, dine-net and a stand-in host: run scripts/e2e-gvisor-net.sh"]
async fn a_gvisor_sandbox_reaches_the_public_but_never_the_host() {
    let public = std::env::var("E2E_PUBLIC").expect("E2E_PUBLIC");
    let host_addrs = std::env::var("E2E_HOST_ADDRS").expect("E2E_HOST_ADDRS");
    let host_port = std::env::var("E2E_HOST_PORT").expect("E2E_HOST_PORT");
    store_with_base();
    let gv = dine::gvisor::Gvisor::from_env();
    assert!(gv.creds(), "DINE_GVISOR_CREDS=1");
    let plan = dine::gvisor_net::NetPlan::new(
        dine::policy::net_secrets(&Default::default(), &[]).unwrap(),
        &dine::gvisor_net::Ca::make().unwrap(),
    );
    let backend = Backend::Gvisor(gv).with_net(std::sync::Arc::new(plan));
    let name = "dine-gvnetoff";
    let _ = backend.remove(name).await;
    backend
        .create_from_base(name, None, &Default::default(), Vec::new(), &[], None)
        .await
        .unwrap();
    let mut seen = Vec::new();
    let mut urls = vec![(format!("http://{public}/"), true)];
    urls.extend(
        host_addrs
            .split(',')
            .map(|a| (format!("http://{a}:{host_port}/"), false)),
    );
    for a in ["169.254.169.254", "10.0.0.1", "192.168.1.1", "172.16.0.1"] {
        urls.push((format!("http://{a}/"), false));
    }
    for (url, answers) in urls {
        let got = backend
            .exec(
                name,
                As::Agent,
                &[
                    "sh",
                    "-c",
                    &format!("curl -s --max-time 8 -o /dev/null -w '%{{http_code}}' {url} || true"),
                ],
            )
            .await
            .unwrap_or_default();
        println!("{url}: {got}");
        if (got == "200") != answers {
            seen.push(format!("{url} answered {got}"));
        }
    }
    let _ = backend.remove(name).await;
    assert!(seen.is_empty(), "{seen:#?}");
}
