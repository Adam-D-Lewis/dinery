//! Nothing credential-like ever enters a sandbox: for every kind of
//! credential dine gives agents, a sandbox granted it holds only a
//! placeholder. Each test grants one kind (`common::secrets`), with real
//! values made fresh for the test, then searches everything the stand-in
//! msb (tests/fake-msb.sh) kept of the sandbox: its variables, every file
//! dine wrote into it and every command line dine ran in it. The real
//! value, a refresh token, a client secret and any part of a split value
//! must appear nowhere. `e2e_no_secrets.rs` does the same in a real
//! microVM, its processes' memory included.

use crate::common;
use common::fake::World;
use common::secrets::{Scanner, case, msb_store, place_machine};
use std::path::Path;

/// Every file under `dir` holding one of `needles`, with the needle, but
/// msb's own store of the values its proxy swaps in.
fn found_in(dir: &Path, needles: &[String]) -> Vec<String> {
    let mut hits = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(p),
                Ok(t) if t.is_file() && !msb_store(&p) => {
                    let mut s = Scanner::default();
                    s.push(&std::fs::read(&p).unwrap_or_default(), needles);
                    hits.extend(
                        s.found
                            .iter()
                            .map(|i| format!("{} holds {}", p.display(), needles[*i])),
                    );
                }
                _ => {}
            }
        }
    }
    hits
}

async fn only_placeholders_inside(kind: &str) {
    if let Some(plugin) = kind.strip_prefix("plugin-") {
        return plugin_logs_in_with_only_a_placeholder_inside(kind, plugin).await;
    }
    let (c, secrets) = case(kind);
    let w = World::start();
    w.add_credential();
    place_machine(&w.d, &c).await;
    let ask_only = c
        .connection
        .as_ref()
        .and_then(|x| dine_proto::connectors::token_provider(&x.provider))
        .is_some_and(|p| p.ask_only);
    if ask_only {
        return never_inside(&w, c, &secrets).await;
    }
    // A cloud account's variable (GOOGLE_CLOUD_PROJECT) names its project,
    // which is no secret: the search below is what counts for it.
    let (name, env, brokered) = (
        c.name.clone(),
        c.env.clone(),
        c.brokered() && c.cloud.is_none(),
    );
    dine::vault::Vault::on(common::state_db(&w.d.home))
        .add(c)
        .unwrap();
    let mut args = vec!["--agent", "claude", "--cred", "anthropic"];
    if name != "anthropic" {
        args.extend(["--cred", &name]);
    }
    args.push("hello");
    let id = w.d.new_agent(&args);
    w.wait_running(&id).await;
    // The variable is there, holding a placeholder: the search below
    // looks where the value would be. An SSH key or a cluster has
    // neither: dined makes its logins and its requests.
    let vm = w.msb.join("vms").join(id.workspace.sandbox_name());
    let vars = std::fs::read_to_string(vm.join("active")).unwrap();
    let line = vars.lines().find(|l| l.starts_with(&format!("E\t{env}\t")));
    match (brokered, line) {
        (true, line) => assert_eq!(line, None, "{env} became a variable"),
        (false, Some(line)) => assert!(
            line.contains("$MSB_DINE_SECRET_") || env == "GOOGLE_CLOUD_PROJECT",
            "{line}"
        ),
        // AWS and Azure accounts name no variable of their own.
        (false, None) if env.starts_with("AWS_") || env.starts_with("AZURE_") => {}
        (false, None) => panic!("{env} was not given to the sandbox:\n{vars}"),
    }
    if env == dine::vault::DB_ENV {
        // The sandbox's profile names dined's proxy, with a placeholder.
        let e = std::fs::read_to_string(vm.join("fs/etc/profile.d/dine-databases.sh")).unwrap();
        assert!(
            e.contains("@127.0.0.1:7484/") && e.contains("dine-pg-"),
            "{e}"
        );
    }
    if env == dine::vault::KUBE_ENV {
        // The sandbox's kubeconfig names dined's proxy, with a placeholder.
        let k = std::fs::read_to_string(vm.join("fs/home/dine/.kube/config")).unwrap();
        assert!(
            k.contains("https://127.0.0.1:7480") && k.contains("dine-kube-"),
            "{k}"
        );
    }
    // The whole stand-in: every VM's variables and files, and every msb
    // command dine ran, commands inside the sandbox among them.
    let hits = found_in(&w.msb, &secrets);
    assert!(hits.is_empty(), "{hits:#?}");
}

