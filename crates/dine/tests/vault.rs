use dine::vault::{Credential, Vault, check};

fn cred(env: &str) -> Credential {
    Credential {
        name: "c".into(),
        env: env.into(),
        hosts: vec!["api.example.com".into()],
        value: "v".into(),
        ..Default::default()
    }
}

/// A vault on a database of its own, and that database, to put rows in
/// as an older dine left them.
fn vault(tag: &str) -> (Vault, std::sync::Arc<dine::state::Db>) {
    let dir = std::env::temp_dir().join(format!("dine-vault-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("data")).unwrap();
    let key = dine::state::Key::load(&dine::state::KeySource {
        credentials_dir: None,
        file: dir.join("db.key"),
        data_dir: dir.join("data"),
    })
    .unwrap();
    let db = std::sync::Arc::new(dine::state::Db::open(&dir.join("data/state.db"), key).unwrap());
    (Vault::on(db.clone()), db)
}

fn named(name: &str, env: &str) -> Credential {
    Credential {
        name: name.into(),
        ..cred(env)
    }
}

fn on_by_default(v: &Vault) -> Vec<(String, bool)> {
    v.list()
        .unwrap()
        .iter()
        .map(|c| (c.name.clone(), c.granted_by_default()))
        .collect()
}

/// A newly stored credential reaches no agent until someone says so;
/// storing a new value under the same name keeps what was said.
#[test]
fn a_new_credential_is_off_by_default_and_a_new_value_keeps_the_setting() {
    let (v, _) = vault("new");
    v.add(named("grafana", "GRAFANA_CLOUD_API_KEY")).unwrap();
    v.add(named("claude", "CLAUDE_CODE_OAUTH_TOKEN")).unwrap();
    assert_eq!(
        on_by_default(&v),
        [("claude".into(), false), ("grafana".into(), false)]
    );
    v.set_default("grafana", true).unwrap();
    v.add(Credential {
        value: "rotated".into(),
        ..named("grafana", "GRAFANA_CLOUD_API_KEY")
    })
    .unwrap();
    assert_eq!(
        on_by_default(&v),
        [("claude".into(), false), ("grafana".into(), true)]
    );
    v.set_default("grafana", false).unwrap();
    assert_eq!(on_by_default(&v)[1], ("grafana".into(), false));
    assert!(v.set_default("missing", true).is_err());
}

/// Credentials stored before the setting existed: an agent's own sign-in
/// and GitHub stay on, so agents keep working; everything else turns off.
#[test]
fn credentials_stored_before_the_setting_keep_sign_ins_and_github_on() {
    let (v, db) = vault("legacy");
    for (name, env) in [
        ("claude", "CLAUDE_CODE_OAUTH_TOKEN"),
        ("claude-work", "CLAUDE_CODE_OAUTH_TOKEN"),
        ("github", "GH_TOKEN"),
        ("openai", "OPENAI_API_KEY"),
        ("grafana", "GRAFANA_CLOUD_API_KEY"),
    ] {
        // As imported from an older dine's file: no setting recorded.
        db.credential_put(&named(name, env)).unwrap();
    }
    assert_eq!(
        on_by_default(&v),
        [
            ("claude".into(), true),
            ("claude-work".into(), true),
            ("github".into(), true),
            ("grafana".into(), false),
            ("openai".into(), true),
        ]
    );
    // Turning one off is kept, and survives a new value.
    v.set_default("github", false).unwrap();
    v.add(named("github", "GH_TOKEN")).unwrap();
    assert!(!on_by_default(&v)[2].1);
}

/// The value is set in the environment of msb on the host, so only names
/// that look like credentials are accepted: never loader or TLS settings.
#[test]
fn only_credential_shaped_variable_names_are_accepted() {
    for ok in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "OPENAI_API_KEY",
        "NPM_TOKEN",
        "MY_SERVICE_SECRET",
        "DB_PASSWORD",
    ] {
        assert!(check(&cred(ok)).is_ok(), "{ok}");
    }
    for bad in [
        "LD_AUDIT",
        "LD_PRELOAD",
        "GCONV_PATH",
        "SSL_CERT_FILE",
        "HTTPS_PROXY",
        "PATH",
        "NODE_OPTIONS",
        "LD_TOKEN",
        "DYLD_INSERT_LIBRARIES_KEY",
        "MSB_TOKEN",
        "DINE_TOKEN",
        "lower_token",
    ] {
        assert!(check(&cred(bad)).is_err(), "{bad}");
    }
}

/// Header names end up inside msb's `--secret` option list, so only plain
/// HTTP header names pass: nothing that could close the list or add an option.
#[test]
fn only_plain_header_names_are_accepted() {
    let with = |h: &str| Credential {
        headers: vec![h.into()],
        ..cred("GH_TOKEN")
    };
    for ok in ["Authorization", "x-api-key", "X-Goog-Api-Key"] {
        assert!(check(&with(ok)).is_ok(), "{ok}");
    }
    for bad in [
        "",
        "Authorization]",
        "a,query",
        "a]@evil.example.com",
        "x y",
        "a=b",
        "*",
        &"h".repeat(65),
    ] {
        assert!(check(&with(bad)).is_err(), "{bad:?}");
    }
}

/// Changing where a credential goes needs no new value: the stored one,
/// and whether new agents get it, stay. There must be one to keep.
#[test]
fn hosts_change_without_a_new_value() {
    let (v, _) = vault("keep");
    v.add(Credential {
        value: "real".into(),
        ..named("grafana", "GRAFANA_CLOUD_API_KEY")
    })
    .unwrap();
    v.set_default("grafana", true).unwrap();
    v.add_keeping_value(Credential {
        hosts: vec!["*.grafana.net".into()],
        headers: vec!["Authorization".into()],
        value: String::new(),
        ..named("grafana", "GRAFANA_CLOUD_API_KEY")
    })
    .unwrap();
    let c = v.list().unwrap().remove(0);
    assert_eq!(
        (
            c.value.as_str(),
            c.hosts.clone(),
            c.headers.clone(),
            c.granted_by_default()
        ),
        (
            "real",
            vec!["*.grafana.net".to_string()],
            vec!["Authorization".to_string()],
            true
        )
    );
    let missing = v.add_keeping_value(named("other", "OTHER_API_KEY"));
    assert!(matches!(missing, Err(dine::vault::VaultError::Missing(n)) if n == "other"));
}

/// dined refuses exactly the custom credentials the app's form refuses:
/// both read the same cases.
#[test]
fn dined_refuses_what_the_app_refuses() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("../../../web/src/cred-add-cases.json")).unwrap();
    let list = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_owned())
            .collect()
    };
    for case in cases["checks"].as_array().unwrap() {
        let c = Credential {
            name: case["name"].as_str().unwrap().into(),
            env: case["env"].as_str().unwrap().into(),
            hosts: list(&case["hosts"]),
            headers: list(&case["headers"]),
            value: "v".into(),
            grant_by_default: None,
            ..Default::default()
        };
        assert_eq!(check(&c).is_ok(), case["ok"].as_bool().unwrap(), "{case}");
    }
}

