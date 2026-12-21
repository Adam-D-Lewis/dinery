//! The gVisor backend end to end. These run as root on a Linux machine
//! without KVM, where dined uses runsc: `scripts/e2e-gvisor.sh` boots such a
//! machine (a microsandbox VM) and runs them there next to the shared e2e
//! tests. They are not part of `scripts/e2e.sh`.

use crate::common;
use common::{Dine, SHELL};
use dine_proto::{PolicyChange, Request, Response};
use std::net::{Ipv4Addr, UdpSocket};
use std::process::Command;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Every IPv4 address of this machine, as `(link, address)`.
fn host_addrs() -> Vec<(String, Ipv4Addr)> {
    let out = Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            let ip = w.get(3)?.split('/').next()?.parse().ok()?;
            Some((w.get(1)?.to_string(), ip))
        })
        .collect()
}

/// A DNS query for example.com, as bytes.
const QUERY: &str = "123401000001000000000000076578616d706c6503636f6d0000010001";

fn private_resolver() -> Option<Ipv4Addr> {
    std::fs::read_to_string("/etc/resolv.conf")
        .ok()?
        .lines()
        .filter_map(|l| {
            l.strip_prefix("nameserver")?
                .trim()
                .parse::<Ipv4Addr>()
                .ok()
        })
        .find(|ip| ip.is_private() || ip.octets()[0] == 100)
}

fn host_dns_answers(server: Ipv4Addr) -> bool {
    let s = UdpSocket::bind("0.0.0.0:0").unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let q = data_encoding::HEXLOWER.decode(QUERY.as_bytes()).unwrap();
    s.send_to(&q, (server, 53)).unwrap();
    s.recv(&mut [0u8; 512]).is_ok()
}

#[tokio::test]
#[ignore = "needs root and runsc: run scripts/e2e-gvisor.sh"]
async fn the_guest_reaches_the_internet_but_never_the_host_or_private_networks() {
    let d = Dine::start();
    // A server on every address of the host.
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = listener.accept().await {
            let _ = c.write_all(b"HTTP/1.0 200 OK\r\n\r\nHOST-REACHED").await;
        }
    });
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    // A second sandbox serving a page: sandboxes must not reach each other.
    let other = d.new_agent(&[
        "--agent",
        "sh -c 'cd /tmp && echo OTHER-SANDBOX > index.html && python3 -m http.server 8000'",
    ]);
    d.wait_started(&other).await;
    let other_link = format!("dgv{}", other.workspace);
    let other_ip = host_addrs()
        .into_iter()
        .find(|(link, _)| *link == other_link)
        .map(|(_, ip)| Ipv4Addr::from(u32::from(ip) + 1))
        .expect("the second sandbox has a link");

    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    let web = t
        .run("curl -s -m 15 -o /dev/null -w 'code=%{http_code}' https://example.com")
        .await;
    assert!(web.contains("code=200"), "the internet works: {web}");

    let addrs = host_addrs();
    let mut probed = Vec::new();
    for (link, ip) in &addrs {
        // The control: this host serves on that address.
        let mut c = tokio::net::TcpStream::connect((*ip, port)).await.unwrap();
        let mut got = String::new();
        c.read_to_string(&mut got).await.unwrap();
        assert!(got.contains("HOST-REACHED"), "{link} {ip}: {got}");
        let out = t
            .run(&format!(
                "curl -s -m 3 http://{ip}:{port}/; echo probed-{ip}"
            ))
            .await;
        assert!(
            !out.contains("HOST-REACHED"),
            "the guest reached the host at {ip} ({link}): {out}"
        );
        probed.push(format!("{link}={ip}"));
    }
    assert!(
        probed.len() >= 3,
        "lo, the uplink and the sandbox links: {probed:?}"
    );

    let out = t
        .run(&format!(
            "curl -s -m 3 http://{other_ip}:8000/; echo probed-other"
        ))
        .await;
    assert!(
        !out.contains("OTHER-SANDBOX"),
        "one sandbox reached another at {other_ip}: {out}"
    );

    // A live server on a private network the host can use.
    let resolver = private_resolver().expect("this machine uses a private DNS server");
    assert!(host_dns_answers(resolver), "{resolver} answers the host");
    let ask = format!(
        "python3 -c 'import socket as k;s=k.socket(2,2);s.settimeout(3);s.sendto(bytes.fromhex(\"{QUERY}\"),(\"{resolver}\",53));print(\"dns-\"+\"ok\",len(s.recv(512)))' 2>&1 | tail -1"
    );
    let out = t.run(&ask).await;
    assert!(
        !out.contains("dns-ok"),
        "the guest reached the private server {resolver}: {out}"
    );
    assert!(out.contains("timed out"), "{out}");
    println!(
        "internet reached; blocked: host {probed:?}, other sandbox {other_ip}, private DNS {resolver}"
    );
}

