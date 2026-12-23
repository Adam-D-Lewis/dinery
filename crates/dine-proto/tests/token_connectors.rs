//! API token providers: services an owner connects by pasting a token they
//! made in the service itself. The built-in catalogue is valid, an owner
//! adds services of their own, a bad definition is refused with the
//! reason, and a connection's scope decides how it is described and what
//! its agents are told.

use dine_proto::connectors::{
    TokenProvider, add_token_providers, parse_token_providers, token_provider, token_providers,
};

/// A service of the owner's own on their home network, as they would
/// define it in the machine's token-providers.json.
fn wiki() -> TokenProvider {
    parse_token_providers(include_str!("fixtures/token-providers.json"))
        .unwrap()
        .0
        .remove(0)
}

#[test]
fn every_built_in_token_provider_is_valid() {
    assert!(!token_providers().is_empty());
    for p in token_providers() {
        assert_eq!(p.problems(), Vec::<String>::new(), "{}", p.id);
    }
}

#[test]
fn an_owner_adds_a_service_of_their_own_and_a_bad_or_clashing_one_is_refused() {
    assert!(token_provider("wiki").is_none());
    assert_eq!(add_token_providers(vec![wiki()]), Vec::<String>::new());
    assert_eq!(token_provider("wiki"), Some(&wiki()));
    // Loading the same file again changes nothing.
    assert_eq!(add_token_providers(vec![wiki()]), Vec::<String>::new());
    assert_eq!(
        token_providers().iter().filter(|p| p.id == "wiki").count(),
        1
    );

    let mut other = wiki();
    other.hosts = vec!["elsewhere.example.com".into()];
    let mut builtin = wiki();
    builtin.id = "cloudflare".into();
    let mut bad = wiki();
    bad.id = "wiki-bad".into();
    bad.hosts = vec!["not a host".into()];
    let problems = add_token_providers(vec![other, builtin, bad]).join("\n");
    assert!(
        problems.contains("wiki: another service is already named wiki"),
        "{problems}"
    );
    assert!(
        problems.contains("cloudflare: another service is already named cloudflare"),
        "{problems}"
    );
    assert!(
        problems.contains("wiki-bad: \"not a host\" is not a host name"),
        "{problems}"
    );
    assert_eq!(token_provider("wiki").unwrap().hosts, ["wiki.example.com"]);
    assert!(
        token_provider("cloudflare")
            .unwrap()
            .hosts
            .iter()
            .all(|h| h != "wiki.example.com")
    );
    assert!(token_provider("wiki-bad").is_none());
    // Nor the name of an OAuth provider or of a skill dine writes itself.
    for taken in ["google", "connectors", "notify", "ssh"] {
        let mut p = wiki();
        p.id = taken.into();
        let problems = add_token_providers(vec![p]).join("\n");
        assert!(
            problems.contains(&format!(
                "{taken}: another service is already named {taken}"
            )),
            "{problems}"
        );
    }
}

