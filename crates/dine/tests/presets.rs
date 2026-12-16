use dine::harness::{launch_argv, resume_argv};
use dine::presets::{
    self, Asset, CREDENTIALS, Digest, Install, PRESETS, Place, Prompt, Resume, Source,
};
use dine::sandbox::Arch;
use dine_proto::{Harness, PRESET_IDS, PresetInstall, StatusMethod};

const SID: &str = "0b7c6f1e-2d4a-4c1e-9a7b-3f2e1d0c9b8a";

fn harness(id: &str) -> Harness {
    match id {
        "claude" => Harness::Claude,
        "codex" => Harness::Codex,
        id => Harness::Preset { id: id.into() },
    }
}

/// An exact version: digits and dots, an optional pre-release, never a range.
fn exact(v: &str) -> bool {
    let (core, pre) = v.split_once('-').unwrap_or((v, ""));
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && pre
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

#[test]
fn ids_are_unique_and_the_cli_knows_exactly_the_ready_ones() {
    let mut ids: Vec<&str> = PRESETS.iter().map(|p| p.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), PRESETS.len(), "duplicate preset id");
    let mut ready: Vec<&str> = PRESETS
        .iter()
        .filter(|p| p.ready())
        .map(|p| p.id)
        .filter(|id| !["claude", "codex"].contains(id))
        .collect();
    ready.sort();
    let mut cli = PRESET_IDS.to_vec();
    cli.sort();
    assert_eq!(
        ready, cli,
        "dine_proto::PRESET_IDS must list the ready presets"
    );
    assert!(presets::find("claude").is_some_and(|p| p.ready()));
    assert!(presets::find("codex").is_some_and(|p| p.ready()));
}

#[test]
fn every_ready_preset_is_complete() {
    for p in PRESETS.iter().filter(|p| p.ready()) {
        assert!(!p.launch.is_empty(), "{}: no launch command", p.id);
        assert!(!p.name.is_empty() && !p.vendor.is_empty(), "{}", p.id);
        let pkg = p.install.package();
        assert!(
            exact(pkg.version),
            "{}: {} is not pinned",
            p.id,
            pkg.version
        );
        assert!(!pkg.bin.is_empty(), "{}", p.id);
        if let Resume::Argv(a) = p.resume {
            assert!(!a.is_empty(), "{}: empty resume", p.id);
        }
        if let Some(c) = p.credential {
            assert!(
                CREDENTIALS.iter().any(|k| k.name == c),
                "{}: no credential preset {c}",
                p.id
            );
        }
        if p.status == StatusMethod::Hooks {
            assert!(
                p.files.iter().any(|f| f
                    .contents
                    .render(&Default::default())
                    .is_some_and(|c| c.contains("dine-guest hook"))),
                "{}: hooks status needs a hooks config",
                p.id
            );
        }
        if p.browser {
            assert!(
                p.files.iter().any(|f| f
                    .contents
                    .render(&Default::default())
                    .is_some_and(|c| c.contains("http://127.0.0.1:9222"))),
                "{}: browser needs MCP config for the sandbox Chrome",
                p.id
            );
        }
    }
}

#[test]
fn a_preset_that_is_not_ready_says_why() {
    for p in PRESETS.iter().filter(|p| !p.ready()) {
        assert!(
            p.not_ready.is_some_and(|w| !w.is_empty()),
            "{}: not ready without a reason",
            p.id
        );
    }
}

#[test]
fn a_supply_chain_warning_is_a_sentence() {
    for p in PRESETS {
        if let Some(w) = p.install.warning() {
            assert!(w.ends_with('.'), "{}: the warning is a sentence", p.id);
        }
    }
}

#[test]
fn files_land_in_the_agent_home_or_in_etc() {
    for p in PRESETS {
        for f in p.files {
            match f.place {
                Place::Home => assert!(
                    !f.path.starts_with('/') && !f.path.contains(".."),
                    "{}: {}",
                    p.id,
                    f.path
                ),
                Place::Etc => assert!(f.path.starts_with("/etc/"), "{}: {}", p.id, f.path),
            }
        }
    }
}

