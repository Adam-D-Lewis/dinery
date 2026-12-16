//! Connector provider definitions: the built-in catalogue is valid, a bad
//! definition is refused with the reason, and the scopes a connection was
//! granted decide which hosts its token goes to and how it is described.

use dine_proto::agents::read_only_scope;
use dine_proto::connectors::{Provider, provider, providers};

fn google() -> Provider {
    provider("google").expect("google is built in").clone()
}

#[test]
fn every_built_in_provider_is_valid() {
    assert!(!providers().is_empty());
    for p in providers() {
        assert_eq!(p.problems(), Vec::<String>::new(), "{}", p.id);
    }
}

#[test]
fn a_definition_with_a_plain_http_endpoint_or_an_unknown_preset_scope_is_refused() {
    let mut p = google();
    p.token_url = "http://oauth2.example/token".into();
    p.presets[0].scopes.push("nope.readonly".into());
    let problems = p.problems().join("\n");
    assert!(problems.contains("token_url"), "{problems}");
    assert!(problems.contains("nope.readonly"), "{problems}");
}

#[test]
fn a_scope_marked_read_only_must_be_one_the_least_privilege_rules_read_as_read_only() {
    // The workflow warnings decide by the scope's name; a catalogue that
    // called a writing scope read-only would hide the warning.
    for p in providers() {
        for s in &p.scopes {
            assert_eq!(s.read_only, read_only_scope(&s.scope), "{}", s.id);
        }
    }
    let mut p = google();
    let send = p.scopes.iter_mut().find(|s| s.id == "gmail.send").unwrap();
    send.read_only = true;
    assert!(p.problems().join(" ").contains("gmail.send"));
}

#[test]
fn a_scope_without_hosts_or_with_a_bad_host_is_refused() {
    let mut p = google();
    p.scopes[0].hosts.clear();
    p.scopes[1].hosts = vec!["not a host".into()];
    let problems = p.problems().join("\n");
    assert!(problems.contains(&p.scopes[0].id), "{problems}");
    assert!(problems.contains("not a host"), "{problems}");
}

#[test]
fn the_hosts_are_those_the_granted_scopes_need_whatever_name_the_provider_reports() {
    let g = google();
    // Google reports full scope URLs, with the sign-in scopes it adds.
    let granted = [
        "https://www.googleapis.com/auth/documents.readonly".to_owned(),
        "openid".to_owned(),
        "https://www.googleapis.com/auth/userinfo.email".to_owned(),
    ];
    assert_eq!(
        g.hosts_for(&granted),
        ["docs.googleapis.com", "www.googleapis.com"]
    );
    let both = ["gmail.readonly".to_owned(), "calendar.readonly".to_owned()];
    assert_eq!(
        g.hosts_for(&both),
        ["gmail.googleapis.com", "www.googleapis.com"]
    );
    assert!(g.hosts_for(&["openid".to_owned()]).is_empty());
}

#[test]
fn a_connection_is_described_by_its_preset_or_by_what_each_service_allows() {
    let g = google();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(g.describe(&s(&["gmail.readonly"])), "Gmail read-only");
    assert_eq!(
        g.describe(&s(&[
            "https://www.googleapis.com/auth/gmail.readonly",
            "openid",
            "email"
        ])),
        "Gmail read-only"
    );
    assert_eq!(
        g.describe(&s(&["drive.readonly", "gmail.readonly"])),
        "Gmail read-only, Drive read-only"
    );
    // One writing scope makes the service read and write.
    let caps = g.capabilities(&s(&["gmail.readonly", "gmail.send", "calendar.readonly"]));
    let words: Vec<String> = caps.iter().map(|c| c.words()).collect();
    assert_eq!(words, ["Gmail: read and write", "Calendar: read-only"]);
    assert_eq!(
        g.connection_name("alice@example.com", &s(&["gmail.readonly"])),
        "Google · alice@example.com · Gmail read-only"
    );
}