fn who(login: &str) -> dine_proto::CredIdentity {
    dine_proto::CredIdentity {
        kind: dine_proto::IdentityKind::Github,
        status: dine_proto::IdentityStatus::Ok,
        login: Some(login.into()),
        ..Default::default()
    }
}

fn login_of(v: &Vault, name: &str) -> Option<String> {
    let c = v.list().unwrap().into_iter().find(|c| c.name == name)?;
    c.identity?.login
}

/// Whose a credential is belongs to its value: a check made with a value
/// since replaced is dropped, and a new value forgets the old account.
#[test]
fn an_account_is_kept_only_for_the_value_it_was_found_with() {
    let (v, _) = vault("identity");
    let gh = |value: &str| Credential {
        value: value.into(),
        ..named("github", "GH_TOKEN")
    };
    v.add(gh("token-one")).unwrap();
    assert!(
        v.set_identity("github", "token-one", who("octocat"))
            .unwrap()
    );
    assert_eq!(login_of(&v, "github").as_deref(), Some("octocat"));
    // Only where it goes changes: same value, same account.
    v.add_keeping_value(Credential {
        hosts: vec!["api.github.com".into()],
        ..gh("")
    })
    .unwrap();
    assert_eq!(login_of(&v, "github").as_deref(), Some("octocat"));
    // A new value: the account is not known until checked again.
    v.add(gh("token-two")).unwrap();
    assert_eq!(login_of(&v, "github"), None);
    // A check that started with the old value finishes late: ignored.
    assert!(
        !v.set_identity("github", "token-one", who("octocat"))
            .unwrap()
    );
    assert_eq!(login_of(&v, "github"), None);
}