#[test]
fn every_ready_preset_takes_its_prompt_as_one_argument_and_fills_in_the_session() {
    let prompt = "--x'; rm -rf / #";
    for p in PRESETS.iter().filter(|p| p.ready()) {
        let h = harness(p.id);
        let bare = launch_argv(&h, None, SID).unwrap();
        let again = resume_argv(&h, SID, None).unwrap();
        assert!(again.iter().all(|a| !a.contains("{session}")), "{again:?}");
        if p.resume == Resume::None {
            assert_eq!(again, bare, "{}: no resume starts it again", p.id);
        }
        if p.prompt == Prompt::Unsupported {
            let e = launch_argv(&h, Some(prompt), SID).unwrap_err();
            assert!(e.to_string().contains("type the prompt"), "{e}");
            continue;
        }
        let start = launch_argv(&h, Some(prompt), SID).unwrap();
        assert!(start.iter().all(|a| !a.contains("{session}")), "{start:?}");
        assert_eq!(
            start.iter().filter(|a| *a == prompt).count(),
            1,
            "{}: {start:?}",
            p.id
        );
        match p.prompt {
            Prompt::DashDash => assert_eq!(start[start.len() - 2], "--", "{}", p.id),
            Prompt::Flag(f) => assert_eq!(start[start.len() - 2], f, "{}", p.id),
            Prompt::Last => assert_eq!(start.last().unwrap(), prompt),
            Prompt::Unsupported => unreachable!(),
        }
        assert_eq!(start[..bare.len()], bare[..], "{}", p.id);
    }
}

#[test]
fn an_unknown_or_unready_preset_is_refused() {
    let unknown = Harness::Preset { id: "nope".into() };
    assert!(launch_argv(&unknown, None, SID).is_err());
    assert!(resume_argv(&unknown, SID, None).is_err());
    for p in PRESETS.iter().filter(|p| !p.ready()) {
        let e = launch_argv(&harness(p.id), None, SID).unwrap_err();
        assert!(e.to_string().contains(p.name), "{e}");
    }
}

#[test]
fn sandbox_installs_are_pinned_and_checked() {
    for (p, arch) in PRESETS
        .iter()
        .filter(|p| p.install.in_sandbox())
        .flat_map(|p| [(p, Arch::X86_64), (p, Arch::Aarch64)])
    {
        let package = p.install.package();
        let Some(script) = presets::install_script(p, arch) else {
            assert_eq!(arch, Arch::Aarch64, "{}: every preset runs on x86_64", p.id);
            continue;
        };
        assert!(script.starts_with("set -e\n"), "{}", p.id);
        assert!(
            script.ends_with(&format!("touch {}", presets::marker(p))),
            "{}: the marker comes last, after every step worked",
            p.id
        );
        match &package.source {
            Source::Npm {
                name,
                scripts,
                optional,
                deps_before,
            } => {
                assert!(script.contains(&format!(" {name}@{}\n", package.version)));
                // Its dependencies are frozen at a reviewed time, not floating.
                assert!(is_utc_time(deps_before), "{}: {deps_before}", p.id);
                assert!(
                    script.contains(&format!("--before={deps_before} ")),
                    "{script}"
                );
                assert_eq!(script.contains("--ignore-scripts"), !scripts, "{}", p.id);
                assert_eq!(script.contains("--omit=optional"), !optional, "{}", p.id);
            }
            Source::Tarball { .. } => {
                let Asset { url, digest, path } = package.source.asset(arch).unwrap();
                assert!(script.contains(&format!("'{url}'")), "{}", p.id);
                assert!(url.starts_with("https://") && url.contains(package.version));
                let (hex, tool) = match digest {
                    Digest::Sha256(h) => (h, "sha256sum"),
                    Digest::Sha512(h) => (h, "sha512sum"),
                };
                let len = if tool == "sha256sum" { 64 } else { 128 };
                assert!(hex.len() == len && hex.bytes().all(|b| b.is_ascii_hexdigit()));
                assert!(script.contains(&format!("echo '{hex}  '")), "{}", p.id);
                assert!(script.contains(&format!("| {tool} -c")), "{}", p.id);
                assert!(
                    script.contains(&format!("/{path}\" /usr/local/bin/{}", package.bin)),
                    "{script}"
                );
            }
            Source::Uv {
                name,
                python,
                deps_before,
            } => {
                assert!(script.contains(&format!("--python {python} {name}=={}", package.version)));
                assert!(is_utc_time(deps_before), "{}: {deps_before}", p.id);
                assert!(
                    script.contains(&format!("--exclude-newer {deps_before} ")),
                    "{script}"
                );
                assert!(script.contains("| sha256sum -c"), "uv itself is checked");
            }
        }
    }
}