/// Google Antigravity signs agy in to its model. Its token reaches the
/// Cloud Code servers agy calls and `www.googleapis.com`, where agy checks
/// who is signed in (`/oauth2/v2/userinfo`) before every prompt; msb
/// cannot limit a host to some paths (docs/connectors.md says what that allows).
#[test]
fn google_antigravity_signs_agy_in_and_its_token_reaches_only_cloud_code() {
    let p = provider("antigravity").expect("antigravity is built in");
    assert!(p.sign_in, "a model sign-in, not a data connection");
    assert_eq!(
        p.builtin_client.as_deref(),
        Some("antigravity"),
        "agy's own client, never one the owner makes"
    );
    let all: Vec<String> = p.scopes.iter().map(|s| s.scope.clone()).collect();
    for want in ["aicode", "cloud-platform", "cclog", "experimentsandconfigs"] {
        assert!(all.iter().any(|s| s.ends_with(want)), "{want}: {all:?}");
    }
    let mut hosts = p.hosts_for(&all);
    hosts.sort();
    assert_eq!(
        hosts,
        vec![
            "cloudcode-pa.googleapis.com".to_owned(),
            "daily-cloudcode-pa.googleapis.com".to_owned(),
            // Only for agy's refresh, which dine's guard answers.
            "oauth2.googleapis.com".to_owned(),
            "www.googleapis.com".to_owned()
        ]
    );
    assert_eq!(p.header, "Authorization");
}

#[test]
fn only_a_model_sign_in_may_have_no_read_only_preset() {
    let mut p = provider("antigravity").unwrap().clone();
    assert_eq!(p.problems(), Vec::<String>::new());
    p.sign_in = false;
    assert!(p.problems().join(" ").contains("must be read-only"));
}

/// ChatGPT (Codex) signs in with OpenAI's device-code grant through Codex's
/// own public client; its access token reaches only chatgpt.com (and OpenAI's
/// token endpoint, where the guard answers the refresh).
#[test]
fn chatgpt_signs_codex_in_with_the_device_code_grant() {
    let p = provider("chatgpt").expect("chatgpt is built in");
    assert_eq!(p.problems(), Vec::<String>::new());
    assert!(p.sign_in, "a model sign-in, not a data connection");
    assert!(
        p.device_code,
        "the device-code grant, not the authorization-code flow"
    );
    assert_eq!(
        p.builtin_client.as_deref(),
        Some("app_EMoamEEZ73f0CkXaXp7hrann"),
        "Codex's own public client id"
    );
    assert_eq!(
        (p.env.as_str(), p.header.as_str()),
        ("CODEX_CHATGPT_OAUTH_TOKEN", "Authorization")
    );
    let all: Vec<String> = p.scopes.iter().map(|s| s.scope.clone()).collect();
    let mut hosts = p.hosts_for(&all);
    hosts.sort();
    assert_eq!(
        hosts,
        ["auth.openai.com".to_owned(), "chatgpt.com".to_owned()]
    );
    // Codex only by default; the ChatGPT apps are a choice of their own.
    let ids: Vec<&str> = p.scopes.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["codex", "apps"]);
    let presets: Vec<(&str, Vec<String>)> = p
        .presets
        .iter()
        .map(|x| (x.id.as_str(), x.scopes.clone()))
        .collect();
    assert_eq!(
        presets,
        [
            ("codex", vec!["codex".to_owned()]),
            ("codex-apps", vec!["codex".to_owned(), "apps".to_owned()])
        ]
    );
    assert_eq!(p.default_preset, "codex");
}

/// Cloudflare through the owner's own OAuth client: every scope's token
/// reaches only api.cloudflare.com, in Authorization, as wrangler and the
/// API read `CLOUDFLARE_API_TOKEN`; a refresh token is always asked for.
#[test]
fn cloudflare_connects_with_the_owners_client_and_reaches_only_its_api() {
    let p = provider("cloudflare").expect("cloudflare is built in");
    assert_eq!(p.problems(), Vec::<String>::new());
    assert!(
        !p.sign_in && p.builtin_client.is_none(),
        "the owner's own client"
    );
    assert_eq!(
        (p.env.as_str(), p.header.as_str()),
        ("CLOUDFLARE_API_TOKEN", "Authorization")
    );
    assert!(
        p.auth_url
            .starts_with("https://dash.cloudflare.com/oauth2/auth")
    );
    assert_eq!(p.token_url, "https://dash.cloudflare.com/oauth2/token");
    assert!(p.identity.scopes.contains(&"offline_access".to_owned()));
    assert!(p.identity.scopes.contains(&"user:read".to_owned()));
    let all: Vec<String> = p.scopes.iter().map(|s| s.scope.clone()).collect();
    assert_eq!(p.hosts_for(&all), vec!["api.cloudflare.com".to_owned()]);
    let preset = p.presets.iter().find(|x| x.id == p.default_preset).unwrap();
    assert!(
        preset.scopes.iter().all(|s| p.scope(s).unwrap().read_only),
        "read-only by default"
    );
}
