//! Never again an unlogged way out (docs/notes/net-audit.md): every file of
//! dined that opens a network connection is listed here, either as a way
//! a sandbox's traffic leaves (and so writes to the network audit log) or
//! as dined's own traffic for its owner. A file that starts dialing out
//! fails this test until someone decides which it is, and logs it if it
//! carries a sandbox's traffic.

/// What opens a connection.
const DIALS: &[&str] = &[
    "TcpStream::connect",
    "UdpSocket::bind",
    "reqwest::Client",
    "Client::builder()",
    "hyper::client::conn",
    "tool(\"DINE_SSH\"",
];

/// Files that carry a sandbox's traffic, each logging every call
/// (`netlog`): the egress proxy and dined's proxies for sandboxes.
const SANDBOX_PATHS: &[&str] = &[
    "api_guard.rs",
    "aws_proxy.rs",
    "azure.rs",
    "cookie_proxy.rs",
    // A credential plug-in's upstream connections, each in its session's
    // audit entry, which reaches the network audit log (`log_service`).
    "cred_plugin.rs",
    "egress/dns.rs",
    "egress/mitm.rs",
    "egress/mod.rs",
    "egress/tests.rs",
    "kube_proxy.rs",
    "pg_proxy.rs",
    "ssh_broker.rs",
];

/// Files whose connections are dined's own, for its owner (sign-ins,
/// updates, notifications, the fleet, a person's browser opening a
/// sandbox's preview), never a sandbox's traffic.
const DINED_OWN: &[&str] = &[
    "antigravity.rs",
    "avatar.rs",
    "aws_sts.rs",
    "cloudflare.rs",
    "codex.rs",
    "connect.rs",
    "daemon/azure_connect.rs",
    "daemon/azure_setup.rs",
    "daemon/cloud.rs",
    "daemon/mod.rs",
    // A TCP probe of a model provider, and its model list for Settings.
    "daemon/models.rs",
    "daemon/voice.rs",
    "gcp.rs",
    "gcp_setup.rs",
    "github_api.rs",
    "github_app.rs",
    // An email its owner approved, sent by dined (docs/approvals.md).
    "gmail.rs",
    "identity.rs",
    "intent.rs",
    "lan.rs",
    "notify/smtp.rs",
    "oauth.rs",
    "oci.rs",
    "preview_host.rs",
    "push.rs",
    "relay_host.rs",
    "rolesanywhere.rs",
    // A Slack message its owner approved, sent by dined (docs/approvals.md).
    "slack.rs",
    "speech.rs",
    // The Sprites API (dined making and driving Sprites). A Sprite's own
    // traffic leaves from Fly.io, not through dined (docs/design/sprites.md).
    "sprites/mod.rs",
    // A text its owner approved, sent by dined (docs/approvals.md).
    "twilio.rs",
    "update/mod.rs",
    "vapi.rs",
];

fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn every_file_that_dials_out_is_listed_as_logged_or_dineds_own() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    let mut unlisted = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        if !DIALS.iter().any(|d| text.contains(d)) {
            continue;
        }
        let rel = f.strip_prefix(&src).unwrap().to_string_lossy().into_owned();
        if !SANDBOX_PATHS.contains(&rel.as_str()) && !DINED_OWN.contains(&rel.as_str()) {
            unlisted.push(rel);
        }
    }
    assert!(
        unlisted.is_empty(),
        "these files open connections and are not listed in tests/egress_paths.rs: {unlisted:?}. \
         If one carries a sandbox's traffic, log each call to the network audit log (netlog) and \
         list it in SANDBOX_PATHS; if it is dined's own, list it in DINED_OWN."
    );
}