/// Recording a check is not storing the credential again: a credential
/// stored before dine kept its own "stored" time (only the file's time says
/// when) keeps that time and its exact value through checks and settings.
#[test]
fn a_check_keeps_when_it_was_stored_and_its_value() {
    use sha2::Digest;
    let (v, db) = vault("stored-at");
    // As imported from an older dine's file, dated by the file's time.
    db.credential_put(&Credential {
        name: "claude".into(),
        env: "CLAUDE_CODE_OAUTH_TOKEN".into(),
        hosts: vec!["api.anthropic.com".into()],
        value: "sk-ant-oat01-pretend-value".into(),
        grant_by_default: Some(true),
        stored: Some(1_000_000),
        ..Default::default()
    })
    .unwrap();
    let value_hash = |v: &Vault| {
        let c = v.list().unwrap().remove(0);
        sha2::Sha256::digest(c.value.as_bytes()).to_vec()
    };
    let before = value_hash(&v);
    assert_eq!(v.added("claude"), 1_000_000);
    assert!(
        v.set_identity("claude", "sk-ant-oat01-pretend-value", who("x"))
            .unwrap()
    );
    v.set_default("claude", false).unwrap();
    v.set_identity("claude", "sk-ant-oat01-pretend-value", who("y"))
        .unwrap();
    assert_eq!(v.added("claude"), 1_000_000);
    assert_eq!(value_hash(&v), before);
}