#[test]
fn a_file_that_is_not_a_list_of_definitions_is_refused_and_a_bad_entry_only_costs_itself() {
    assert!(parse_token_providers("{}").is_err());
    assert!(parse_token_providers("not json").is_err());
    assert_eq!(
        parse_token_providers(r#"{"token_providers": []}"#),
        Ok((vec![], vec![]))
    );
    let good = serde_json::to_value(wiki()).unwrap();
    let text = serde_json::json!({ "token_providers": [{ "id": "half" }, good] }).to_string();
    let (kept, why) = parse_token_providers(&text).unwrap();
    assert_eq!(kept, [wiki()]);
    assert_eq!(why.len(), 1);
    assert!(
        why[0].starts_with("entry 1 (half): missing field"),
        "{why:?}"
    );
}

#[test]
fn a_bad_definition_is_refused_with_its_reasons() {
    let mut p = wiki();
    p.hosts = vec!["not a host".into()];
    p.format = "Bearer".into();
    p.default_scope = "read_write".into();
    p.env = "WIKI".into();
    let problems = p.problems().join("\n");
    assert!(problems.contains("not a host"), "{problems}");
    assert!(problems.contains("{token}"), "{problems}");
    assert!(problems.contains("default_scope"), "{problems}");
    assert!(problems.contains("env"), "{problems}");
}

#[test]
fn a_check_address_off_the_providers_hosts_is_refused() {
    // The token goes to the check address, so it may only be one of the hosts.
    let mut p = wiki();
    p.check.as_mut().unwrap().url = "https://elsewhere.example.com/whoami".into();
    assert!(p.problems().join(" ").contains("check.url"));
}

#[test]
fn an_api_description_off_the_providers_hosts_is_refused() {
    // The machine reads it with the token, so it may only be one of the hosts.
    let mut p = wiki();
    p.api_description = Some("https://elsewhere.example.com/openapi.yaml".into());
    assert!(p.problems().join(" ").contains("api_description"));
}

#[test]
fn a_connection_is_described_by_its_scope() {
    let p = wiki();
    let ro = p.capabilities("read");
    assert_eq!(ro.len(), 1);
    assert_eq!(ro[0].words(), "Wiki: read-only");
    assert_eq!(
        p.capabilities("read_write")[0].words(),
        "Wiki: read and write"
    );
    assert_eq!(
        p.connection_name("laptop agent", "read"),
        "Wiki · laptop agent · Read-only"
    );
}

#[test]
fn agents_are_told_the_address_the_variable_and_the_access_never_a_token() {
    let p = wiki();
    let text = p.instructions_for("read", "WIKI_TOKEN");
    assert!(text.contains("https://wiki.example.com"), "{text}");
    assert!(text.contains("$WIKI_TOKEN"), "{text}");
    assert!(text.contains("read-only"), "{text}");
    assert!(text.contains("/api/v1/openapi.yaml"), "{text}");
    assert!(!text.contains('{'), "every placeholder is filled: {text}");
    let rw = p.instructions_for("read_write", "WIKI_TOKEN");
    assert!(rw.contains("read and write"), "{rw}");
}

#[test]
fn a_service_whose_tokens_carry_their_own_permissions_may_have_one_scope_that_writes() {
    // Cloudflare's tokens hold their own permissions: there is no read-only
    // scope to recommend, so the only scope may write.
    let mut p = wiki();
    p.scopes.retain(|s| s.id == "read_write");
    p.default_scope = "read_write".into();
    assert_eq!(p.problems(), Vec::<String>::new());
    // With a read-only scope to pick, the default must still be it.
    let mut p = wiki();
    p.default_scope = "read_write".into();
    assert!(p.problems().join(" ").contains("default_scope"));
}

#[test]
fn a_token_page_off_https_is_refused() {
    let mut p = wiki();
    p.token_page = Some("http://wiki.example.com/tokens".into());
    assert!(p.problems().join(" ").contains("token_page"));
    p.token_page = Some("https://wiki.example.com/tokens".into());
    assert_eq!(p.problems(), Vec::<String>::new());
}

// The web app reads these exact names.
#[test]
fn a_token_connect_takes_an_optional_label_and_tags() {
    use dine_proto::Request;
    let bare: Request = serde_json::from_str(
        r#"{"op":"token_connect","provider":"cloudflare","scope":"token","token":"t"}"#,
    )
    .unwrap();
    let Request::TokenConnect { label, tags, .. } = &bare else {
        panic!()
    };
    assert_eq!((label, tags.len()), (&None, 0));
    assert_eq!(
        serde_json::to_value(&bare).unwrap(),
        serde_json::json!({"op":"token_connect","provider":"cloudflare","scope":"token","token":"t"})
    );
    let full: Request = serde_json::from_str(
        r#"{"op":"token_connect","provider":"cloudflare","scope":"token","token":"t","label":"Deploys","tags":["work"]}"#,
    )
    .unwrap();
    let Request::TokenConnect { label, tags, .. } = full else {
        panic!()
    };
    assert_eq!(label.as_deref(), Some("Deploys"));
    assert_eq!(tags, ["work"]);
}

#[test]
fn a_connection_says_which_accounts_and_zones_it_reaches_and_when_it_expires() {
    use dine_proto::connectors::{ConnectionInfo, Reached};
    let info = ConnectionInfo {
        provider: "cloudflare".into(),
        account: "Example".into(),
        label: "Cloudflare · Example · As the token's permissions allow".into(),
        named: None,
        access: String::new(),
        avatar: None,
        scopes: vec!["token".into()],
        capabilities: vec![],
        needs_reconnect: false,
        accounts: vec![Reached {
            id: "a-1".into(),
            name: "Example".into(),
            account: None,
        }],
        zones: vec![Reached {
            id: "z-1".into(),
            name: "example.com".into(),
            account: Some("a-1".into()),
        }],
        expires: Some(1_900_000_000),
        github: None,
    };
    let v = serde_json::to_value(&info).unwrap();
    assert_eq!(
        v["accounts"],
        serde_json::json!([{"id":"a-1","name":"Example"}])
    );
    assert_eq!(
        v["zones"],
        serde_json::json!([{"id":"z-1","name":"example.com","account":"a-1"}])
    );
    assert_eq!(v["expires"], 1_900_000_000);
    let plain = ConnectionInfo {
        accounts: vec![],
        zones: vec![],
        expires: None,
        ..info
    };
    let v = serde_json::to_value(&plain).unwrap();
    for k in ["accounts", "zones", "expires"] {
        assert!(v.get(k).is_none(), "{k} in {v}");
    }
    let back: ConnectionInfo = serde_json::from_value(v).unwrap();
    assert_eq!(back, plain);
}
