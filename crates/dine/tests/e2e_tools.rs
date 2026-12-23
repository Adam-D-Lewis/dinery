//! The tools every sandbox has baked in, and the supported way to get a
//! project's own toolchain.

use crate::common;
use common::{Dine, SHELL};
use dine_proto::{Request, Response};

/// Go's name for the sandbox's processor, which is the host's.
const GOARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "amd64"
};

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn gh_rg_jq_and_mise_are_baked_and_gh_signs_in_with_the_placeholder() {
    let d = Dine::start();
    let add = Request::CredAdd {
        name: "github".into(),
        env: "GH_TOKEN".into(),
        hosts: vec!["github.com".into(), "api.github.com".into()],
        value: Some("not-a-real-token".into()),
        headers: vec![],
    };
    assert_eq!(d.request(add).await, Response::Ok);
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;

    let versions = t
        .run("gh --version | head -1; rg --version | head -1; jq --version; mise --version")
        .await;
    for want in [
        "gh version 2.104.0",
        "ripgrep 15.2.0",
        "jq-1.8.2",
        "2026.11.8",
    ] {
        assert!(versions.contains(want), "{want} in: {versions}");
    }
    let status = t.run("gh auth status 2>&1").await;
    assert!(
        status.contains("GH_TOKEN"),
        "gh reads the placeholder: {status}"
    );
    // The fake value reaches GitHub through the sandbox's TLS proxy, which gh
    // trusts, and GitHub answers for that value.
    let api = t.run("gh api user 2>&1").await;
    assert!(api.contains("Bad credentials"), "gh reaches GitHub: {api}");
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn mise_installs_the_go_a_repository_pins_in_go_mod() {
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;

    let out = t
        .run(
            "mkdir -p /workspace/gopin && cd /workspace/gopin && \
             printf 'module example.com/gopin\\n\\ngo 1.24.4\\n' > go.mod && \
             mise install 2>&1 | tail -3; go version",
        )
        .await;
    assert!(
        out.contains(&format!("go version go1.24.4 linux/{GOARCH}")),
        "{out}"
    );
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn rust_and_go_build_as_the_agent_and_rustup_follows_rust_toolchain_toml() {
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;

    let versions = t
        .run("cargo --version; cargo fmt --version; cargo clippy --version; go version")
        .await;
    for want in [
        "cargo 1.100.0",
        "rustfmt 1.",
        "clippy 0.1.100",
        &format!("go version go1.27.4 linux/{GOARCH}"),
    ] {
        assert!(versions.contains(want), "{want} in: {versions}");
    }
    // Builds write the agent's own caches: CARGO_HOME, GOPATH and GOCACHE.
    let built = t
        .run(
            "cd /workspace && cargo new -q hello && cd hello && cargo run -q 2>&1; \
             mkdir -p /workspace/gohello && cd /workspace/gohello && \
             printf 'module example.com/gohello\\n\\ngo 1.27\\n' > go.mod && \
             printf 'package main\\nfunc main() { println(\"go built\") }\\n' > main.go && \
             go run . 2>&1",
        )
        .await;
    assert!(built.contains("Hello, world!"), "{built}");
    assert!(built.contains("go built"), "{built}");
    let pinned = t
        .run(
            "mkdir -p /workspace/rpin && cd /workspace/rpin && \
             printf '[toolchain]\\nchannel = \"1.99.1\"\\nprofile = \"minimal\"\\n' > rust-toolchain.toml && \
             cargo --version 2>&1 | tail -1",
        )
        .await;
    assert!(pinned.contains("cargo 1.99.1"), "{pinned}");
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn the_cloud_clis_are_baked_and_need_no_pager() {
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;

    // In a terminal, as agents run them: AWS CLI's default pager is not there.
    let versions = t
        .run("aws --version 2>&1; aws configure list 2>&1 | head -2")
        .await;
    assert!(versions.contains("aws-cli/2.40.4"), "{versions}");
    assert!(!versions.contains("pager"), "{versions}");
    let others = t
        .run("kubectl version --client 2>&1; helm version 2>&1; uv --version; uvx --version; pip3 --version")
        .await;
    for want in [
        "Client Version: v1.37.2",
        "Version:\"v4.3.2\"",
        "uv 0.13.9",
        "uvx 0.13.9",
        "pip 23.0.1",
    ] {
        assert!(others.contains(want), "{want} in: {others}");
    }
    let google = t
        .run("gcloud --version 2>&1 | head -1; gsutil --version 2>&1; bq version 2>&1")
        .await;
    for want in [
        "Google Cloud SDK 594.0.0",
        "gsutil version: 5.38",
        "BigQuery CLI 2.1.42",
    ] {
        assert!(google.contains(want), "{want} in: {google}");
    }
    let az = t.run("az version 2>&1").await;
    assert!(az.contains("2.93.0"), "{az}");
}

/// A setup script's tool is in every new sandbox but a bare one, and a
/// failing script leaves new sandboxes on the image that worked
/// (docs/setup-script.md).
#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn a_setup_scripts_tool_is_in_new_sandboxes_but_not_bare_ones() {
    let d = Dine::start();
    let dir = common::TempDir::new("dine-e2e-setup");
    let set = |script: &str| {
        let f = dir.join("setup.sh");
        std::fs::write(&f, script).unwrap();
        d.run(
            &["machine", "set", "--setup-script", f.to_str().unwrap()],
            "",
        )
    };
    let good = set(
        "printf '#!/bin/sh\\necho from-the-setup-script\\n' > /usr/local/bin/hello-setup\nchmod 755 /usr/local/bin/hello-setup\n",
    );
    assert!(good.status.success(), "{good:?}\n{}", d.log());
    let bad = set("echo 'E: Unable to locate package nosuch' >&2\nexit 100\n");
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("Unable to locate package nosuch"));

    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    assert!(t.run("hello-setup").await.contains("from-the-setup-script"));
    drop(t);
    let bare = d.new_agent(&["--agent", SHELL, "--bare"]);
    d.wait_started(&bare).await;
    let mut t = d.attach(&bare).await;
    t.until("ready").await;
    assert!(
        t.run("command -v hello-setup || echo none")
            .await
            .contains("none")
    );
}
