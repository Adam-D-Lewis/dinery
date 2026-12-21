//! In a real microVM, nothing credential-like is inside a sandbox: for each
//! kind of credential (`common::secrets`), a sandbox granted it is searched
//! after its agent started and used it once. Every process's environment
//! and memory and every file outside /proc, /sys and /dev are streamed out
//! of the VM with `msb exec` and searched on the host, so the values
//! searched for never enter the VM themselves.

use crate::common;
use common::secrets::{Scanner, case, place_machine};
use common::{Dine, SHELL};
use std::io::Read;

/// Run as root in the VM: every process's environment and readable memory,
/// then every regular file of the root file system. Perl is in every
/// Debian image (perl-base is essential).
const DUMP: &str = r#"
for p in /proc/[0-9]*; do cat "$p/environ" 2>/dev/null; done
perl -e '
for my $pid (grep { /^\d+$/ } map { s{.*/}{}r } glob "/proc/*") {
  next if $pid == $$;
  open(my $maps, "<", "/proc/$pid/maps") or next;
  open(my $mem, "<:raw", "/proc/$pid/mem") or next;
  while (<$maps>) {
    my ($a, $b, $perm) = /^([0-9a-f]+)-([0-9a-f]+) (\S+)/ or next;
    next unless $perm =~ /^r/;
    my ($s, $e) = (hex $a, hex $b);
    next if $e - $s > (1 << 31);
    for (my $at = $s; $at < $e; $at += 1 << 20) {
      my $n = $e - $at < (1 << 20) ? $e - $at : (1 << 20);
      sysseek($mem, $at, 0) or last;
      my $got = sysread($mem, my $buf, $n);
      last unless $got;
      print $buf;
    }
  }
}'
find / -xdev \( -path /proc -o -path /sys -o -path /dev \) -prune -o -type f -size -64M -print0 2>/dev/null | xargs -0 cat 2>/dev/null
"#;

async fn only_placeholders_inside(kind: &str) {
    let (c, secrets) = case(kind);
    let d = Dine::start();
    place_machine(&d, &c).await;
    let (name, env, ssh, db) = (
        c.name.clone(),
        c.env.clone(),
        c.ssh.is_some(),
        c.db.is_some(),
    );
    dine::vault::Vault::on(common::state_db(&d.home))
        .add(c)
        .unwrap();
    let agent = d.new_agent(&["--agent", SHELL, "--cred", &name]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    if db {
        // Its URL names dined's proxy with a placeholder.
        let url = t
            .run(". /etc/profile.d/dine-databases.sh; echo url=$DATABASE_URL")
            .await;
        assert!(url.contains("url=postgresql://agent:dine-pg-"), "{url}");
    } else if ssh {
        // A login through dined: whatever it does, nothing comes back in.
        t.run("ssh git@git.example.org true; echo sent").await;
    } else {
        only_a_placeholder(&mut t, &d, &name, &env).await;
    }
    dump_and_search(&agent, &secrets);
}

async fn only_a_placeholder(t: &mut common::Term, d: &Dine, name: &str, env: &str) {
    let seen = t.run(&format!("echo got=${env}")).await;
    assert!(seen.contains("got=$MSB_"), "a placeholder: {seen}");
    // The agent sends it once, so the proxy has swapped it at least once.
    t.run(&format!(
        "curl -s -m 10 -o /dev/null -H \"Authorization: Bearer ${env}\" https://{}/ ; echo sent",
        dine::policy::credential_hosts(
            &dine_proto::Policy {
                credentials: vec![name.to_owned()],
                ..Default::default()
            },
            &dine::vault::Vault::on(common::state_db(&d.home))
                .list()
                .unwrap()
        )[0]
    ))
    .await;
}

fn dump_and_search(agent: &dine_proto::AgentId, secrets: &[String]) {
    let mut dump = std::process::Command::new("msb")
        .args([
            "exec",
            &agent.workspace.sandbox_name(),
            "--",
            "sh",
            "-c",
            DUMP,
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut out = dump.stdout.take().unwrap();
    let (mut scan, mut buf, mut total) = (Scanner::default(), vec![0u8; 1 << 20], 0usize);
    loop {
        let n = out.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        total += n;
        scan.push(&buf[..n], secrets);
    }
    dump.wait().unwrap();
    // Enough was read to mean something: the agent's shell, its memory
    // and the base image's files.
    assert!(total > 64 << 20, "only {total} bytes came out of the VM");
    let found: Vec<&String> = scan.found.iter().map(|i| &secrets[*i]).collect();
    assert!(found.is_empty(), "inside the VM: {found:?}");
}

macro_rules! cases {
    ($($test:ident: $kind:literal;)*) => {$(
        #[tokio::test]
        #[ignore = "boots real sandboxes: run scripts/e2e.sh"]
        async fn $test() {
            only_placeholders_inside($kind).await;
        }
    )*};
}

cases! {
    github: "github";
    anthropic_key: "anthropic";
    claude_token_and_its_rest: "claude";
    openai: "openai";
    gemini: "gemini";
    amp: "amp";
    copilot: "copilot";
    cursor: "cursor";
    grafana: "grafana";
    huggingface: "huggingface";
    fireworks: "fireworks";
    openrouter: "openrouter";
    cloudflare: "cloudflare";
    google_access_refresh_and_client_secret: "google";
    token_connector: "wiki";
    cloudflare_connection: "cloudflare-connection";
    custom: "custom";
    ssh_key: "ssh";
    postgres_password: "postgres";
}