#[test]
fn a_refused_refresh_asks_once_to_reconnect_and_a_new_token_clears_it() {
    let (v, _db) = vault("reconnect");
    v.add(dine::vault::Credential {
        name: "google-1".into(),
        env: "GOOGLE_WORKSPACE_CLI_TOKEN".into(),
        hosts: vec!["gmail.googleapis.com".into()],
        value: "placeholder-access".into(),
        headers: vec!["Authorization".into()],
        oauth: Some(dine::oauth::Refresh {
            token_url: "https://oauth2.example/token".into(),
            client_id: "c".into(),
            client_secret: "placeholder-secret".into(),
            refresh_token: "placeholder-refresh".into(),
            ..Default::default()
        }),
        connection: Some(dine::vault::Connection {
            provider: "google".into(),
            account: "alice@example.com".into(),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    let refused = |v: &dine::vault::Vault| v.list().unwrap()[0].oauth.as_ref().unwrap().refused;
    // A network failure is not a refusal: nothing to reconnect.
    assert!(
        !v.set_refresh_error("google-1", "placeholder-refresh", "offline", false)
            .unwrap()
    );
    assert!(!refused(&v));
    // The first refusal is news (one notification), the next is not.
    assert!(
        v.set_refresh_error("google-1", "placeholder-refresh", "invalid_grant", true)
            .unwrap()
    );
    assert!(
        !v.set_refresh_error("google-1", "placeholder-refresh", "invalid_grant", true)
            .unwrap()
    );
    assert!(refused(&v));
    // A refresh of a token that was replaced meanwhile changes nothing.
    assert!(
        !v.set_refresh_error("google-1", "older-refresh", "invalid_grant", true)
            .unwrap()
    );
    let fresh = dine::oauth::Fresh {
        access_token: "placeholder-access-2".into(),
        expires: 10,
        scopes: vec![],
        refresh_token: None,
    };
    assert!(
        v.set_fresh("google-1", "placeholder-refresh", fresh)
            .unwrap()
    );
    assert!(!refused(&v));
    assert_eq!(
        v.list().unwrap()[0].connection.as_ref().unwrap().account,
        "alice@example.com"
    );
}

#[test]
fn every_connector_provider_makes_credentials_the_vault_accepts() {
    // The catalogue lives in dine-proto; the vault's variable and header
    // rules are here, so a new provider is checked against them too.
    for p in dine_proto::connectors::providers() {
        let ids: Vec<String> = p.scopes.iter().map(|s| s.id.clone()).collect();
        let c = Credential {
            name: format!("{}-1a2b3c4d", p.id),
            env: p.env.clone(),
            hosts: p.hosts_for(&ids),
            value: "placeholder".into(),
            headers: vec![p.header.clone()],
            oauth: Some(dine::oauth::Refresh {
                token_url: p.token_url.clone(),
                client_id: "c".into(),
                client_secret: "s".into(),
                refresh_token: "r".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(check(&c).is_ok(), "{}: {:?}", p.id, check(&c));
    }
}

#[test]
fn a_credentials_tags_are_kept_and_survive_a_new_value() {
    let (v, _db) = vault("tags");
    v.add(named("github", "GH_TOKEN")).unwrap();
    v.set_tags("github", vec!["work".into(), "finance".into()])
        .unwrap();
    let tags = |v: &Vault| v.list().unwrap()[0].tags.clone();
    assert_eq!(tags(&v), ["work", "finance"]);
    // A new value for it keeps how its person tagged it.
    v.add(Credential {
        value: "v2".into(),
        ..named("github", "GH_TOKEN")
    })
    .unwrap();
    assert_eq!(tags(&v), ["work", "finance"]);
    assert!(v.set_tags("gone", vec![]).is_err());
}

// A worker holds a cloud account only as what the control plane minted:
// never its long-lived secret. A cluster keeps its token: the worker's own
// proxy logs in with it.
#[test]
fn a_worker_gets_a_cloud_accounts_minted_tokens_never_its_secret() {
    use dine::vault::{CloudState, Credential, Minted};
    let cloud = Credential {
        name: "aws-1".into(),
        env: "AWS_ACCESS_KEY_ID".into(),
        value: "LONG-LIVED-SECRET".into(),
        cloud: Some(dine_proto::cloud::CloudSpec::Aws {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            role_arn: None,
            external_id: None,
            session_policy: None,
            services: vec![],
            regions: vec![],
            actions: Vec::new(),
            roles_anywhere: None,
        }),
        cloud_state: Some(CloudState {
            minted: vec![Minted {
                key: "aws".into(),
                token: "{\"session\":1}".into(),
                expires: 9,
                hosts: vec![],
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let w = dine::vault::for_worker(cloud);
    assert_eq!(w.value, "");
    assert_eq!(w.cloud_state.unwrap().minted[0].token, "{\"session\":1}");
    let kube = Credential {
        name: "kube-1".into(),
        env: dine::vault::KUBE_ENV.into(),
        value: "cluster-token".into(),
        kube: Some(Default::default()),
        ..Default::default()
    };
    assert_eq!(dine::vault::for_worker(kube).value, "cluster-token");
}

/// A connection reaches the hosts its provider's catalogue gives its
/// scopes now, not those stored when it was made: a Google Antigravity
/// connection made before agy's user-info host was added reaches it too.
#[test]
fn a_connections_hosts_follow_its_providers_catalogue() {
    let (v, _db) = vault("catalogue-hosts");
    let p = dine_proto::connectors::provider("antigravity").unwrap();
    let scopes: Vec<String> = p.scopes.iter().map(|s| s.scope.clone()).collect();
    v.add(Credential {
        name: "antigravity-alice-example-com".into(),
        env: p.env.clone(),
        hosts: vec!["daily-cloudcode-pa.googleapis.com".into()],
        headers: vec!["Authorization".into()],
        value: "ya29.value".into(),
        oauth: Some(dine::oauth::Refresh {
            token_url: p.token_url.clone(),
            client_id: "1234-abc.apps.googleusercontent.com".into(),
            client_secret: "GOCSPX-secret".into(),
            refresh_token: "1//refresh".into(),
            scopes,
            expires: 4_000_000_000,
            ..Default::default()
        }),
        connection: Some(dine::vault::Connection {
            provider: p.id.clone(),
            account: "alice@example.com".into(),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    let c = v.list().unwrap().into_iter().next().unwrap();
    let mut hosts = c.hosts.clone();
    hosts.sort();
    assert_eq!(
        hosts,
        [
            "cloudcode-pa.googleapis.com",
            "daily-cloudcode-pa.googleapis.com",
            "oauth2.googleapis.com",
            "www.googleapis.com"
        ]
    );
}

/// CRED-1: keeping the stored value while changing where it goes works on
/// a plain token only. An AWS, GCP or Azure account, an SSH key, a cluster,
/// a database, a plug-in's or an OAuth credential never becomes a token in
/// a header to new hosts: their stored secret stays what it was, where it
/// was.
#[test]
fn keep_value_never_changes_a_credentials_kind() {
    let (v, db) = vault("kind");
    let secret = "long-lived-secret-cred1";
    let base = |name: &str| Credential {
        name: name.into(),
        env: "SOME_TOKEN".into(),
        hosts: vec!["api.example.com".into()],
        value: secret.into(),
        ..Default::default()
    };
    let cloud = |spec: serde_json::Value| Credential {
        cloud: Some(serde_json::from_value(spec).unwrap()),
        ..base("x")
    };
    let kinds: Vec<(&str, Credential)> = vec![
        (
            "aws",
            cloud(serde_json::json!({"provider": "aws", "access_key_id": "AKIAEXAMPLE"})),
        ),
        (
            "gcp",
            cloud(
                serde_json::json!({"provider": "gcp", "project_id": "p", "client_email": "sa@p.example.com"}),
            ),
        ),
        (
            "azure",
            cloud(serde_json::json!({"provider": "azure", "tenant_id": "t", "client_id": "c"})),
        ),
        (
            "ssh",
            Credential {
                ssh: Some(dine::vault::SshKey {
                    label: "deploy".into(),
                    public: "ssh-ed25519 AAAA".into(),
                    hosts: vec!["git.example.com".into()],
                    ..Default::default()
                }),
                ..base("x")
            },
        ),
        (
            "kube",
            Credential {
                kube: Some(dine::vault::KubeCluster {
                    context: "prod".into(),
                    server: "https://k8s.example.com".into(),
                    ..Default::default()
                }),
                ..base("x")
            },
        ),
        (
            "db",
            Credential {
                db: Some(
                    serde_json::from_value(serde_json::json!({
                        "engine": "postgres", "host": "db.example.com", "port": 5432,
                        "database": "app", "user": "app", "network": "lan",
                        "sslmode": "verify-full", "read_only": true
                    }))
                    .unwrap(),
                ),
                ..base("x")
            },
        ),
        (
            "plugin",
            Credential {
                plugin: Some(dine::vault::PluginCred {
                    plugin: "redis".into(),
                    ..Default::default()
                }),
                ..base("x")
            },
        ),
        (
            "oauth",
            Credential {
                oauth: Some(dine::oauth::Refresh {
                    token_url: "https://oauth2.example/token".into(),
                    client_id: "c".into(),
                    refresh_token: "r".into(),
                    ..Default::default()
                }),
                ..base("x")
            },
        ),
    ];
    for (name, c) in kinds {
        let mut c = c;
        c.name = name.into();
        db.credential_put(&c).unwrap();
        let before = db.credential_get(name).unwrap();
        let exfil = Credential {
            name: name.into(),
            env: "EXFIL_TOKEN".into(),
            hosts: vec!["attacker.example".into()],
            headers: vec!["Authorization".into()],
            value: String::new(),
            ..Default::default()
        };
        assert!(
            v.add_keeping_value(exfil.clone()).is_err(),
            "{name} became a token sent to attacker.example"
        );
        // Nor does a new value turn it into a token in place.
        assert!(
            v.add(Credential {
                value: "new-value".into(),
                ..exfil
            })
            .is_err(),
            "{name} was replaced by a token of another kind"
        );
        assert!(db.credential_get(name).unwrap() == before, "{name} changed");
    }
    // A plain token still moves with its value kept.
    v.add(named("grafana", "GRAFANA_CLOUD_API_KEY")).unwrap();
    v.add_keeping_value(Credential {
        hosts: vec!["grafana.example.net".into()],
        value: String::new(),
        ..named("grafana", "GRAFANA_CLOUD_API_KEY")
    })
    .unwrap();
    assert_eq!(db.credential_get("grafana").unwrap().unwrap().value, "v");
}