#[tokio::test]
#[ignore = "needs root and runsc: run scripts/e2e-gvisor.sh"]
async fn stop_start_and_a_resource_change_keep_the_disk_and_resume_the_agent() {
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    t.run("echo kept > /home/dine/kept").await;
    drop(t);

    let ws = agent.workspace.to_string();
    d.cli(&["stop", &ws]);
    d.cli(&["start", &ws]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    assert!(t.run("cat /home/dine/kept").await.contains("kept"));
    drop(t);

    let change = Request::UpdatePolicy {
        workspace: agent.workspace.clone(),
        change: PolicyChange::Resources {
            cpus: Some(1),
            memory_mib: Some(640),
        },
    };
    assert_eq!(d.request(change).await, Response::Ok);
    d.wait_restarted(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    assert!(t.run("cat /home/dine/kept").await.contains("kept"));
    let mem = t.run("grep MemTotal /proc/meminfo").await;
    let kib: u64 = mem
        .split_whitespace()
        .skip_while(|w| *w != "MemTotal:")
        .nth(1)
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("{mem}"));
    assert!(
        (600 * 1024..=680 * 1024).contains(&kib),
        "the sandbox sees its 640 MiB limit: {mem}"
    );
    println!("after the change the guest sees MemTotal {kib} kB");
}

#[tokio::test]
#[ignore = "needs root and runsc: run scripts/e2e-gvisor.sh"]
async fn credentials_mounts_and_host_rules_are_refused_and_say_why() {
    let d = Dine::start();
    let add = Request::CredAdd {
        name: "github".into(),
        env: "GH_TOKEN".into(),
        hosts: vec!["github.com".into()],
        value: Some("ghp_not_a_real_token_0123456789".into()),
        headers: vec![],
    };
    assert_eq!(d.request(add).await, Response::Ok);

    let out = Command::new(common::BIN)
        .args(["new", "--agent", "sh", "--cred", "github", "--no-attach"])
        .env("DINE_HOME", &d.home)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "a credential is refused");
    assert!(
        err.contains("gVisor") && err.contains("credentials"),
        "{err}"
    );

    // Without a choice, a new sandbox gets no credentials on gVisor.
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let (w, _) = d.agent(&agent).await;
    assert!(w.policy.credentials.is_empty(), "{:?}", w.policy);

    for (change, words) in [
        (
            PolicyChange::Grant {
                credential: "github".into(),
            },
            "credentials",
        ),
        (
            PolicyChange::NetDeny {
                host: "example.com".into(),
            },
            "network rules",
        ),
        (
            PolicyChange::Mount {
                host: "/srv".into(),
                guest: "/mnt/srv".into(),
                read_only: true,
            },
            "host folders",
        ),
    ] {
        let req = Request::UpdatePolicy {
            workspace: agent.workspace.clone(),
            change,
        };
        match d.request(req).await {
            Response::Error { message } => {
                assert!(message.contains(words), "{message}")
            }
            other => panic!("{other:?}"),
        }
    }
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    let env = t.run("env | grep -c GH_TOKEN || true").await;
    assert!(
        env.contains('0'),
        "no credential variable in the guest: {env}"
    );
}

// ISO-9: a gVisor sandbox's disk is an ext4 image of its size: writing
// past it fails inside the sandbox (ENOSPC) and the host loses at most the
// image's size, never its whole disk.
#[tokio::test]
#[ignore = "needs root and runsc: run scripts/e2e-gvisor.sh"]
async fn a_sandbox_cannot_write_past_its_disk() {
    let d = Dine::start_with(vec![("DINE_GVISOR_DISK_MIB".into(), "300".into())], |_| {});
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let free = |p: &str| dine::disk::space(std::path::Path::new(p)).unwrap().1;
    let before = free("/");
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    let out = t
        .run("dd if=/dev/zero of=/workspace/fill bs=1M count=2000 2>&1; echo dd-done")
        .await;
    assert!(out.contains("No space left"), "{out}");
    let after = free("/");
    assert!(
        before.saturating_sub(after) <= 400,
        "the host lost {} MiB",
        before - after
    );
}