#[test]
fn on_an_arm64_machine_antigravity_alone_is_not_available_and_says_why() {
    for p in PRESETS.iter().filter(|p| p.not_ready.is_none()) {
        let agy = p.id == "antigravity";
        assert!(p.not_ready_on(Arch::X86_64).is_none(), "{}", p.id);
        let why = p.not_ready_on(Arch::Aarch64);
        assert_eq!(why.is_some(), agy, "{}", p.id);
        assert!(why.is_none_or(|w| w.contains("not available") && w.ends_with('.')));
        let installs = presets::install_script(p, Arch::Aarch64).is_some();
        assert_eq!(installs, !agy, "{}", p.id);
    }
}

#[test]
fn a_tarball_is_verified_before_it_is_unpacked_or_linked() {
    for (id, check) in [
        ("opencode", "sha256sum -c"),
        ("antigravity", "sha512sum -c"),
    ] {
        let script = presets::install_script(presets::find(id).unwrap(), Arch::X86_64).unwrap();
        let at = |s: &str| script.find(s).unwrap_or_else(|| panic!("{s} in {script}"));
        assert!(at("curl ") < at(check));
        assert!(at(check) < at("tar -xzf"));
        assert!(at("tar -xzf") < at("ln -sf"));
    }
}

#[test]
fn antigravity_is_googles_own_build_in_the_base_image() {
    let p = presets::find("antigravity").unwrap();
    let Install::Baked { package, .. } = &p.install else {
        panic!("antigravity is in the base image");
    };
    let Some(Asset { url, digest, .. }) = package.source.asset(Arch::X86_64) else {
        panic!("antigravity is Google's release archive");
    };
    assert!(
        url.starts_with("https://storage.googleapis.com/antigravity-public/antigravity-cli/"),
        "{url}"
    );
    assert!(
        matches!(digest, Digest::Sha512(_)),
        "checked with the SHA-512 Google's manifest gives"
    );
}

#[test]
fn only_archives_install_in_a_sandbox_when_its_base_lacks_them() {
    // A baked archive's marker is in the base image, so a sandbox from that
    // base installs nothing; one from an older base gets the same build.
    assert!(presets::find("antigravity").unwrap().install.in_sandbox());
    assert!(presets::find("opencode").unwrap().install.in_sandbox());
    assert!(!presets::find("claude").unwrap().install.in_sandbox());
}

#[test]
fn the_picker_lists_every_preset_and_any_command() {
    let infos = presets::infos();
    for p in PRESETS {
        let i = infos.iter().find(|i| i.id == p.id).unwrap();
        assert_eq!(i.ready, p.ready());
        assert_eq!(i.status, p.status);
        assert_eq!(i.resume, p.resume != Resume::None);
        let install = match p.install {
            Install::Baked { .. } => PresetInstall::Baked,
            Install::OnDemand { .. } => PresetInstall::OnDemand,
        };
        assert_eq!(i.install, install);
        assert_eq!(i.warning.as_deref(), p.install.warning());
        assert_eq!(i.prompt, p.prompt != Prompt::Unsupported);
    }
    let any = infos.iter().find(|i| i.id == "command").unwrap();
    assert!(any.ready && any.status == StatusMethod::Activity);
    assert_eq!(infos.len(), PRESETS.len() + 1);
}