/// A credential granted only with approval: a plain grant is refused, and
/// granted with approval nothing of it is anywhere the sandbox was given.
async fn never_inside(w: &World, c: dine::vault::Credential, secrets: &[String]) {
    use dine_proto::{PolicyChange, Request, Response};
    let name = c.name.clone();
    dine::vault::Vault::on(common::state_db(&w.d.home))
        .add(c)
        .unwrap();
    let id =
        w.d.new_agent(&["--agent", "claude", "--cred", "anthropic", "hello"]);
    w.wait_running(&id).await;
    let grant = |change| Request::UpdatePolicy {
        workspace: id.workspace.clone(),
        change,
    };
    match w
        .d
        .request(grant(PolicyChange::Grant {
            credential: name.clone(),
        }))
        .await
    {
        Response::Error { message } => assert!(message.contains("--ask"), "{message}"),
        other => panic!("{other:?}"),
    }
    match w
        .d
        .request(grant(PolicyChange::GrantAsk {
            credential: name.clone(),
        }))
        .await
    {
        Response::Ok => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
    let hits = found_in(&w.msb, secrets);
    assert!(hits.is_empty(), "{hits:#?}");
}

/// A plug-in's proof: installed from plugins/`plugin`, its credential
/// granted, a client in the sandbox logs in to a real Redis as the
/// credential's user with nothing but the sandbox's placeholder, and the
/// password is nowhere the sandbox was given.
async fn plugin_logs_in_with_only_a_placeholder_inside(kind: &str, plugin: &str) {
    use crate::redis::{self, Reply, Resp};
    let (mut c, secrets) = case(kind);
    let r = redis::Redis::start();
    // The credential's password, made fresh for this test, is the user's.
    let pass = format!(">{}", secrets[0]);
    let mut admin = r.admin();
    assert_eq!(
        admin.cmd(&["ACL", "SETUSER", redis::AGENT_USER, "resetpass", &pass]),
        Reply::Simple("OK".into())
    );
    let p = c.plugin.as_mut().unwrap();
    p.fields.insert("port".into(), r.port.to_string());
    let w = World::start_with(vec![
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
    ]);
    w.add_credential();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins")
        .join(plugin_dir(plugin));
    let manifest = dine_proto::cred_plugin::Manifest::parse(
        &std::fs::read(dir.join(dine_proto::cred_plugin::MANIFEST_FILE)).unwrap(),
    )
    .unwrap();
    let mut args = vec![
        "cred-plugin".to_string(),
        "install".into(),
        dir.display().to_string(),
        "--upstream".into(),
        format!("127.0.0.1:{}", r.port),
    ];
    if plugin == "redis" {
        args.extend([
            "--exec".into(),
            common::redis_plugin_bin().display().to_string(),
        ]);
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = w.d.run(&a, "");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let name = c.name.clone();
    dine::vault::Vault::on(common::state_db(&w.d.home))
        .add(c)
        .unwrap();
    let host_port = {
        let p = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        std::fs::write(w.msb.join(format!("port-{}", manifest.port)), p.to_string()).unwrap();
        p
    };
    let id = w.d.new_agent(&[
        "--agent",
        "claude",
        "--cred",
        "anthropic",
        "--cred",
        &name,
        "hello",
    ]);
    w.wait_running(&id).await;
    let vm = w.msb.join("vms").join(id.workspace.sandbox_name());
    let env = std::fs::read_to_string(vm.join("fs/etc/profile.d/dine-plugins.sh")).unwrap();
    let url = env
        .lines()
        .find_map(|l| l.strip_prefix("export REDIS_URL_CACHE_SCAN='"))
        .unwrap_or_else(|| panic!("{env}"))
        .trim_end_matches('\'');
    let placeholder = url
        .strip_prefix("redis://agent:")
        .and_then(|r| r.split_once('@'))
        .map(|(p, _)| p.to_owned())
        .unwrap_or_else(|| panic!("{url}"));
    assert!(placeholder.starts_with("dine-plugin-"), "{url}");
    // A real login, through the sandbox's own port, with the placeholder.
    let seen = tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let s = loop {
            match std::net::TcpStream::connect(("127.0.0.1", host_port)) {
                Ok(s) => break s,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(100))
                }
                Err(e) => panic!("{e}"),
            }
        };
        let mut cl = Resp::new(s);
        assert_eq!(
            cl.cmd(&["AUTH", "agent", &placeholder]),
            Reply::Simple("OK".into())
        );
        assert_eq!(cl.cmd(&["ACL", "WHOAMI"]), Reply::bulk(redis::AGENT_USER));
        cl.received().to_vec()
    })
    .await
    .unwrap();
    let mut s = Scanner::default();
    s.push(&seen, &secrets);
    assert!(s.found.is_empty(), "the client was sent the password");
    // The whole stand-in: every VM's variables and files, and every msb
    // command dine ran, commands inside the sandbox among them.
    let hits = found_in(&w.msb, &secrets);
    assert!(hits.is_empty(), "{hits:#?}");
}

/// The folder in plugins/ of the plug-in named `name`.
fn plugin_dir(name: &str) -> String {
    plugin_manifests()
        .into_iter()
        .find(|(_, m)| m.name == name)
        .map(|(d, _)| d)
        .unwrap_or_else(|| panic!("no plug-in {name} in plugins/"))
}

/// Every plug-in folder in plugins/, with its manifest.
fn plugin_manifests() -> Vec<(String, dine_proto::cred_plugin::Manifest)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let mut out = Vec::new();
    for e in std::fs::read_dir(&root).unwrap().flatten() {
        let f = e.path().join(dine_proto::cred_plugin::MANIFEST_FILE);
        if let Ok(b) = std::fs::read(&f) {
            let m = dine_proto::cred_plugin::Manifest::parse(&b)
                .unwrap_or_else(|err| panic!("{}: {err}", f.display()));
            out.push((e.file_name().to_string_lossy().into_owned(), m));
        }
    }
    out
}

macro_rules! cases {
    ($($test:ident: $kind:literal;)*) => {
        $(
            #[tokio::test]
            async fn $test() {
                only_placeholders_inside($kind).await;
            }
        )*
        // A new kind in `common::secrets::CASES` gets its test here too.
        #[test]
        fn every_kind_has_its_test() {
            assert_eq!(common::secrets::CASES, [$($kind),*]);
            // And every kind dine knows is a case: each credential preset,
            // OAuth provider and API token connector.
            let known = dine::presets::CREDENTIALS
                .iter()
                .map(|p| p.name.to_owned())
                .chain(dine_proto::connectors::providers().iter().map(|p| p.id.clone()))
                .chain(dine_proto::connectors::token_providers().into_iter().map(|p| p.id.clone()));
            for k in known {
                assert!(common::secrets::CASES.contains(&k.as_str()), "no scan case for {k}");
            }
            // And every credential plug-in in plugins/: its case logs in to
            // a real server through it with only a placeholder inside.
            let plugins = plugin_manifests();
            assert!(!plugins.is_empty());
            for (_, m) in plugins {
                let k = format!("plugin-{}", m.name);
                assert!(
                    common::secrets::CASES.contains(&k.as_str()),
                    "no scan case for credential plug-in {}: add {k} with a real login",
                    m.name
                );
            }
        }
    };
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
    antigravity_access_refresh_and_client_secret: "antigravity";
    chatgpt_access_and_refresh: "chatgpt";
    cloudflare_oauth_access_refresh_and_client_secret: "cloudflare-oauth";
    token_connector: "wiki";
    cloudflare_connection: "cloudflare-connection";
    slack_connection: "slack";
    twilio_only_with_approval: "twilio";
    custom: "custom";
    ssh_key: "ssh";
    kubernetes_token: "kubernetes";
    kubernetes_client_key: "kubernetes-cert";
    aws_key_and_session: "aws";
    gcp_key_and_token: "gcp";
    azure_secret_and_token: "azure";
    postgres_password: "postgres";
    plugin_redis_login: "plugin-redis";
    plugin_redis_python_login: "plugin-redis-py";
}

/// gVisor with dine-net (`DINE_GVISOR_CREDS=1`,
/// docs/design/credential-proxy.md): for every kind, either the grant is
/// refused on gVisor and says why, or what the sandbox is given (the
/// variables of every command dined runs there, and the CA certificate it
/// trusts) holds placeholders only: no value, no refresh token, no client
/// secret, no part of a split value, and not the CA's key. The values go
/// to dine-net on its stdin; `scripts/e2e-dine-net.sh` and
/// `scripts/e2e-gvisor-net.sh` check a real gVisor sandbox.
#[test]
fn a_gvisor_sandbox_with_dine_net_is_given_only_placeholders() {
    use dine_proto::PolicyChange;
    let ca = dine::gvisor_net::Ca::make().unwrap();
    let key_body: String = ca
        .key_pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect();
    let (mut served, mut refused) = (Vec::new(), Vec::new());
    for kind in common::secrets::CASES {
        let (c, secrets) = case(kind);
        let p = dine::policy::apply(
            &Default::default(),
            &PolicyChange::Grant {
                credential: c.name.clone(),
            },
        )
        .unwrap();
        let n = match dine::policy::net_secrets(&p, std::slice::from_ref(&c)) {
            Ok(n) => n,
            // Granted only with approval: refused everywhere, gVisor too.
            Err(e) if e.to_string().contains("only with approval") => {
                refused.push(*kind);
                continue;
            }
            Err(e) => {
                let e = e.to_string();
                assert!(e.contains("gVisor"), "{kind}: {e}");
                assert!(!dine::policy::net_serves(&c), "{kind} refused: {e}");
                refused.push(*kind);
                continue;
            }
        };
        assert!(dine::policy::net_serves(&c), "{kind}");
        let plan = dine::gvisor_net::NetPlan::new(n, &ca);
        let given = format!("{}\n{}", plan.guest_env().join("\n"), plan.ca_cert);
        for s in &secrets {
            assert!(
                !given.contains(s.as_str()),
                "{kind}: the sandbox is given a real value"
            );
        }
        assert!(
            !given.contains(&key_body),
            "{kind}: the sandbox is given the CA key"
        );
        assert!(
            given.contains("$MSB_DINE_SECRET_"),
            "{kind}: no placeholder:\n{given}"
        );
        served.push(*kind);
    }
    // The header credentials are served; the brokered ones are not.
    for k in ["github", "claude", "openai", "custom", "wiki"] {
        assert!(served.contains(&k), "{k} is not served: {refused:?}");
    }
    for k in [
        "ssh",
        "kubernetes",
        "aws",
        "postgres",
        "plugin-redis",
        "cloudflare",
    ] {
        assert!(refused.contains(&k), "{k} is served: {served:?}");
    }
}