#[test]
fn the_existing_credential_presets_keep_their_variables_and_hosts() {
    let get = |n: &str| CREDENTIALS.iter().find(|c| c.name == n).unwrap();
    assert_eq!(get("github").env, "GH_TOKEN");
    assert_eq!(get("github").hosts, ["github.com", "api.github.com"]);
    assert_eq!(get("anthropic").env, "ANTHROPIC_API_KEY");
    assert_eq!(get("claude").env, "CLAUDE_CODE_OAUTH_TOKEN");
    assert_eq!(get("claude").hosts, ["api.anthropic.com"]);
    assert_eq!(get("openai").env, "OPENAI_API_KEY");
    for c in CREDENTIALS {
        let probe = dine::vault::Credential {
            name: c.name.into(),
            env: c.env.into(),
            hosts: c.hosts.iter().map(|h| h.to_string()).collect(),
            value: "v".into(),
            headers: c.headers.iter().map(|h| h.to_string()).collect(),
            grant_by_default: None,
            ..Default::default()
        };
        dine::vault::check(&probe).unwrap_or_else(|e| panic!("{}: {e}", c.name));
    }
}

/// Runs Pi's launch and resume command lines with a stand-in `pi` that prints
/// what it would see, with `env` as the sandbox's environment.
fn run_pi(resume: bool, env: &[(&str, &str)]) -> String {
    let dir = std::env::temp_dir().join(format!("dine-pi-test-{}-{}", std::process::id(), resume));
    std::fs::create_dir_all(&dir).unwrap();
    let fake = dir.join("pi");
    std::fs::write(
        &fake,
        "#!/bin/sh\necho \"auth=${ANTHROPIC_OAUTH_TOKEN-unset} key=${ANTHROPIC_API_KEY-unset} status=$PI_PROGRAM_STATUS args=$*\"\n",
    )
    .unwrap();
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(&fake)
        .status()
        .unwrap();
    let h = harness("pi");
    let argv = if resume {
        resume_argv(&h, SID, None).unwrap()
    } else {
        launch_argv(&h, Some("do it"), SID).unwrap()
    };
    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    // Agents start from a login shell, whose /etc/profile sets PATH; the
    // home's profile puts the stand-in first.
    std::fs::write(
        dir.join(".profile"),
        format!("export PATH=\"{}:$PATH\"\n", dir.display()),
    )
    .unwrap();
    cmd.env_clear()
        .env("HOME", &dir)
        .env("PATH", "/usr/bin:/bin");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    std::fs::remove_dir_all(&dir).ok();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn pi_signs_in_with_the_claude_token_as_a_subscription_token_unless_an_api_key_is_given() {
    let claude = [
        ("CLAUDE_CODE_OAUTH_TOKEN", "$MSB_CLAUDE_CODE_OAUTH_TOKEN"),
        (
            "REST_OF_CLAUDE_CODE_OAUTH_TOKEN",
            "$MSB_REST_OF_CLAUDE_CODE_OAUTH_TOKEN",
        ),
    ];
    for resume in [false, true] {
        let out = run_pi(resume, &claude);
        assert!(
            out.starts_with(
                "auth=sk-ant-oat01-$MSB_REST_OF_CLAUDE_CODE_OAUTH_TOKEN key=unset status=0 args="
            ),
            "{out}"
        );
    }
    let both = [
        claude[0],
        claude[1],
        ("ANTHROPIC_API_KEY", "$MSB_ANTHROPIC_API_KEY"),
    ];
    assert!(run_pi(false, &both).starts_with("auth=unset key=$MSB_ANTHROPIC_API_KEY "));
    assert!(run_pi(false, &[]).starts_with("auth=unset key=unset status=0 "));
    assert!(run_pi(false, &claude).ends_with(&format!("args=--session-id {SID} do it")));
    assert!(run_pi(true, &claude).ends_with("args=--continue"));
}

/// The file `path` of preset `id` as JSON, as dine writes it.
fn json_file(id: &str, path: &str) -> serde_json::Value {
    let p = presets::find(id).unwrap();
    let f = p.files.iter().find(|f| f.path == path).unwrap();
    let text = f
        .contents
        .render(&dine_proto::MachineSettings::default())
        .unwrap();
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{id} {path}: {e}"))
}

/// The sandbox is the boundary: Claude Code reads and edits anywhere in it
/// without asking, since every path is in a working directory. Its auto
/// mode classifier still reviews shell commands.
#[test]
fn claude_code_may_read_and_edit_anywhere_in_the_sandbox() {
    let s = json_file("claude", "/etc/claude-code/managed-settings.json");
    assert_eq!(
        s["permissions"]["additionalDirectories"],
        serde_json::json!(["/"])
    );
    // Rules for every absolute path: they hold whatever a path or its
    // symlink target is, and they also cover shell redirects.
    assert_eq!(
        s["permissions"]["allow"],
        serde_json::json!(["Read(//**)", "Edit(//**)"])
    );
    assert!(s["permissions"].get("defaultMode").is_none());
    let launch = presets::find("claude").unwrap().launch;
    assert!(
        launch
            .windows(2)
            .any(|w| w == ["--permission-mode", "auto"])
    );
}

/// A bare sandbox runs no MCP server: no preset's config file, as a bare
/// sandbox gets it, starts one, and the rest of each config (hooks,
/// onboarding done, no telemetry) is still written.
#[test]
fn a_bare_sandboxs_agent_configs_name_no_mcp_server_and_keep_the_rest() {
    let machine = dine_proto::MachineSettings::default();
    let mut kept_settings = 0;
    for p in PRESETS {
        for f in p.files {
            let Some(full) = f.contents.render(&machine) else {
                continue;
            };
            let bare = presets::bare_contents(f.path, &full);
            if let Some(b) = &bare {
                assert!(
                    !b.contains("playwright-mcp"),
                    "{}'s {} starts an MCP server in a bare sandbox: {b}",
                    p.id,
                    f.path
                );
                if full.contains("playwright-mcp") {
                    kept_settings += 1;
                }
            }
            if f.path == presets::SANDBOX_INSTRUCTIONS {
                assert_eq!(bare, None, "a bare sandbox gets no instructions of dine's");
                continue;
            }
            if !full.contains("playwright-mcp") {
                assert_eq!(
                    bare.as_deref(),
                    Some(&*full),
                    "{}'s {} changed",
                    p.id,
                    f.path
                );
            }
        }
    }
    // Claude Code's onboarding, Codex's and Gemini's settings and others
    // share a file with their MCP server; those files stay, without it.
    assert!(kept_settings >= 3, "{kept_settings}");
    let claude = presets::find("claude").unwrap();
    let home = claude
        .files
        .iter()
        .find(|f| f.path == ".claude.json")
        .unwrap();
    let bare = presets::bare_contents(home.path, &home.contents.render(&machine).unwrap()).unwrap();
    assert!(bare.contains("hasCompletedOnboarding"), "{bare}");
}

/// A sandbox granted a Google Antigravity connection holds only a
/// placeholder in `ANTIGRAVITY_OAUTH_TOKEN`. At boot dined writes agy's
/// token file from it: agy then believes it is signed in, sends the
/// placeholder as its bearer token, and never refreshes (the expiry is far
/// ahead; the refresh token is a dummy that names no grant).
#[test]
fn the_antigravity_sign_in_writes_agys_token_file_with_only_the_placeholder() {
    let k = CREDENTIALS
        .iter()
        .find(|k| k.env == "ANTIGRAVITY_OAUTH_TOKEN")
        .expect("a sign-in for Google Antigravity connections");
    assert_eq!(k.headers, ["Authorization"]);
    let home = std::env::temp_dir().join(format!("dine-agy-login-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    // The shape msb gives a placeholder.
    let placeholder = "$MSB_DINE_SECRET_0123456789abcdef";
    let ok = std::process::Command::new("sh")
        .args(["-c", k.login.expect("a boot step")])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .env("ANTIGRAVITY_OAUTH_TOKEN", placeholder)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let file = home.join(".gemini/antigravity-cli/antigravity-oauth-token");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(v["auth_method"], "consumer");
    assert_eq!(v["token"]["access_token"], placeholder);
    assert_eq!(v["token"]["token_type"], "Bearer");
    assert!(v["token"]["expiry"].as_str().unwrap().starts_with("2099-"));
    let rt = v["token"]["refresh_token"].as_str().unwrap();
    assert!(rt.starts_with("dine-holds-the-refresh-token-"), "{rt}");
    // Each boot's dummy differs, so a leaked one tells which sandbox it was.
    std::fs::remove_file(&file).unwrap();
    std::process::Command::new("sh")
        .args(["-c", k.login.unwrap()])
        .env("HOME", &home)
        .env("ANTIGRAVITY_OAUTH_TOKEN", placeholder)
        .status()
        .unwrap();
    let again: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_ne!(again["token"]["refresh_token"].as_str().unwrap(), rt);
}

/// A ChatGPT (Codex) connection's boot step writes `~/.codex/auth.json` from
/// the placeholder, with the real id_token and account id in plain and a
/// dummy refresh token, mode 0600, `auth_mode` chatgpt and no API key.
#[test]
fn the_chatgpt_sign_in_writes_codex_auth_json_from_the_placeholder() {
    let k = CREDENTIALS
        .iter()
        .find(|k| k.env == "CODEX_CHATGPT_OAUTH_TOKEN")
        .expect("a sign-in for ChatGPT (Codex) connections");
    assert_eq!(k.headers, ["Authorization"]);
    let home = std::env::temp_dir().join(format!("dine-codex-login-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let placeholder = "$MSB_DINE_SECRET_0123456789abcdef";
    let id_token = "aGVhZGVy.cGF5bG9hZA.c2ln";
    let run = || {
        std::process::Command::new("sh")
            .args(["-c", k.login.expect("a boot step")])
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("CODEX_CHATGPT_OAUTH_TOKEN", placeholder)
            .env("CODEX_CHATGPT_ID_TOKEN", id_token)
            .env("CODEX_CHATGPT_ACCOUNT_ID", "acct-123")
            .status()
            .unwrap()
            .success()
    };
    assert!(run());
    let file = home.join(".codex/auth.json");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(v["auth_mode"], "chatgpt");
    assert!(v["OPENAI_API_KEY"].is_null(), "no API key in ChatGPT mode");
    assert_eq!(
        v["tokens"]["id_token"], id_token,
        "the real id_token, parsed locally"
    );
    assert_eq!(v["tokens"]["access_token"], placeholder);
    assert_eq!(v["tokens"]["account_id"], "acct-123");
    assert_eq!(
        v["tokens"]["oauth_provenance"]["issuer"],
        "https://auth.openai.com"
    );
    assert_eq!(
        v["tokens"]["oauth_provenance"]["client_id"],
        "app_EMoamEEZ73f0CkXaXp7hrann"
    );
    let rt = v["tokens"]["refresh_token"].as_str().unwrap();
    assert!(rt.starts_with("dine-holds-the-refresh-token-"), "{rt}");
    assert!(v["last_refresh"].as_str().unwrap().ends_with('Z'));

    // A sign-in made by hand (no dummy marker) is the owner's: left alone.
    std::fs::write(&file, r#"{"OPENAI_API_KEY":"sk-by-hand"}"#).unwrap();
    assert!(run());
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        r#"{"OPENAI_API_KEY":"sk-by-hand"}"#,
        "a hand-made sign-in is not overwritten"
    );

    // The API-key sign-in dine's `openai` boot step made from the
    // placeholder (as Codex writes it) is dine's own: a sandbox that had a
    // key moves to the connection granted later.
    std::fs::write(
        &file,
        "{\n  \"auth_mode\": \"apikey\",\n  \"OPENAI_API_KEY\": \"$MSB_DINE_SECRET_fedcba9876543210\"\n}",
    )
    .unwrap();
    assert!(run());
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(v["auth_mode"], "chatgpt");
    assert_eq!(v["tokens"]["access_token"], placeholder);
    // One made by hand with a real key, as Codex writes it: still left alone.
    let by_hand = "{\n  \"auth_mode\": \"apikey\",\n  \"OPENAI_API_KEY\": \"sk-proj-by-hand\"\n}";
    std::fs::write(&file, by_hand).unwrap();
    assert!(run());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), by_hand);
}

/// Codex's config.toml is the same whatever Codex signs in with: it forces
/// no login method, so a sandbox that moves between an OpenAI API key and a
/// ChatGPT connection keeps none behind (Codex refuses `login
/// --with-api-key` under `forced_login_method = "chatgpt"`, which would stop
/// the sandbox booting). The sign-in itself is `~/.codex/auth.json`.
#[test]
fn codex_config_forces_no_login_method() {
    let codex = presets::find("codex").unwrap();
    let cfg = codex
        .files
        .iter()
        .find(|f| f.path == ".codex/config.toml")
        .unwrap();
    let m = dine_proto::MachineSettings::default();
    let with = |envs: &[&str]| {
        let facts = presets::Sandbox {
            envs: envs.iter().map(|e| e.to_string()).collect(),
            workspaces: vec!["/workspace".into()],
        };
        cfg.contents.render_for(&m, &facts).unwrap().into_owned()
    };
    for envs in [&["CODEX_CHATGPT_OAUTH_TOKEN"][..], &["OPENAI_API_KEY"], &[]] {
        assert!(!with(envs).contains("forced_login_method"), "{envs:?}");
        // The Chrome MCP server is always configured.
        assert!(with(envs).contains("mcp_servers.playwright"), "{envs:?}");
    }
}

/// The OpenAI API-key boot step does not run `codex login` when a ChatGPT
/// connection is also granted, so it never clobbers the ChatGPT `auth.json`.
#[test]
fn the_openai_login_is_skipped_when_a_chatgpt_connection_is_held() {
    let k = CREDENTIALS
        .iter()
        .find(|k| k.env == "OPENAI_API_KEY")
        .unwrap();
    let dir = std::env::temp_dir().join(format!("dine-openai-login-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // A stub `codex` that records it was invoked.
    let marker = dir.join("ran");
    std::fs::write(
        dir.join("codex"),
        format!("#!/bin/sh\ncat >/dev/null\ntouch {}\n", marker.display()),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir.join("codex"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = |chatgpt: Option<&str>| {
        let _ = std::fs::remove_file(&marker);
        let mut c = std::process::Command::new("sh");
        c.args(["-c", k.login.unwrap()])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .env("OPENAI_API_KEY", "sk-key");
        if let Some(v) = chatgpt {
            c.env("CODEX_CHATGPT_OAUTH_TOKEN", v);
        }
        assert!(c.status().unwrap().success());
        marker.exists()
    };
    assert!(run(None), "with no ChatGPT connection, codex login runs");
    assert!(
        !run(Some("$MSB_DINE_SECRET_0123456789abcdef")),
        "with a ChatGPT connection, codex login is skipped"
    );
}

/// agy uses its Gemini API key only with `"modelProvider":"gemini"`, and
/// with that setting it refuses to start without the key. So the setting
/// is written only when the sandbox holds a Gemini key; with a Google
/// Antigravity connection agy uses its Google sign-in.
#[test]
fn agy_is_told_to_use_gemini_only_when_a_gemini_key_is_granted() {
    let agy = presets::find("antigravity").unwrap();
    let settings = agy
        .files
        .iter()
        .find(|f| f.path == ".gemini/antigravity-cli/settings.json")
        .unwrap();
    let m = dine_proto::MachineSettings::default();
    let with = |envs: &[&str]| {
        let facts = presets::Sandbox {
            envs: envs.iter().map(|e| e.to_string()).collect(),
            workspaces: vec!["/workspace".into(), "/workspace/app".into()],
        };
        let s = settings.contents.render_for(&m, &facts).unwrap();
        serde_json::from_str::<serde_json::Value>(&s).unwrap()
    };
    assert_eq!(with(&["GEMINI_API_KEY"])["modelProvider"], "gemini");
    assert!(
        with(&["ANTIGRAVITY_OAUTH_TOKEN"])
            .get("modelProvider")
            .is_none()
    );
    assert!(with(&[]).get("modelProvider").is_none());
    for envs in [&["GEMINI_API_KEY"][..], &["ANTIGRAVITY_OAUTH_TOKEN"]] {
        assert_eq!(with(envs)["permissions"]["allow"][0], "mcp(playwright/*)");
    }
    // Rewritten at each start, so a grant changed later takes effect.
    assert!(settings.replace);
}

/// agy opens straight into its prompt: its onboarding (colour scheme,
/// terms) is recorded as done, and /workspace and each project folder are
/// trusted (agy trusts exact folders only, not their subfolders).
#[test]
fn agy_starts_with_no_first_run_screens() {
    let agy = presets::find("antigravity").unwrap();
    let m = dine_proto::MachineSettings::default();
    let facts = presets::Sandbox {
        envs: vec!["ANTIGRAVITY_OAUTH_TOKEN".into()],
        workspaces: vec!["/workspace".into(), "/workspace/app".into()],
    };
    let file = |path: &str| {
        let f = agy
            .files
            .iter()
            .find(|f| f.path == path)
            .unwrap_or_else(|| panic!("{path}"));
        serde_json::from_str::<serde_json::Value>(&f.contents.render_for(&m, &facts).unwrap())
            .unwrap()
    };
    let onboarding = file(".gemini/antigravity-cli/cache/onboarding.json");
    assert_eq!(onboarding["consumerOnboardingComplete"], true);
    assert_eq!(onboarding["onboardingComplete"], true);
    let settings = file(".gemini/antigravity-cli/settings.json");
    assert_eq!(
        settings["trustedWorkspaces"],
        serde_json::json!(["/workspace", "/workspace/app"])
    );
}

/// A sign-in made by hand inside the sandbox (`agy` signed in with its own
/// browser flow) is the owner's: dine's boot step leaves its token file
/// alone, and rewrites only a file dine wrote.
#[test]
fn the_antigravity_boot_step_never_overwrites_a_sign_in_made_by_hand() {
    let k = CREDENTIALS
        .iter()
        .find(|k| k.env == "ANTIGRAVITY_OAUTH_TOKEN")
        .unwrap();
    let home = std::env::temp_dir().join(format!("dine-agy-hand-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let dir = home.join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("antigravity-oauth-token");
    let by_hand = r#"{"token":{"access_token":"ya29.by-hand","token_type":"Bearer","refresh_token":"1//by-hand","expiry":"2026-11-26T21:00:00Z"},"auth_method":"consumer","id_token_email":"alice@example.com"}"#;
    std::fs::write(&file, by_hand).unwrap();
    let boot = || {
        assert!(
            std::process::Command::new("sh")
                .args(["-c", k.login.unwrap()])
                .env("HOME", &home)
                .env(
                    "ANTIGRAVITY_OAUTH_TOKEN",
                    "$MSB_DINE_SECRET_0123456789abcdef"
                )
                .status()
                .unwrap()
                .success()
        )
    };
    boot();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), by_hand);
    // A file dine wrote is written again (a new placeholder, a new dummy).
    std::fs::remove_file(&file).unwrap();
    boot();
    let first = std::fs::read_to_string(&file).unwrap();
    boot();
    assert_ne!(std::fs::read_to_string(&file).unwrap(), first);
}

/// Claude Code reads `/etc/claude-code/CLAUDE.md` before the person's own
/// `~/.claude/CLAUDE.md`. dine writes its short sandbox instructions there,
/// owned by root and rewritten every boot, so the agent cannot drop them
/// and a change reaches existing sandboxes.
#[test]
fn claude_code_gets_dines_short_sandbox_instructions_as_managed_memory() {
    let claude = presets::find("claude").unwrap();
    let f = claude
        .files
        .iter()
        .find(|f| f.path == presets::SANDBOX_INSTRUCTIONS)
        .expect("the claude preset writes the sandbox instructions");
    assert_eq!(f.place, presets::Place::Etc);
    assert!(f.replace);
    let text = f
        .contents
        .render(&dine_proto::MachineSettings::default())
        .unwrap();
    // Short: it is read on every turn, and long rule sets crowd out the task.
    assert!(text.len() <= 1536, "{} bytes", text.len());
    assert!(text.contains("dine notify"), "{text}");
    // Servers, browsers and loops left running hold the sandbox's memory.
    assert!(
        text.contains("Stop what you started in the background"),
        "{text}"
    );
}

/// `YYYY-MM-DDTHH:MM:SSZ`, as npm's `--before` and uv's `--exclude-newer` take it.
fn is_utc_time(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}
