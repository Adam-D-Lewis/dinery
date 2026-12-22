use crate::common;

use dine::policy::{
    PolicyError, Reach, apply, credential_hosts, lan_addrs, restore_args, secret_args,
};
use dine::vault::Credential;
use dine_proto::{Policy, PolicyChange};

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn net(p: &Policy) -> Vec<String> {
    net_with(p, &[])
}

fn net_with(p: &Policy, lan: &[std::net::IpAddr]) -> Vec<String> {
    let a = restore_args(
        p,
        &Reach {
            lan: lan.to_vec(),
            ..Default::default()
        },
    );
    let i = a
        .iter()
        .position(|x| x.starts_with("--net"))
        .unwrap_or(a.len());
    let rules: Vec<String> = a[i..].iter().take_while(|x| *x != "-v").cloned().collect();
    without_fixed(&rules)
}

/// The rules every sandbox gets first (the host and the cloud host
/// services denied), left out so a test shows its own; checked by
/// `every_sandbox_is_denied_the_host_its_addresses_and_host_services_first`.
fn without_fixed(rules: &[String]) -> Vec<String> {
    let fixed: Vec<String> = std::iter::once("deny@host".to_string())
        .chain(
            dine::addrs::HOST_SERVICES
                .iter()
                .chain(dine::addrs::NEVER)
                .filter(|c| !c.starts_with("64:ff9b:"))
                .map(|c| format!("deny@{}", dine::addrs::Cidr::parse(c).unwrap().rule())),
        )
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < rules.len() {
        if rules[i] == "--net-rule" && rules.get(i + 1).is_some_and(|r| fixed.contains(r)) {
            i += 2;
        } else {
            out.push(rules[i].clone());
            i += 1;
        }
    }
    out
}

#[test]
fn the_default_policy_is_public_internet_with_default_resources() {
    let p = Policy::default();
    assert_eq!(
        without_fixed(&restore_args(&p, &Reach::default())),
        s(&[
            "-c",
            "2",
            "-m",
            "1024M",
            "--net-default",
            "deny",
            "--net-rule",
            "allow@dns",
            "--net-rule",
            "allow@public"
        ])
    );
}

#[test]
fn denying_a_host_keeps_the_rest_of_the_internet_and_dns() {
    let p = apply(
        &Policy::default(),
        &PolicyChange::NetDeny {
            host: "Example.com".into(),
        },
    )
    .unwrap();
    assert_eq!(
        net(&p),
        s(&[
            "--net-default",
            "deny",
            "--net-rule",
            "allow@dns",
            "--net-rule",
            "deny@example.com",
            "--net-rule",
            "allow@public"
        ])
    );
}

#[test]
fn an_allowlist_drops_the_public_internet() {
    let p = apply(
        &Policy::default(),
        &PolicyChange::NetOnly {
            hosts: s(&["github.com", "*.npmjs.org"]),
        },
    )
    .unwrap();
    assert_eq!(
        net(&p),
        s(&[
            "--net-default",
            "deny",
            "--net-rule",
            "allow@dns",
            "--net-rule",
            "allow@github.com",
            "--net-rule",
            "allow@*.npmjs.org"
        ])
    );
    let p = apply(
        &p,
        &PolicyChange::NetAllow {
            host: "pypi.org".into(),
        },
    )
    .unwrap();
    assert!(net(&p).contains(&"allow@pypi.org".to_string()));
    assert!(!net(&p).contains(&"allow@public".to_string()));
    let reset = apply(&p, &PolicyChange::NetReset).unwrap();
    assert_eq!(net(&reset), net(&Policy::default()));
}

#[test]
fn hosts_cannot_smuggle_rules_or_name_groups() {
    for host in [
        "a.com,allow@private",
        "evil@example.com",
        "*.com",
        "",
        "a b.com",
        "private",
        "public",
        "localhost",
        "a..com",
        "-a.com",
        "a.com:443",
        "dns",
        "10.0.0.0/8,1.1.1.1",
        "*.*.com",
        "a/b.com",
    ] {
        let r = apply(
            &Policy::default(),
            &PolicyChange::NetDeny { host: host.into() },
        );
        assert!(
            matches!(r, Err(PolicyError::BadHost(_))),
            "{host:?} accepted"
        );
    }
    for host in [
        "1.2.3.4",
        "10.0.0.0/24",
        "2001:db8::1",
        "sub.example.co.uk",
        "*.example.com",
    ] {
        assert!(
            apply(
                &Policy::default(),
                &PolicyChange::NetAllow { host: host.into() }
            )
            .is_ok(),
            "{host:?} refused"
        );
    }
}

#[test]
fn mounts_become_volume_flags_and_bad_paths_are_refused() {
    let p = apply(
        &Policy::default(),
        &PolicyChange::Mount {
            host: "/srv/data".into(),
            guest: "/mnt/data".into(),
            read_only: true,
        },
    )
    .unwrap();
    let p = apply(
        &p,
        &PolicyChange::Mount {
            host: "/srv/cache".into(),
            guest: "/workspace/cache".into(),
            read_only: false,
        },
    )
    .unwrap();
    let a = restore_args(&p, &Reach::default());
    assert!(
        a.windows(2).any(|w| w == ["-v", "/srv/data:/mnt/data:ro"]),
        "{a:?}"
    );
    assert!(
        a.windows(2)
            .any(|w| w == ["-v", "/srv/cache:/workspace/cache"]),
        "{a:?}"
    );
    let p = apply(
        &p,
        &PolicyChange::Unmount {
            guest: "/mnt/data".into(),
        },
    )
    .unwrap();
    assert!(
        !restore_args(&p, &Reach::default())
            .iter()
            .any(|x| x.contains("/mnt/data"))
    );

    for (host, guest) in [
        ("srv", "/mnt/x"),
        ("/srv/a:b", "/mnt/x"),
        ("/srv/a,b", "/mnt/x"),
        ("/srv/../etc", "/mnt/x"),
        ("/srv", "mnt"),
        ("/srv", "/"),
        ("/srv", "/etc"),
        ("/srv", "/usr/bin"),
        ("/srv", "/proc/x"),
        ("/srv", "/run/dine"),
        ("/srv", "/home/dine"),
        ("/srv", "/mnt/x:ro"),
        ("/", "/mnt/x"),
    ] {
        let r = apply(
            &Policy::default(),
            &PolicyChange::Mount {
                host: host.into(),
                guest: guest.into(),
                read_only: false,
            },
        );
        assert!(
            matches!(r, Err(PolicyError::BadMount(_))),
            "{host} -> {guest} accepted"
        );
    }
}

#[test]
fn resources_are_bounded() {
    let p = apply(
        &Policy::default(),
        &PolicyChange::Resources {
            cpus: Some(4),
            memory_mib: Some(2048),
        },
    )
    .unwrap();
    assert_eq!(
        &restore_args(&p, &Reach::default())[..4],
        &s(&["-c", "4", "-m", "2048M"])[..]
    );
    assert!(
        apply(
            &Policy::default(),
            &PolicyChange::Resources {
                cpus: Some(0),
                memory_mib: None
            }
        )
        .is_err()
    );
    assert!(
        apply(
            &Policy::default(),
            &PolicyChange::Resources {
                cpus: None,
                memory_mib: Some(64)
            }
        )
        .is_err()
    );
}

fn cred(name: &str, env: &str, hosts: &[&str]) -> Credential {
    Credential {
        name: name.into(),
        env: env.into(),
        hosts: s(hosts),
        value: format!("value-of-{name}"),
        headers: vec![],
        grant_by_default: None,
        ..Default::default()
    }
}

fn set(c: Credential, on: bool) -> Credential {
    Credential {
        grant_by_default: Some(on),
        ..c
    }
}

/// With no list chosen, a sandbox gets only the credentials set to be
/// granted by default, one account per variable among those.
#[test]
fn by_default_a_sandbox_gets_only_credentials_set_on() {
    use dine::policy::default_credentials;
    let vault = vec![
        set(
            cred("claude", "CLAUDE_CODE_OAUTH_TOKEN", &["api.anthropic.com"]),
            false,
        ),
        set(
            cred(
                "claude-work",
                "CLAUDE_CODE_OAUTH_TOKEN",
                &["api.anthropic.com"],
            ),
            true,
        ),
        set(
            cred("grafana", "GRAFANA_CLOUD_API_KEY", &["grafana.example.com"]),
            false,
        ),
        set(cred("github", "GH_TOKEN", &["github.com"]), true),
    ];
    let d = default_credentials(&vault, &[]);
    assert_eq!(d.granted, s(&["claude-work", "github"]));
    assert!(d.notes.is_empty(), "{:?}", d.notes);
    let none_on: Vec<_> = vault.iter().cloned().map(|c| set(c, false)).collect();
    assert!(default_credentials(&none_on, &[]).granted.is_empty());
}

/// The agent's own model sign-in, picked as a sandbox with no list chosen
/// gets it, and nothing else: a handoff approved without the person's
/// default credentials still has an agent that can work.
#[test]
fn the_sign_in_alone_is_the_one_the_defaults_would_give() {
    use dine::policy::sign_in_credentials;
    let vault = vec![
        set(
            cred("claude", "CLAUDE_CODE_OAUTH_TOKEN", &["api.anthropic.com"]),
            true,
        ),
        set(
            cred(
                "claude-work",
                "CLAUDE_CODE_OAUTH_TOKEN",
                &["api.anthropic.com"],
            ),
            true,
        ),
        set(cred("github", "GH_TOKEN", &["github.com"]), true),
        set(cred("openai", "OPENAI_API_KEY", &["api.openai.com"]), true),
    ];
    // The account named like its preset wins; GitHub and other agents'
    // sign-ins stay out.
    assert_eq!(sign_in_credentials(&vault, &["claude"]), s(&["claude"]));
    // One that is off by default is not given here either.
    let off: Vec<_> = vault.iter().cloned().map(|c| set(c, false)).collect();
    assert!(sign_in_credentials(&off, &["claude"]).is_empty());
    // A command line signs in to nothing.
    assert!(sign_in_credentials(&vault, &[]).is_empty());
}

/// An agent whose own sign-in is off by default still starts, but its
/// starter is told why it may not sign in and how to fix it.
#[test]
fn a_default_without_the_agents_own_sign_in_says_so() {
    use dine::policy::default_credentials;
    let vault = vec![
        set(
            cred("claude", "CLAUDE_CODE_OAUTH_TOKEN", &["api.anthropic.com"]),
            false,
        ),
        set(cred("github", "GH_TOKEN", &["github.com"]), true),
    ];
    let d = default_credentials(&vault, &["claude"]);
    assert_eq!(d.granted, s(&["github"]));
    assert_eq!(
        d.notes,
        s(&[
            "The agent signs in with claude, which new agents do not get by default; it may not sign in. Grant it with --cred claude, or turn it on with: dine cred default claude on"
        ])
    );
    // Nothing to say when it is on, or when no such credential is stored.
    let on = vec![set(vault[0].clone(), true)];
    assert!(default_credentials(&on, &["claude"]).notes.is_empty());
    assert!(
        default_credentials(&vault[1..], &["claude"])
            .notes
            .is_empty()
    );
}

/// What msb 0.7.15 makes of dine's flags. `--secret NAME[:OPTIONS]@HOSTS`
/// puts `NAME=$MSB_NAME` in the guest and, on the way out, swaps
/// `$MSB_NAME` for the host's value of NAME; `--env KEY=VALUE` sets KEY in
/// the guest. msb swaps one secret after another as plain text
/// (engine/secrets/handler.rs), which this replays.
struct Msb {
    guest: Vec<(String, String)>,
    /// (placeholder, real value, `[:OPTIONS]@HOSTS`), in flag order.
    secrets: Vec<(String, String, String)>,
}

impl Msb {
    fn new(args: &[String], env: &[(String, String)]) -> Msb {
        let mut m = Msb {
            guest: vec![],
            secrets: vec![],
        };
        for pair in args.chunks(2) {
            match pair[0].as_str() {
                "--secret" => {
                    let at = pair[1].find([':', '@']).unwrap();
                    let (name, binding) = pair[1].split_at(at);
                    let placeholder = format!("$MSB_{name}");
                    let value = env.iter().find(|(k, _)| k == name);
                    let value = value.unwrap_or_else(|| panic!("no value for {name}"));
                    m.guest.push((name.into(), placeholder.clone()));
                    m.secrets
                        .push((placeholder, value.1.clone(), binding.into()));
                }
                "--env" => {
                    let (k, v) = pair[1].split_once('=').unwrap();
                    m.guest.push((k.into(), v.into()));
                }
                other => panic!("unexpected flag {other}"),
            }
        }
        m
    }

    fn guest(&self, var: &str) -> Option<&str> {
        let found = self.guest.iter().rev().find(|(k, _)| k == var);
        found.map(|(_, v)| v.as_str())
    }

    /// What reaches an allowed host when the guest sends `text`.
    fn sends(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for (placeholder, value, _) in &self.secrets {
            out = out.replace(placeholder, value);
        }
        out
    }

    /// The real value behind a guest variable, and where it may go.
    fn real(&self, var: &str) -> (String, &str) {
        let placeholder = self.guest(var).unwrap_or_else(|| panic!("{var} unset"));
        let s = self.secrets.iter().find(|s| s.0 == placeholder).unwrap();
        (self.sends(placeholder), s.2.as_str())
    }
}

/// A real value goes only into its credential's own header, never any
/// header: GitHub, among others, quotes a bad header's value back in its
/// answer, so a token swapped into `X-GitHub-Api-Version` reached the
/// sandbox. A credential saved with no header takes its kind's, or
/// Authorization.
#[test]
fn a_real_value_never_goes_into_just_any_header() {
    let vault = vec![
        cred("github-work", "GH_TOKEN", &["github.com", "api.github.com"]),
        cred("acme", "ACME_TOKEN", &["api.example.com"]),
    ];
    let mut p = Policy::default();
    for c in ["github-work", "acme"] {
        p = apply(
            &p,
            &PolicyChange::Grant {
                credential: c.into(),
            },
        )
        .unwrap();
    }
    let (args, env) = secret_args(&p, &vault).unwrap();
    assert!(!args.iter().any(|a| a.contains("headers=*")), "{args:?}");
    let msb = Msb::new(&args, &env);
    assert_eq!(
        msb.real("GH_TOKEN").1,
        ":headers=[Authorization],passthrough=*@github.com,api.github.com"
    );
    assert_eq!(
        msb.real("ACME_TOKEN").1,
        ":headers=[Authorization],passthrough=*@api.example.com"
    );
}

#[test]
fn granted_credentials_become_placeholder_secrets_bound_to_their_hosts() {
    let vault = vec![
        cred("github-work", "GH_TOKEN", &["github.com", "api.github.com"]),
        cred("anthropic", "ANTHROPIC_API_KEY", &["api.anthropic.com"]),
    ];
    let p = apply(
        &Policy::default(),
        &PolicyChange::Grant {
            credential: "github-work".into(),
        },
    )
    .unwrap();
    let p = apply(
        &p,
        &PolicyChange::Grant {
            credential: "anthropic".into(),
        },
    )
    .unwrap();
    let (args, env) = secret_args(&p, &vault).unwrap();
    let msb = Msb::new(&args, &env);
    assert_eq!(
        msb.real("GH_TOKEN"),
        (
            "value-of-github-work".into(),
            ":headers=[Authorization],passthrough=*@github.com,api.github.com"
        )
    );
    assert_eq!(
        msb.real("ANTHROPIC_API_KEY"),
        (
            "value-of-anthropic".into(),
            ":headers=[x-api-key],passthrough=*@api.anthropic.com"
        )
    );
    // The guest only ever holds placeholders.
    assert!(msb.guest.iter().all(|(_, v)| v.starts_with("$MSB_")));

    let revoked = apply(
        &p,
        &PolicyChange::Revoke {
            credential: "github-work".into(),
        },
    )
    .unwrap();
    let (args, env) = secret_args(&revoked, &vault).unwrap();
    let msb = Msb::new(&args, &env);
    assert_eq!(msb.guest("GH_TOKEN"), None);
    assert_eq!(msb.real("ANTHROPIC_API_KEY").0, "value-of-anthropic");
}

#[test]
fn an_ssh_key_never_becomes_an_msb_secret() {
    let key = dine::ssh_key::PrivateKey::generate();
    let ssh = |name: &str| Credential {
        name: name.into(),
        env: dine::vault::SSH_ENV.into(),
        value: key.to_value(),
        ssh: Some(dine::vault::SshKey {
            public: key.public_line(""),
            hosts: s(&["lab.example.com"]),
            ..Default::default()
        }),
        ..Default::default()
    };
    // Two keys share the variable without conflict: neither goes to msb.
    let vault = vec![
        ssh("lab"),
        ssh("nas"),
        cred("anthropic", "ANTHROPIC_API_KEY", &["api.anthropic.com"]),
    ];
    let mut p = Policy::default();
    for c in ["lab", "nas", "anthropic"] {
        p = apply(
            &p,
            &PolicyChange::Grant {
                credential: c.into(),
            },
        )
        .unwrap();
    }
    let (args, env) = secret_args(&p, &vault).unwrap();
    assert!(
        env.iter().all(|(_, v)| *v != key.to_value()),
        "{:?}",
        env.iter().map(|e| &e.0).collect::<Vec<_>>()
    );
    assert!(!args.iter().any(|a| a.contains("SSH_AUTH_SOCK")));
    assert_eq!(
        Msb::new(&args, &env).real("ANTHROPIC_API_KEY").0,
        "value-of-anthropic"
    );
    assert!(credential_hosts(&p, &vault) == ["api.anthropic.com"]);
}

#[test]
fn a_credential_bound_to_headers_is_swapped_only_in_those_headers() {
    let vault = vec![Credential {
        headers: s(&["x-api-key", "Authorization"]),
        ..cred("key", "SOME_API_KEY", &["api.example.com"])
    }];
    let p = apply(
        &Policy::default(),
        &PolicyChange::Grant {
            credential: "key".into(),
        },
    )
    .unwrap();
    let (args, env) = secret_args(&p, &vault).unwrap();
    assert_eq!(
        Msb::new(&args, &env).real("SOME_API_KEY"),
        (
            "value-of-key".into(),
            ":headers=[x-api-key,Authorization],passthrough=*@api.example.com"
        )
    );
}

// msb answers 403 to any request that carries a placeholder to a host
// outside its secret's hosts. An agent's conversation goes to its model's
// host every turn and holds whatever placeholders it ever read, so one read
// of `env` or a file blocked the agent for good. A placeholder is not the
// secret: it may go anywhere unchanged; only the credential's own hosts get
// the real value, in the same headers as before.
#[test]
fn a_placeholder_may_reach_any_host_but_only_its_own_hosts_get_the_value() {
    let vault = vec![
        cred("github-work", "GH_TOKEN", &["github.com", "api.github.com"]),
        Credential {
            headers: s(&["x-api-key"]),
            ..cred("anthropic", "ANTHROPIC_API_KEY", &["api.anthropic.com"])
        },
    ];
    let mut p = Policy::default();
    for c in ["github-work", "anthropic"] {
        p = apply(
            &p,
            &PolicyChange::Grant {
                credential: c.into(),
            },
        )
        .unwrap();
    }
    let (args, env) = secret_args(&p, &vault).unwrap();
    let msb = Msb::new(&args, &env);
    assert_eq!(
        msb.real("GH_TOKEN"),
        (
            "value-of-github-work".into(),
            ":headers=[Authorization],passthrough=*@github.com,api.github.com"
        )
    );
    assert_eq!(
        msb.real("ANTHROPIC_API_KEY"),
        (
            "value-of-anthropic".into(),
            ":headers=[x-api-key],passthrough=*@api.anthropic.com"
        )
    );
}

// Placeholders are `$MSB_<NAME>` and msb swaps them one after another as
// plain text, so a variable whose name starts with another's
// (`GH_TOKEN_X`, `CLAUDE_CODE_OAUTH_TOKEN_REST`) had part of its
// placeholder rewritten by the shorter one's secret.
#[test]
fn no_placeholder_corrupts_another_whatever_the_names() {
    let pairs = [
        ("GH_TOKEN", "GH_TOKEN_X"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN_REST"),
    ];
    for (short, long) in pairs {
        let vault = vec![
            cred("a", short, &["h.example"]),
            cred("b", long, &["h.example"]),
        ];
        for order in [["a", "b"], ["b", "a"]] {
            let mut p = Policy::default();
            for c in order {
                p = apply(
                    &p,
                    &PolicyChange::Grant {
                        credential: c.into(),
                    },
                )
                .unwrap();
            }
            let (args, env) = secret_args(&p, &vault).unwrap();
            let msb = Msb::new(&args, &env);
            let sent = format!(
                "a={} b={}",
                msb.guest(short).unwrap(),
                msb.guest(long).unwrap()
            );
            assert_eq!(
                msb.sends(&sent),
                "a=value-of-a b=value-of-b",
                "{order:?} {args:?}"
            );
        }
    }
}

// Sandboxes made before placeholders got their own names hold
// `--secret <VAR>` and msb reads <VAR> from its environment when it boots
// them, so the real values stay there under those names too.
#[test]
fn older_sandboxes_still_find_each_value_under_its_variable() {
    let vault = vec![cred("github", "GH_TOKEN", &["github.com"])];
    let p = apply(
        &Policy::default(),
        &PolicyChange::Grant {
            credential: "github".into(),
        },
    )
    .unwrap();
    let (_, env) = secret_args(&p, &vault).unwrap();
    assert!(
        env.contains(&("GH_TOKEN".into(), "value-of-github".into())),
        "{env:?}"
    );
}

#[test]
fn two_accounts_for_the_same_variable_cannot_share_a_sandbox() {
    let vault = vec![
        cred("github-work", "GH_TOKEN", &["github.com"]),
        cred("github-home", "GH_TOKEN", &["github.com"]),
    ];
    let p = apply(
        &Policy::default(),
        &PolicyChange::Grant {
            credential: "github-work".into(),
        },
    )
    .unwrap();
    let p = apply(
        &p,
        &PolicyChange::Grant {
            credential: "github-home".into(),
        },
    )
    .unwrap();
    assert!(matches!(
        secret_args(&p, &vault),
        Err(PolicyError::Conflict { .. })
    ));
    // A credential that does not exist is refused when granted...
    assert!(matches!(
        dine::policy::require_held(&["missing".into()], &vault),
        Err(PolicyError::NoCredential(_))
    ));
    // ...while a grant whose value is not here later gives no secret and
    // no error: the sandbox runs without it, keeping the grant.
    let (args, env) = secret_args(
        &apply(
            &Policy::default(),
            &PolicyChange::Grant {
                credential: "missing".into(),
            },
        )
        .unwrap(),
        &vault,
    )
    .unwrap();
    assert!(args.is_empty() && env.is_empty(), "{args:?}");
}

#[test]
fn the_clash_error_names_both_accounts_and_the_variable_in_plain_words() {
    let vault = vec![
        cred(
            "u-0a1b2c3d-claude",
            "CLAUDE_CODE_OAUTH_TOKEN",
            &["api.anthropic.com"],
        ),
        cred(
            "u-0a1b2c3d-claude-work",
            "CLAUDE_CODE_OAUTH_TOKEN",
            &["api.anthropic.com"],
        ),
    ];
    let mut p = Policy::default();
    for n in ["u-0a1b2c3d-claude", "u-0a1b2c3d-claude-work"] {
        p = apply(
            &p,
            &PolicyChange::Grant {
                credential: n.into(),
            },
        )
        .unwrap();
    }
    let msg = secret_args(&p, &vault).unwrap_err().to_string();
    assert!(msg.contains("claude and claude-work"), "{msg}");
    assert!(msg.contains("CLAUDE_CODE_OAUTH_TOKEN"), "{msg}");
    assert!(
        !msg.contains("u-0a1b2c3d"),
        "a person's private prefix stays out: {msg}"
    );
}

#[test]
fn by_default_a_sandbox_gets_one_stored_credential_per_variable_and_says_which() {
    use dine::policy::default_credentials;
    let vault = vec![
        cred("openai", "OPENAI_API_KEY", &["api.openai.com"]),
        cred("github-work", "GH_TOKEN", &["github.com"]),
        cred(
            "claude-work",
            "CLAUDE_CODE_OAUTH_TOKEN",
            &["api.anthropic.com"],
        ),
        cred("claude", "CLAUDE_CODE_OAUTH_TOKEN", &["api.anthropic.com"]),
        cred(
            "aaa-claude",
            "CLAUDE_CODE_OAUTH_TOKEN",
            &["api.anthropic.com"],
        ),
        cred("github-home", "GH_TOKEN", &["github.com"]),
    ];
    let d = default_credentials(&vault, &[]);
    // The one named like the kind wins; with none, the first by name.
    assert_eq!(d.granted, s(&["claude", "github-home", "openai"]));
    let mut p = Policy::default();
    for n in &d.granted {
        p = apply(
            &p,
            &PolicyChange::Grant {
                credential: n.clone(),
            },
        )
        .unwrap();
    }
    assert!(secret_args(&p, &vault).is_ok(), "the default never clashes");
    assert_eq!(
        d.notes,
        s(&[
            "Gave the agent claude for CLAUDE_CODE_OAUTH_TOKEN; aaa-claude, claude-work were left out. Choose with --cred.",
            "Gave the agent github-home for GH_TOKEN; github-work was left out. Choose with --cred.",
        ])
    );
    let none = default_credentials(&[], &[]);
    assert!(none.granted.is_empty() && none.notes.is_empty());
}

#[test]
fn a_default_with_nothing_left_out_says_nothing() {
    let vault = vec![cred(
        "claude",
        "CLAUDE_CODE_OAUTH_TOKEN",
        &["api.anthropic.com"],
    )];
    assert!(
        dine::policy::default_credentials(&vault, &[])
            .notes
            .is_empty()
    );
}

#[test]
fn gvisor_refuses_what_it_cannot_enforce_and_says_why() {
    use dine::policy::gvisor_check;
    let ok = apply(
        &Policy::default(),
        &PolicyChange::Resources {
            cpus: Some(1),
            memory_mib: Some(512),
        },
    )
    .unwrap();
    assert!(gvisor_check(&ok, false).is_ok(), "resources work on gVisor");
    let refused = |change: PolicyChange, words: &str| {
        let p = apply(&Policy::default(), &change).unwrap();
        let err = gvisor_check(&p, false).unwrap_err().to_string();
        assert!(err.contains(words) && err.contains("gVisor"), "{err}");
    };
    refused(
        PolicyChange::Grant {
            credential: "github".into(),
        },
        "credentials",
    );
    refused(
        PolicyChange::Mount {
            host: "/srv/data".into(),
            guest: "/mnt/data".into(),
            read_only: true,
        },
        "host folders",
    );
    refused(
        PolicyChange::NetDeny {
            host: "example.com".into(),
        },
        "network rules",
    );
    refused(
        PolicyChange::NetOnly {
            hosts: vec!["github.com".into()],
        },
        "network rules",
    );
}

#[test]
fn gvisor_with_its_credential_proxy_takes_credentials_and_still_refuses_the_rest() {
    use dine::policy::gvisor_check;
    let with = |change: PolicyChange| {
        let p = apply(&Policy::default(), &change).unwrap();
        gvisor_check(&p, true)
    };
    assert!(
        with(PolicyChange::Grant {
            credential: "github".into()
        })
        .is_ok()
    );
    let err = with(PolicyChange::Mount {
        host: "/srv/data".into(),
        guest: "/mnt/data".into(),
        read_only: true,
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("host folders"), "{err}");
    let err = with(PolicyChange::NetDeny {
        host: "example.com".into(),
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("network rules"), "{err}");
}

#[test]
fn a_gvisor_sandboxs_credentials_become_dine_nets_rules_and_the_guest_gets_placeholders() {
    let vault = vec![Credential {
        headers: s(&["Authorization"]),
        ..cred("github", "GH_TOKEN", &["github.com", "api.github.com"])
    }];
    let p = apply(
        &Policy::default(),
        &PolicyChange::Grant {
            credential: "github".into(),
        },
    )
    .unwrap();
    let n = dine::policy::net_secrets(&p, &vault).unwrap();
    assert_eq!(n.secrets.len(), 1);
    let x = &n.secrets[0];
    assert_eq!(x.value, "value-of-github");
    assert_eq!(x.hosts, s(&["github.com", "api.github.com"]));
    assert_eq!(x.headers, s(&["Authorization"]));
    assert_eq!(x.passthrough, s(&["*"]));
    assert!(
        x.placeholder.starts_with("$MSB_DINE_SECRET_"),
        "{}",
        x.placeholder
    );
    // The guest's variable holds the placeholder, and no variable a value.
    assert!(
        n.env
            .contains(&("GH_TOKEN".to_string(), x.placeholder.clone()))
    );
    assert!(n.env.iter().all(|(_, v)| !v.contains("value-of-")));
    assert!(
        !format!("{n:?}").contains("value-of-"),
        "no value in debug output"
    );
}

#[test]
fn credentials_dine_net_cannot_serve_are_refused_on_gvisor_and_say_why() {
    let key = dine::ssh_key::PrivateKey::generate();
    let vault = vec![
        Credential {
            name: "lab".into(),
            env: dine::vault::SSH_ENV.into(),
            value: key.to_value(),
            ssh: Some(dine::vault::SshKey {
                public: key.public_line(""),
                hosts: s(&["lab.example.com"]),
                ..Default::default()
            }),
            ..Default::default()
        },
        cred("azure-mgmt", "AZURE_TOKEN", &["management.azure.com"]),
        // Its access token is refreshed into running sandboxes, which only
        // msb takes live yet.
        Credential {
            oauth: Some(dine::oauth::Refresh {
                token_url: "https://oauth2.example.com/token".into(),
                client_id: "c-1".into(),
                client_secret: "s-1".into(),
                refresh_token: "r-1".into(),
                scopes: vec![],
                expires: 4_000_000_000,
                ..Default::default()
            }),
            ..cred("mail", "MAIL_TOKEN", &["mail.example.com"])
        },
    ];
    for c in ["lab", "azure-mgmt", "mail"] {
        let p = apply(
            &Policy::default(),
            &PolicyChange::Grant {
                credential: c.into(),
            },
        )
        .unwrap();
        let err = dine::policy::net_secrets(&p, &vault)
            .unwrap_err()
            .to_string();
        assert!(err.contains(c) && err.contains("gVisor"), "{err}");
    }
}

#[test]
fn sprites_refuse_what_they_cannot_enforce_and_say_why() {
    use dine::policy::sprite_check;
    let ok = apply(
        &Policy::default(),
        &PolicyChange::Resources {
            cpus: Some(2),
            memory_mib: Some(4096),
        },
    )
    .unwrap();
    assert!(sprite_check(&ok).is_ok(), "resources work on a Sprite");
    let refused = |change: PolicyChange, words: &str| {
        let p = apply(&Policy::default(), &change).unwrap();
        let err = sprite_check(&p).unwrap_err().to_string();
        assert!(err.contains(words) && err.contains("Fly.io"), "{err}");
    };
    refused(
        PolicyChange::Grant {
            credential: "claude".into(),
        },
        "credentials",
    );
    refused(
        PolicyChange::Mount {
            host: "/srv/data".into(),
            guest: "/mnt/data".into(),
            read_only: true,
        },
        "host folders",
    );
    refused(
        PolicyChange::NetOnly {
            hosts: vec!["github.com".into()],
        },
        "network rules",
    );
}

// The Fly token is dined's own, for making Sprites: a sandbox holding it,
// even as a placeholder, could create, read and delete them.
#[test]
fn the_fly_token_is_never_granted_to_a_sandbox() {
    use dine::sandbox::{Backend, MsbCli};
    let msb = Backend::Msb(MsbCli::with_bin("msb"));
    for name in ["fly", "u-1234abcd-fly"] {
        let p = apply(
            &Policy::default(),
            &PolicyChange::Grant {
                credential: name.into(),
            },
        )
        .unwrap();
        let err = msb.check(&p).unwrap_err().to_string();
        assert!(err.contains("fly") && err.contains("dined"), "{err}");
    }
    let vault = vec![
        set(cred("fly", "FLY_API_TOKEN", &["api.sprites.dev"]), true),
        set(cred("github", "GH_TOKEN", &["api.github.com"]), true),
    ];
    let given = dine::policy::default_credentials(&vault, &[]).granted;
    assert_eq!(given, vec!["github".to_owned()]);
}

// msb drops a DNS answer with a private address unless a rule without
// ports allows that address, so a LAN host is allowed by address, with
// every TCP port but 443 denied before it.
#[test]
fn a_lan_address_is_reachable_on_https_only() {
    let lan: Vec<std::net::IpAddr> = vec!["10.0.0.5".parse().unwrap(), "fd00::5".parse().unwrap()];
    let only_443 = |ip: &str| {
        s(&[
            "--net-rule",
            &format!("deny@{ip}:tcp:1-442"),
            "--net-rule",
            &format!("deny@{ip}:tcp:444-65535"),
            "--net-rule",
            &format!("allow@{ip}:tcp"),
        ])
    };
    let mut want = s(&["--net-default", "deny", "--net-rule", "allow@dns"]);
    want.extend(only_443("10.0.0.5"));
    want.extend(only_443("[fd00::5]"));
    want.extend(s(&["--net-rule", "allow@public"]));
    assert_eq!(net_with(&Policy::default(), &lan), want);

    // What the user denied stays denied: their rules come first.
    let denied = apply(
        &Policy::default(),
        &PolicyChange::NetDeny {
            host: "llama.example.com".into(),
        },
    )
    .unwrap();
    assert_eq!(net_with(&denied, &lan)[5], "deny@llama.example.com");

    // An allowlist is exactly what the user listed.
    let only = apply(
        &Policy::default(),
        &PolicyChange::NetOnly {
            hosts: s(&["github.com"]),
        },
    )
    .unwrap();
    assert_eq!(net_with(&only, &lan), net(&only));
}

// A LAN host that answers with a public address is reachable as part of
// the internet; only private answers get rules, each once.
#[test]
fn only_private_answers_become_lan_addresses() {
    let ip = |v: &str| v.parse::<std::net::IpAddr>().unwrap();
    let got = lan_addrs([
        ip("10.0.0.5"),
        ip("203.0.113.7"),
        ip("10.0.0.2"),
        ip("10.0.0.5"),
        ip("fd00::5"),
        ip("2001:db8::1"),
        ip("127.0.0.1"),
    ]);
    assert_eq!(got, [ip("10.0.0.5"), ip("10.0.0.2"), ip("fd00::5")]);
}

// Pi treats an Anthropic key as a Claude subscription token, and talks to
// the API as Claude Code does, only when the key contains `sk-ant-oat`;
// the placeholder does not. So the sandbox also gets the token's rest
// after its public prefix as its own secret: `sk-ant-oat01-` followed by
// that placeholder must become the real token on the way out.
//
#[test]
fn a_claude_token_also_goes_in_as_its_rest_after_the_public_prefix() {
    let mut c = cred("claude", "CLAUDE_CODE_OAUTH_TOKEN", &["api.anthropic.com"]);
    c.value = "sk-ant-oat01-abc123".into();
    let p = apply(
        &Policy::default(),
        &PolicyChange::Grant {
            credential: "claude".into(),
        },
    )
    .unwrap();
    let (args, env) = secret_args(&p, std::slice::from_ref(&c)).unwrap();
    let msb = Msb::new(&args, &env);
    let rest = msb.guest("REST_OF_CLAUDE_CODE_OAUTH_TOKEN").unwrap();
    assert_eq!(
        msb.sends(&format!("Bearer sk-ant-oat01-{rest}")),
        "Bearer sk-ant-oat01-abc123"
    );
    assert_eq!(
        msb.real("CLAUDE_CODE_OAUTH_TOKEN"),
        (
            "sk-ant-oat01-abc123".into(),
            ":headers=[Authorization],passthrough=*@api.anthropic.com"
        )
    );
    assert_eq!(
        msb.real("REST_OF_CLAUDE_CODE_OAUTH_TOKEN").1,
        ":headers=[Authorization],passthrough=*@api.anthropic.com"
    );

    // A value without the prefix gets no second secret.
    c.value = "something-else".into();
    let (args, env) = secret_args(&p, &[c]).unwrap();
    assert_eq!(
        Msb::new(&args, &env).guest("REST_OF_CLAUDE_CODE_OAUTH_TOKEN"),
        None
    );
}

fn network(allowlist: bool, allow: &[&str], deny: &[&str]) -> dine_proto::Network {
    dine_proto::Network {
        allowlist,
        allow: s(allow),
        deny: s(deny),
    }
}

// The host list the app and the CLI check before sending is the one dined
// enforces: both read the same cases.
#[test]
fn a_host_is_accepted_exactly_when_the_app_accepts_it() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("../../../web/src/net-cases.json")).unwrap();
    for c in cases["hosts"].as_array().unwrap() {
        let host = c["host"].as_str().unwrap();
        let got = apply(
            &Policy::default(),
            &PolicyChange::NetSet {
                network: network(true, &[host], &[]),
            },
        );
        assert_eq!(got.is_ok(), c["ok"].as_bool().unwrap(), "{host:?}: {got:?}");
    }
}

#[test]
fn a_whole_network_is_set_at_once_checked_and_tidied() {
    let p = apply(
        &Policy::default(),
        &PolicyChange::NetSet {
            network: network(
                false,
                &["10.0.0.20", " NAS.home.arpa "],
                &["ads.example.com", "ads.example.com"],
            ),
        },
    )
    .unwrap();
    assert_eq!(
        p.network,
        network(false, &["10.0.0.20", "nas.home.arpa"], &["ads.example.com"])
    );
    // A blocked host means nothing to an allowlist, so it is refused, not dropped.
    assert!(
        apply(
            &Policy::default(),
            &PolicyChange::NetSet {
                network: network(true, &["example.com"], &["ads.example.com"]),
            },
        )
        .is_err()
    );
    assert!(matches!(
        apply(
            &Policy::default(),
            &PolicyChange::NetSet {
                network: network(false, &["a,b.example.com"], &[]),
            },
        ),
        Err(PolicyError::BadHost(_))
    ));
}

// An agent given a credential can use it even when the network is only a
// list: the credential's hosts are reachable too.
#[test]
fn an_allowlist_still_reaches_the_hosts_of_granted_credentials() {
    let p = apply(
        &Policy::default(),
        &PolicyChange::NetSet {
            network: network(true, &[], &[]),
        },
    )
    .unwrap();
    let reach = Reach {
        credential_hosts: s(&["api.anthropic.com"]),
        ..Default::default()
    };
    let a = restore_args(&p, &reach);
    let rules: Vec<String> = a
        .iter()
        .skip_while(|x| *x != "--net-default")
        .cloned()
        .collect();
    let rules = without_fixed(&rules);
    let rules: Vec<&String> = rules.iter().collect();
    assert_eq!(
        rules,
        s(&[
            "--net-default",
            "deny",
            "--net-rule",
            "allow@dns",
            "--net-rule",
            "allow@api.anthropic.com"
        ])
        .iter()
        .collect::<Vec<_>>()
    );
    // On the open internet they are reachable already: no extra rule.
    assert_eq!(
        restore_args(&Policy::default(), &reach),
        restore_args(&Policy::default(), &Reach::default())
    );
}

#[test]
fn credential_hosts_are_the_granted_credentials_hosts_once_each() {
    let vault = [
        cred("github", "GH_TOKEN", &["github.com", "api.github.com"]),
        cred("ci", "CI_TOKEN", &["api.github.com", "ci.example.com"]),
        cred("other", "OTHER_TOKEN", &["other.example.com"]),
    ];
    let mut p = Policy::default();
    for c in ["github", "ci"] {
        p = apply(
            &p,
            &PolicyChange::Grant {
                credential: c.into(),
            },
        )
        .unwrap();
    }
    assert_eq!(
        credential_hosts(&p, &vault),
        s(&["github.com", "api.github.com", "ci.example.com"])
    );
}

// A machine on the user's own network is allowed by its address, which
// msb then lets through on every port, with an allowlist too.
#[test]
fn a_lan_address_the_user_allowed_is_reachable() {
    let only = apply(
        &Policy::default(),
        &PolicyChange::NetSet {
            network: network(true, &["10.0.0.30", "10.1.0.0/24"], &[]),
        },
    )
    .unwrap();
    let a = net(&only);
    assert!(
        a.windows(2)
            .any(|w| w == ["--net-rule", "allow@10.0.0.30:tcp"]),
        "{a:?}"
    );
    assert!(
        a.windows(2)
            .any(|w| w == ["--net-rule", "allow@10.1.0.0/24:tcp"]),
        "{a:?}"
    );
    assert!(!a.iter().any(|x| x == "allow@public"), "{a:?}");
}

// A custom agent with only listed hosts still reaches its model on the home
// network: a LAN host it needs (its model's, or one it lists) keeps its
// address rules, on TCP 443 only. Other LAN hosts stay out.
#[test]
fn an_allowlist_keeps_the_lan_hosts_the_sandbox_needs_and_only_those() {
    let p = apply(
        &Policy::default(),
        &PolicyChange::NetSet {
            network: network(true, &["gmail.googleapis.com"], &[]),
        },
    )
    .unwrap();
    let needed: std::net::IpAddr = "10.0.0.30".parse().unwrap();
    let other: std::net::IpAddr = "10.0.0.40".parse().unwrap();
    let reach = Reach {
        lan: vec![needed, other],
        listed_lan: vec![needed],
        credential_hosts: s(&["llm.home.example"]),
        ..Default::default()
    };
    let a = restore_args(&p, &reach).join(" ");
    assert!(a.contains("allow@llm.home.example"), "{a}");
    assert!(a.contains("deny@10.0.0.30:tcp:1-442"), "{a}");
    assert!(a.contains("allow@10.0.0.30:tcp"), "{a}");
    assert!(!a.contains("10.0.0.40"), "{a}");
    assert!(!a.contains("allow@public"), "{a}");
}

// A service on the home network connected with an API token (Wiki)
// is a LAN host of the machine, but only sandboxes granted a connection to
// it may reach it: the others are not given its address and its name is
// denied.
#[test]
fn a_token_connectors_lan_host_is_withheld_from_sandboxes_not_granted_it() {
    common::wiki();
    let lan = s(&["llm.lan.example.com", "wiki.example.com"]);
    assert_eq!(
        dine::policy::withheld_hosts(&lan, &[]),
        s(&["wiki.example.com"])
    );
    assert!(dine::policy::withheld_hosts(&lan, &s(&["wiki.example.com"])).is_empty());
    // A host no connector names is every sandbox's, as before.
    assert!(dine::policy::withheld_hosts(&s(&["llm.lan.example.com"]), &[]).is_empty());
}

#[test]
fn a_withheld_host_is_denied_by_name_on_the_open_internet_too() {
    common::wiki();
    let reach = Reach {
        withheld: s(&["wiki.example.com"]),
        ..Default::default()
    };
    let a = restore_args(&Policy::default(), &reach);
    let deny = a
        .iter()
        .position(|x| x == "deny@wiki.example.com")
        .unwrap_or_else(|| panic!("{a:?}"));
    let public = a.iter().position(|x| x == "allow@public").unwrap();
    assert!(deny < public, "{a:?}");
}

fn wiki() -> Credential {
    Credential {
        connection: Some(dine::vault::Connection {
            provider: "wiki".into(),
            account: "agents".into(),
            token_scope: Some("read".into()),
            ..Default::default()
        }),
        ..cred("wiki-agents-read", "WIKI_TOKEN", &["wiki.example.com"])
    }
}

// A credential whose service is on one machine's home network works only in
// sandboxes on a machine that lists it among its LAN hosts. Starting one
// elsewhere is refused, naming the machines that reach it.
#[test]
fn a_credential_on_another_machines_home_network_is_refused_naming_where_it_works() {
    common::wiki();
    let github = cred("github", "GH_TOKEN", &["github.com"]);
    let fleet = vec![
        ("Atlas".to_string(), s(&["wiki.example.com"])),
        ("Spare".to_string(), vec![]),
    ];
    let granted = [github.clone(), wiki()];
    assert_eq!(
        dine::policy::unreachable(&granted, &[], &fleet).as_deref(),
        Some(
            "Wiki is reachable only from Atlas, on its home network: start this agent on Atlas, or leave Wiki out"
        )
    );
    let here = s(&["wiki.example.com"]);
    assert_eq!(dine::policy::unreachable(&granted, &here, &fleet), None);
    // Credentials on the open internet go anywhere.
    assert_eq!(dine::policy::unreachable(&[github], &[], &fleet), None);
    // Any credential whose host is some machine's LAN host, by its name.
    let llm = cred("llm", "LLM_KEY", &["llm.home.example"]);
    let fleet = vec![("Home".to_string(), s(&["llm.home.example"]))];
    assert_eq!(
        dine::policy::unreachable(&[llm], &[], &fleet).as_deref(),
        Some(
            "llm is reachable only from Home, on its home network: start this agent on Home, or leave llm out"
        )
    );
    // A connector on a home network no machine is on.
    assert_eq!(
        dine::policy::unreachable(&[wiki()], &[], &[]).as_deref(),
        Some(
            "Wiki is on a home network no machine of the fleet lists (wiki.example.com): add it to the LAN hosts of the machine on that network, then start this agent there"
        )
    );
}

// A cluster whose API server is some machine's LAN host is reachable only
// from that machine: dined there makes its requests.
#[test]
fn a_cluster_on_a_home_network_places_its_agent_on_a_machine_there() {
    let s = |v: &[&str]| v.iter().map(|h| h.to_string()).collect::<Vec<_>>();
    let kube = |server: &str| dine::vault::Credential {
        name: "kube-lab".into(),
        env: dine::vault::KUBE_ENV.into(),
        value: "t".into(),
        kube: Some(dine::vault::KubeCluster {
            context: "lab".into(),
            server: server.into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let fleet = vec![("Atlas".to_string(), s(&["k8s.lab.example"]))];
    assert_eq!(
        dine::policy::unreachable(&[kube("https://k8s.lab.example:6443")], &[], &fleet).as_deref(),
        Some(
            "kube-lab is reachable only from Atlas, on its home network: start this agent on Atlas, or leave kube-lab out"
        )
    );
    assert_eq!(
        dine::policy::unreachable(
            &[kube("https://K8S.lab.example")],
            &s(&["k8s.lab.example"]),
            &fleet
        ),
        None
    );
    assert_eq!(
        dine::policy::unreachable(&[kube("https://abc.eks.amazonaws.com")], &[], &fleet),
        None
    );
}

#[test]
fn an_ssh_key_for_a_home_host_places_its_agent_on_a_machine_there() {
    let key = dine::ssh_key::PrivateKey::generate();
    let ssh = Credential {
        name: "lab".into(),
        env: dine::vault::SSH_ENV.into(),
        value: key.to_value(),
        ssh: Some(dine::vault::SshKey {
            public: key.public_line(""),
            hosts: s(&["git@nas.lab.example", "10.0.0.0/24", "github.com"]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let fleet = vec![("Atlas".to_string(), s(&["nas.lab.example"]))];
    assert_eq!(
        dine::policy::unreachable(std::slice::from_ref(&ssh), &[], &fleet).as_deref(),
        Some(
            "lab is reachable only from Atlas, on its home network: start this agent on Atlas, or leave lab out"
        )
    );
    assert_eq!(
        dine::policy::unreachable(&[ssh], &s(&["nas.lab.example"]), &fleet),
        None
    );
}

// A GCP or Azure account gives the sandbox only placeholders: one msb
// secret per token the control plane minted, on that token's hosts and in
// the Authorization header, and the variables that point the cloud's
// tools at dined. The key or client secret is in nothing msb is given.
#[test]
fn a_cloud_account_becomes_placeholders_for_its_minted_tokens_only() {
    use dine::vault::{CloudState, Minted};
    use dine_proto::cloud::CloudSpec;
    let gcp = Credential {
        name: "gcp-demo".into(),
        env: "GOOGLE_CLOUD_PROJECT".into(),
        value: "SERVICE-ACCOUNT-KEY-JSON".into(),
        cloud: Some(CloudSpec::Gcp {
            project_id: "demo-project".into(),
            client_email: "a@demo-project.iam.gserviceaccount.com".into(),
            scopes: vec![],
            federation: None,
        }),
        cloud_state: Some(CloudState {
            minted: vec![Minted {
                key: "gcp".into(),
                token: "ya29.minted-gcp".into(),
                expires: 4_000_000_000,
                hosts: vec!["*.googleapis.com".into()],
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let azure = Credential {
        name: "azure-0".into(),
        env: "AZURE_CLIENT_ID".into(),
        value: "CLIENT-SECRET".into(),
        cloud: Some(CloudSpec::Azure {
            tenant_id: "00000000-0000-0000-0000-000000000001".into(),
            client_id: "00000000-0000-0000-0000-000000000002".into(),
            subscription_id: None,
            resources: vec![],
            connect: None,
        }),
        cloud_state: Some(CloudState {
            minted: vec![Minted {
                key: "arm".into(),
                token: "eyJ.minted-arm".into(),
                expires: 4_000_000_000,
                hosts: vec!["management.azure.com".into()],
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let p = Policy {
        credentials: vec!["gcp-demo".into(), "azure-0".into()],
        ..Default::default()
    };
    let vault = vec![gcp, azure];
    let (args, env) = secret_args(&p, &vault).unwrap();
    let all = format!("{args:?}");
    assert!(!all.contains("SERVICE-ACCOUNT-KEY-JSON") && !all.contains("CLIENT-SECRET"));
    assert!(
        !all.contains("minted"),
        "a real token in msb's arguments: {all}"
    );
    let msb_env = format!("{env:?}");
    assert!(msb_env.contains("ya29.minted-gcp") && msb_env.contains("eyJ.minted-arm"));
    assert!(!msb_env.contains("SERVICE-ACCOUNT-KEY-JSON") && !msb_env.contains("CLIENT-SECRET"));

    let rules = dine::policy::secret_rules(&p, &vault).unwrap();
    let hosts: Vec<Vec<String>> = rules.secrets.iter().map(|r| r.hosts.clone()).collect();
    // Resource Manager's token goes in through dine's API guard, never msb.
    assert_eq!(hosts, [vec!["*.googleapis.com".to_string()]]);
    let guard = dine::policy::guard_swaps(&p, &vault).unwrap();
    assert_eq!(guard.len(), 1);
    assert_eq!(
        (guard[0].host.as_str(), guard[0].real.as_str()),
        ("management.azure.com", "eyJ.minted-arm")
    );
    assert!(rules.secrets.iter().all(|r| r.headers == ["Authorization"]));
    let var = |k: &str| {
        rules
            .env
            .iter()
            .find(|(v, _)| v == k)
            .map(|(_, x)| x.clone())
    };
    assert!(
        var("GOOGLE_OAUTH_ACCESS_TOKEN")
            .unwrap()
            .starts_with("$MSB_")
    );
    for (k, v) in [
        ("GCE_METADATA_HOST", "127.0.0.1:7482"),
        ("GCE_METADATA_IP", "127.0.0.1:7482"),
        ("GCE_METADATA_ROOT", "127.0.0.1:7482"),
        ("GOOGLE_CLOUD_PROJECT", "demo-project"),
        ("IDENTITY_ENDPOINT", "http://127.0.0.1:7483/msi/token"),
    ] {
        assert_eq!(var(k).as_deref(), Some(v), "{k}");
    }
    assert!(var("IDENTITY_HEADER").is_some_and(|h| !h.is_empty()));
    assert_eq!(var("AZURE_CLIENT_SECRET"), None);
}

// A sandbox holding a Google Antigravity connection sends Antigravity's
// hosts, www.googleapis.com among them, to dine's API guard. A GCP account
// it also holds, which msb swaps on `*.googleapis.com`, still gets its own
// token in on those hosts: the guard puts it in there. A sandbox with the
// GCP account alone sends nothing to the guard.
#[test]
fn a_gcp_token_reaches_the_google_hosts_the_guard_stands_in_for() {
    use dine::vault::{CloudState, Minted};
    use dine_proto::cloud::CloudSpec;
    let gcp = Credential {
        name: "gcp-demo".into(),
        env: "GOOGLE_CLOUD_PROJECT".into(),
        value: "SERVICE-ACCOUNT-KEY-JSON".into(),
        cloud: Some(CloudSpec::Gcp {
            project_id: "demo-project".into(),
            client_email: "a@demo-project.iam.gserviceaccount.com".into(),
            scopes: vec![],
            federation: None,
        }),
        cloud_state: Some(CloudState {
            minted: vec![Minted {
                key: "gcp".into(),
                token: "ya29.minted-gcp".into(),
                expires: 4_000_000_000,
                hosts: vec!["*.googleapis.com".into()],
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let agy = Credential {
        connection: Some(dine::vault::Connection {
            provider: "antigravity".into(),
            account: "alice@example.com".into(),
            ..Default::default()
        }),
        ..cred(
            "agy-alice",
            "ANTIGRAVITY_OAUTH_TOKEN",
            &[
                "cloudcode-pa.googleapis.com",
                "daily-cloudcode-pa.googleapis.com",
                "www.googleapis.com",
            ],
        )
    };
    let alone = Policy {
        credentials: vec!["gcp-demo".into()],
        ..Default::default()
    };
    assert!(
        dine::policy::guard_swaps(&alone, std::slice::from_ref(&gcp))
            .unwrap()
            .is_empty()
    );
    let both = Policy {
        credentials: vec!["gcp-demo".into(), "agy-alice".into()],
        ..Default::default()
    };
    let swaps = dine::policy::guard_swaps(&both, &[gcp, agy.clone()]).unwrap();
    let mut got: Vec<(String, String)> = swaps
        .iter()
        .map(|s| (s.host.clone(), s.real.clone()))
        .collect();
    got.sort();
    let mut want = Vec::new();
    for h in [
        "cloudcode-pa.googleapis.com",
        "daily-cloudcode-pa.googleapis.com",
        "www.googleapis.com",
    ] {
        want.push((h.to_string(), agy.value.clone()));
        want.push((h.to_string(), "ya29.minted-gcp".to_string()));
    }
    want.sort();
    assert_eq!(got, want);
    // Each value only for its own placeholder.
    let placeholders: std::collections::BTreeSet<(&str, &str)> = swaps
        .iter()
        .map(|s| (s.placeholder.as_str(), s.real.as_str()))
        .collect();
    assert_eq!(placeholders.len(), 2, "{placeholders:?}");
}

// Where Antigravity's token may go on www.googleapis.com follows its own
// variable, never a lookup by value: another credential granted first with
// the same value does not lift the limit.
#[test]
fn antigravitys_path_limit_follows_its_own_variable() {
    let agy = Credential {
        connection: Some(dine::vault::Connection {
            provider: "antigravity".into(),
            account: "alice@example.com".into(),
            ..Default::default()
        }),
        value: "same-value".into(),
        ..cred(
            "agy-alice",
            "ANTIGRAVITY_OAUTH_TOKEN",
            &["www.googleapis.com"],
        )
    };
    let other = Credential {
        value: "same-value".into(),
        ..cred("a-other", "OTHER_TOKEN", &["www.googleapis.com"])
    };
    let p = Policy {
        credentials: vec!["a-other".into(), "agy-alice".into()],
        ..Default::default()
    };
    let swaps = dine::policy::guard_swaps(&p, &[other, agy]).unwrap();
    assert_eq!(swaps.len(), 2);
    let limited = swaps.iter().filter(|s| !s.paths.is_empty()).count();
    assert_eq!(
        limited,
        1,
        "{:?}",
        swaps.iter().map(|s| &s.paths).collect::<Vec<_>>()
    );
}

fn connection(name: &str, account: &str) -> Credential {
    Credential {
        connection: Some(dine::vault::Connection {
            provider: "google".into(),
            account: account.into(),
            label: None,
            avatar: None,
            token_scope: None,
            client: None,
            ..Default::default()
        }),
        ..cred(
            name,
            "GOOGLE_WORKSPACE_CLI_TOKEN",
            &["gmail.googleapis.com"],
        )
    }
}

/// Two connected accounts of one provider share a sandbox: each gets its
/// own variable and placeholder, which msb swaps for that account's token,
/// and the provider's variable holds the first's.
#[test]
fn two_connected_accounts_share_a_sandbox_each_under_its_own_variable() {
    let vault = vec![
        connection("google-alice", "alice@example.com"),
        connection("google-bob", "bob@example.org"),
    ];
    let mut p = Policy::default();
    for c in ["google-alice", "google-bob"] {
        p = apply(
            &p,
            &PolicyChange::Grant {
                credential: c.into(),
            },
        )
        .unwrap();
    }
    let rules = dine::policy::secret_rules(&p, &vault).unwrap();
    let (_, values) = secret_args(&p, &vault).unwrap();
    let var = |v: &str| {
        rules
            .env
            .iter()
            .find(|(k, _)| k == v)
            .unwrap_or_else(|| panic!("no {v} in {:?}", rules.env))
            .1
            .clone()
    };
    let alice = var("GOOGLE_WORKSPACE_CLI_TOKEN_GOOGLE_ALICE");
    let bob = var("GOOGLE_WORKSPACE_CLI_TOKEN_GOOGLE_BOB");
    assert_ne!(alice, bob);
    assert_eq!(
        var("GOOGLE_WORKSPACE_CLI_TOKEN"),
        alice,
        "the first is the default"
    );
    for (placeholder, value) in [
        (&alice, "value-of-google-alice"),
        (&bob, "value-of-google-bob"),
    ] {
        let name = placeholder.strip_prefix("$MSB_").unwrap();
        assert!(
            values.contains(&(name.to_owned(), value.to_owned())),
            "{name} does not hold {value}"
        );
    }
}

fn cloudflare(name: &str, accounts: &[&str]) -> Credential {
    Credential {
        headers: vec!["Authorization".into()],
        connection: Some(dine::vault::Connection {
            provider: "cloudflare".into(),
            account: "Example Co".into(),
            token_scope: Some("token".into()),
            accounts: accounts
                .iter()
                .map(|id| dine_proto::connectors::Reached {
                    id: id.to_string(),
                    name: format!("Account {id}"),
                    account: None,
                })
                .collect(),
            ..Default::default()
        }),
        ..cred(name, "CLOUDFLARE_API_TOKEN", &["api.cloudflare.com"])
    }
}

/// Each Cloudflare token gets its own variable, the first also the plain
/// one wrangler reads; the account id of a token that reaches exactly one
/// account is set too, as it is (it is not a secret).
#[test]
fn cloudflare_tokens_each_get_a_variable_and_the_account_id_of_a_single_account() {
    let vault = vec![
        cloudflare("cf-prod", &["acc1"]),
        cloudflare("cf-many", &["acc2", "acc3"]),
        cloudflare("cf-staging", &["acc4"]),
    ];
    let grant = |names: &[&str]| {
        let mut p = Policy::default();
        for c in names {
            p = apply(
                &p,
                &PolicyChange::Grant {
                    credential: c.to_string(),
                },
            )
            .unwrap();
        }
        dine::policy::secret_rules(&p, &vault).unwrap()
    };
    let rules = grant(&["cf-prod", "cf-many", "cf-staging"]);
    let var = |v: &str| {
        rules
            .env
            .iter()
            .find(|(k, _)| k == v)
            .map(|(_, x)| x.clone())
    };
    let prod = var("CLOUDFLARE_API_TOKEN_CF_PROD").unwrap();
    assert!(prod.starts_with("$MSB_"));
    assert!(
        var("CLOUDFLARE_API_TOKEN_CF_MANY")
            .unwrap()
            .starts_with("$MSB_")
    );
    assert_eq!(
        var("CLOUDFLARE_API_TOKEN"),
        Some(prod),
        "the first is the default"
    );
    assert_eq!(var("CLOUDFLARE_ACCOUNT_ID").as_deref(), Some("acc1"));
    assert_eq!(
        var("CLOUDFLARE_ACCOUNT_ID_CF_PROD").as_deref(),
        Some("acc1")
    );
    assert_eq!(
        var("CLOUDFLARE_ACCOUNT_ID_CF_STAGING").as_deref(),
        Some("acc4")
    );
    assert_eq!(
        var("CLOUDFLARE_ACCOUNT_ID_CF_MANY"),
        None,
        "several accounts: none"
    );
    // A default token of several accounts sets no default account.
    let rules = grant(&["cf-many", "cf-prod"]);
    assert!(!rules.env.iter().any(|(k, _)| k == "CLOUDFLARE_ACCOUNT_ID"));
    assert!(
        rules
            .env
            .iter()
            .any(|(k, v)| k == "CLOUDFLARE_ACCOUNT_ID_CF_PROD" && v == "acc1")
    );
}

/// Google Antigravity signs in with a Google Antigravity connection or a
/// Gemini key. A new agy gets a connection when one is stored (connections
/// are not granted by default, so it is chosen here), else the key; and a
/// preset agent never gets another agent's sign-in, such as Claude's.
#[test]
fn agy_gets_its_google_connection_or_gemini_key_and_never_claudes_sign_in() {
    use dine::policy::default_credentials;
    let connection = |name: &str| Credential {
        connection: Some(dine::vault::Connection {
            provider: "antigravity".into(),
            account: format!("{name}@example.com"),
            ..Default::default()
        }),
        ..set(
            cred(
                name,
                "ANTIGRAVITY_OAUTH_TOKEN",
                &["cloudcode-pa.googleapis.com"],
            ),
            false,
        )
    };
    let claude = set(
        cred("claude", "CLAUDE_CODE_OAUTH_TOKEN", &["api.anthropic.com"]),
        true,
    );
    let gemini = set(
        cred(
            "gemini",
            "GEMINI_API_KEY",
            &["generativelanguage.googleapis.com"],
        ),
        true,
    );
    let github = set(cred("github", "GH_TOKEN", &["github.com"]), true);
    let agy = dine::presets::sign_ins(dine::presets::find("antigravity").unwrap());
    assert_eq!(agy, ["antigravity", "gemini"]);

    let vault = vec![
        claude.clone(),
        github.clone(),
        connection("alice"),
        connection("bob"),
    ];
    let d = default_credentials(&vault, &agy);
    assert_eq!(d.granted, s(&["alice", "github"]), "{:?}", d.notes);
    assert!(
        d.notes.iter().all(|n| !n.contains("may not sign in")),
        "{:?}",
        d.notes
    );

    // No connection: the Gemini key, still no Claude.
    let vault = vec![claude.clone(), github.clone(), gemini.clone()];
    let d = default_credentials(&vault, &agy);
    assert_eq!(d.granted, s(&["gemini", "github"]));
    assert!(d.notes.is_empty(), "{:?}", d.notes);

    // Claude Code still gets Claude's sign-in, and not agy's.
    let vault = vec![claude, github, gemini, connection("alice")];
    let d = default_credentials(
        &vault,
        &dine::presets::sign_ins(dine::presets::find("claude").unwrap()),
    );
    assert_eq!(d.granted, s(&["claude", "github"]));
}

/// A sandbox holding a Google token cannot reach the APIs that would mint
/// it a credential of its own (a service account's key or token, an STS
/// exchange): they are denied before any allow, on an allowlist too.
#[test]
fn a_sandbox_holding_a_google_token_cannot_reach_the_apis_that_mint_credentials() {
    let needed = s(&["*.googleapis.com"]);
    let deny = dine::policy::minting_hosts(&needed);
    assert_eq!(
        deny,
        s(&[
            "iamcredentials.googleapis.com",
            "iam.googleapis.com",
            "sts.googleapis.com"
        ])
    );
    assert!(dine::policy::minting_hosts(&s(&["api.github.com"])).is_empty());
    for allowlist in [false, true] {
        let mut p = Policy::default();
        p.network.allowlist = allowlist;
        let reach = Reach {
            credential_hosts: needed.clone(),
            withheld: deny.clone(),
            ..Default::default()
        };
        let a = restore_args(&p, &reach);
        let first_allow = a
            .iter()
            .position(|x| x.starts_with("allow@") && x != "allow@dns")
            .unwrap_or_else(|| panic!("{a:?}"));
        for h in &deny {
            let at = a
                .iter()
                .position(|x| *x == format!("deny@{h}"))
                .unwrap_or_else(|| panic!("{h}: {a:?}"));
            assert!(at < first_allow, "{a:?}");
        }
    }
}

/// Never again an unlogged way out: whatever the sandbox's network
/// settings, with the network audit on, the rules that close msb's own
/// ways out (host, ping, other resolvers, the gateway's resolver) come
/// before any allow, the only DNS allowed is the relay through the egress
/// proxy, and msb is given the config that names the proxy.
#[test]
fn with_the_network_audit_every_policy_leaves_only_through_the_proxy() {
    use dine::policy::{NetAudit, audit_rules};
    let audit = NetAudit {
        addr: std::net::Ipv4Addr::new(127, 77, 0, 9),
        msb_config: "/data/netaudit/msb/abcd1234.json".into(),
        roots: Some("/data/netaudit/roots.pem".into()),
    };
    let env = |k: &str, v: &str| (k.to_string(), v.to_string());
    assert_eq!(
        audit.env(),
        vec![
            env("MSB_CONFIG_PATH", "/data/netaudit/msb/abcd1234.json"),
            env("SSL_CERT_FILE", "/data/netaudit/roots.pem"),
        ]
    );
    let lan: std::net::IpAddr = "10.0.0.5".parse().unwrap();
    let shapes: Vec<(Policy, Reach)> = vec![
        (Policy::default(), Reach::default()),
        (
            apply(
                &Policy::default(),
                &PolicyChange::NetDeny {
                    host: "example.com".into(),
                },
            )
            .unwrap(),
            Reach::default(),
        ),
        (
            apply(
                &Policy::default(),
                &PolicyChange::NetOnly {
                    hosts: vec!["github.com".into()],
                },
            )
            .unwrap(),
            Reach {
                credential_hosts: s(&["api.anthropic.com"]),
                ..Default::default()
            },
        ),
        (
            Policy::default(),
            Reach {
                lan: vec![lan],
                withheld: s(&["wiki.lan"]),
                ..Default::default()
            },
        ),
    ];
    let closing = audit_rules();
    for (p, reach) in shapes {
        let a = restore_args(
            &p,
            &Reach {
                audit: Some(audit.clone()),
                ..reach
            },
        );
        let after = |flag: &str| a.iter().position(|x| x == flag).map(|i| a[i + 1].clone());
        assert_eq!(after("--net-default").as_deref(), Some("deny"), "{a:?}");
        let rules: Vec<&str> = a
            .iter()
            .enumerate()
            .filter(|(i, _)| *i > 0 && a[i - 1] == "--net-rule")
            .map(|(_, r)| r.as_str())
            .collect();
        assert_eq!(&rules[..closing.len()], &closing[..], "{rules:?}");
        assert!(
            !rules.contains(&"allow@dns"),
            "the gateway's resolver is closed: {rules:?}"
        );
        let allows_before: Vec<&&str> = rules[..closing.len()]
            .iter()
            .filter(|r| r.starts_with("allow"))
            .collect();
        assert_eq!(
            allows_before,
            [&"allow@192.0.2.53:tcp:7453"],
            "only the DNS relay"
        );
        // Names are the proxy's to keep (msb cannot match them once DNS goes
        // through the proxy): msb allows no name and the public internet,
        // and the proxy holds the allowlist.
        assert_eq!(rules.last(), Some(&"allow@public"), "{rules:?}");
        for name in ["allow@github.com", "allow@api.anthropic.com"] {
            assert!(!rules.contains(&name), "{rules:?}");
        }
    }
    // Without the audit nothing changes: the gateway's resolver stays.
    let plain = restore_args(&Policy::default(), &Reach::default());
    assert!(!plain.iter().any(|x| x.contains("192.0.2.53")));
}

/// The audit log names the credential a request carried by its value:
/// each credential msb swaps in comes with its full value and hosts, a
/// split Claude token with the whole token (prefix and rest).
#[test]
fn swapped_credentials_come_with_the_value_a_request_carries() {
    use dine::policy::swapped;
    let gh = cred("gh", "GH_TOKEN", &["api.github.com"]);
    let claude = Credential {
        value: "sk-ant-oat01-REST".into(),
        ..cred("claude", "CLAUDE_CODE_OAUTH_TOKEN", &["api.anthropic.com"])
    };
    let p = Policy {
        credentials: s(&["gh", "claude"]),
        ..Policy::default()
    };
    let out = swapped(&p, &[gh, claude]).unwrap();
    let mut seen: Vec<(String, String, Vec<String>)> = out
        .into_iter()
        .map(|w| (w.credential, w.value, w.hosts))
        .collect();
    seen.sort();
    seen.dedup();
    assert_eq!(
        seen,
        vec![
            (
                "claude".into(),
                "sk-ant-oat01-REST".into(),
                s(&["api.anthropic.com"])
            ),
            ("gh".into(), "value-of-gh".into(), s(&["api.github.com"])),
        ]
    );
}

// ISO-1: `--allow` with an address is never a way to cloud metadata, the
// host's loopback (msb dials its gateway pool and loopback from the host),
// shared address space or a whole network, on any path that sets a
// network: the most anyone opens a sandbox to is the internet or a few
// addresses on a private network, on TCP 443.
#[test]
fn an_allow_never_opens_metadata_loopback_or_a_whole_network() {
    for target in [
        "169.254.169.254",
        "169.254.0.0/16",
        "100.64.0.0/10",
        "100.100.100.200",
        "127.0.0.1",
        "127.0.0.0/8",
        "0.0.0.0/0",
        "0.0.0.0",
        "::/0",
        "::1",
        "::ffff:127.0.0.1",
        "64:ff9b::a9fe:a9fe",
        "fe80::1",
        "fd00::/8",
        "fd00:ec2::254",
        "192.168.0.0/16",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "168.63.129.16",
        "8.0.0.0/5",
        "224.0.0.1",
    ] {
        let changes = [
            PolicyChange::NetAllow {
                host: target.into(),
            },
            PolicyChange::NetOnly {
                hosts: s(&[target]),
            },
            PolicyChange::NetSet {
                network: network(false, &[target], &[]),
            },
            PolicyChange::NetSet {
                network: network(true, &[target], &[]),
            },
        ];
        for c in changes {
            let r = apply(&Policy::default(), &c);
            assert!(
                matches!(r, Err(PolicyError::NotReachable(_))),
                "{target} accepted by {c:?}: {r:?}"
            );
        }
        // Blocking it stays possible.
        assert!(
            apply(
                &Policy::default(),
                &PolicyChange::NetDeny {
                    host: target.into()
                }
            )
            .is_ok(),
            "{target}: deny refused"
        );
    }
    // A private address or a small private range: TCP 443 only, as a LAN
    // host. A public address or range: as the rest of the internet.
    let p = apply(
        &Policy::default(),
        &PolicyChange::NetSet {
            network: network(
                true,
                &["192.168.1.20", "10.1.2.0/24", "fd12::7", "203.0.113.0/24"],
                &[],
            ),
        },
    )
    .unwrap();
    let a = net(&p);
    for ip in ["192.168.1.20", "10.1.2.0/24", "[fd12::7]"] {
        for rule in [
            format!("deny@{ip}:tcp:1-442"),
            format!("deny@{ip}:tcp:444-65535"),
            format!("allow@{ip}:tcp"),
        ] {
            assert!(a.contains(&rule), "{rule} missing: {a:?}");
        }
        assert!(!a.contains(&format!("allow@{ip}")), "all ports: {a:?}");
    }
    assert!(a.contains(&"allow@203.0.113.0/24".to_string()), "{a:?}");
    // A stored policy from before keeps none of what is refused now.
    let old = Policy {
        network: network(true, &["169.254.169.254", "127.0.0.1", "example.com"], &[]),
        ..Default::default()
    };
    let a = net(&old);
    assert!(
        !a.iter()
            .any(|r| r.contains("169.254.169.254") && r.starts_with("allow")),
        "{a:?}"
    );
    assert!(!a.iter().any(|r| r.contains("127.0.0.1")), "{a:?}");
    assert!(a.contains(&"allow@example.com".to_string()), "{a:?}");
}

// ISO-2 and ISO-5: whatever the network setting, msb is told to deny the
// sandbox's gateway (the host), the cloud host services (Azure's
// WireServer is a public address to msb) and every address of the machine
// itself and its global IPv6 subnets, before anything is allowed.
#[test]
fn every_sandbox_is_denied_the_host_its_addresses_and_host_services_first() {
    let own = vec![
        dine::addrs::Cidr::parse("203.0.113.10").unwrap(),
        dine::addrs::Cidr::parse("2001:db8:5::10").unwrap(),
        dine::addrs::Cidr::parse("2001:db8:5::/64").unwrap(),
        dine::addrs::Cidr::parse("192.168.1.10").unwrap(),
    ];
    let shapes = [
        Policy::default(),
        apply(
            &Policy::default(),
            &PolicyChange::NetDeny {
                host: "ads.example.com".into(),
            },
        )
        .unwrap(),
        apply(
            &Policy::default(),
            &PolicyChange::NetOnly {
                hosts: s(&["github.com", "192.168.1.0/24", "203.0.113.0/24"]),
            },
        )
        .unwrap(),
        apply(&Policy::default(), &PolicyChange::NetOnly { hosts: vec![] }).unwrap(),
    ];
    for p in shapes {
        let a = restore_args(
            &p,
            &Reach {
                own: own.clone(),
                lan: vec!["192.168.1.10".parse().unwrap()],
                ..Default::default()
            },
        );
        let at = |r: &str| a.iter().position(|x| x == r);
        assert_eq!(
            a.iter()
                .position(|x| x == "--net-default")
                .map(|i| &a[i + 1]),
            Some(&"deny".to_string()),
            "{a:?}"
        );
        let first_allow = a
            .iter()
            .position(|x| x.starts_with("allow@") && x != "allow@dns")
            .unwrap_or(a.len());
        for deny in [
            "deny@host",
            "deny@168.63.129.16",
            "deny@169.254.169.254",
            "deny@[fd00:ec2::254]",
            "deny@203.0.113.10",
            "deny@[2001:db8:5::10]",
            "deny@[2001:db8:5::/64]",
            "deny@192.168.1.10",
            // Found by the independent review: msb's "public" may hold
            // these, and a name the sandbox allows may resolve to one.
            "deny@0.0.0.0/8",
            "deny@127.0.0.0/8",
            "deny@100.64.0.0/10",
            "deny@240.0.0.0/4",
            "deny@[::/96]",
            "deny@[::ffff:0.0.0.0/96]",
            "deny@[2002::/16]",
        ] {
            let i = at(deny).unwrap_or_else(|| panic!("{deny} missing: {a:?}"));
            assert!(i < first_allow, "{deny} after an allow: {a:?}");
        }
    }
}

// ISO-8: a host folder is never mounted when it is, holds or sits inside
// dine's state, the database key's folder, a sandbox store, a credential
// store of the owner's (~/.ssh, ~/.config, ~/.aws, ~/.kube, ...) or a system
// path of the host.
#[test]
fn mounts_refuse_secrets_and_system_paths() {
    use dine::policy::{Protected, host_mount_refusal};
    use std::path::{Path, PathBuf};
    let home = PathBuf::from("/home/alice");
    let p = Protected::for_home(
        &home,
        &[
            PathBuf::from("/home/alice/.local/share/dine"),
            PathBuf::from("/home/alice/.config/dine"),
            PathBuf::from("/home/alice/.microsandbox"),
        ],
    );
    for refused in [
        "/home/alice/.config",
        "/home/alice/.config/dine",
        "/home/alice/.ssh",
        "/home/alice/.aws/sso",
        "/home/alice/.kube",
        "/home/alice/.gnupg",
        "/home/alice/.docker",
        "/home/alice/.minikube",
        "/home/alice/.m2/settings.xml",
        "/home/alice/Library/Keychains",
        "/home/alice/.local/share/dine/checkpoints",
        "/home/alice/.local/share",
        "/home/alice/.microsandbox",
        "/home/alice",
        "/home",
        "/etc",
        "/etc/ssh",
        "/var/lib",
        "/usr/local",
        "/root",
        "/proc/1",
        "/boot",
        "/run/user/1000",
    ] {
        assert!(
            host_mount_refusal(Path::new(refused), &p).is_some(),
            "{refused} accepted"
        );
    }
    for ok in [
        "/home/alice/notes",
        "/home/alice/src/app",
        "/srv/data",
        "/mnt/disk",
    ] {
        assert_eq!(host_mount_refusal(Path::new(ok), &p), None, "{ok}");
    }
}

// Found by the independent review: a withheld LAN host given as an IPv6
// address was written into msb's rule without brackets.
#[test]
fn every_address_in_a_rule_is_written_as_msb_reads_it() {
    let reach = Reach {
        withheld: s(&["fd00::7"]),
        ..Default::default()
    };
    let a = restore_args(&Policy::default(), &reach);
    assert!(a.contains(&"deny@[fd00::7]".to_string()), "{a:?}");
}

/// A ChatGPT (Codex) connection's token goes on chatgpt.com only to Codex's
/// own paths unless it was made with `--apps`; at OpenAI's token endpoint
/// only to the refresh the guard answers.
#[test]
fn a_chatgpt_connections_token_reaches_only_codexs_paths_unless_it_has_the_apps() {
    let cred = |apps: bool| {
        dine::codex::credential(
            "chatgpt-a".into(),
            dine::codex::Tokens {
                id_token: "h.p.s".into(),
                access_token: "real-chatgpt-access".into(),
                refresh_token: "r".into(),
                expires: 4_000_000_000,
                scopes: vec!["openid".into()],
            },
            dine::codex::IdInfo {
                email: Some("a@example.com".into()),
                account_id: Some("acct-1".into()),
            },
            apps,
            1,
        )
    };
    let p = Policy {
        credentials: vec!["chatgpt-a".into()],
        ..Default::default()
    };
    for (apps, want) in [
        (
            false,
            dine::api_guard::only_paths("CODEX_CHATGPT_OAUTH_TOKEN", "chatgpt.com"),
        ),
        (
            true,
            vec![
                "* /".to_owned(),
                "! /backend-api/codex/sites/".to_owned(),
                "! /backend-api/wham/remote/".to_owned(),
            ],
        ),
    ] {
        let swaps = dine::policy::guard_swaps(&p, &[cred(apps)]).unwrap();
        let at = |h: &str| {
            swaps
                .iter()
                .find(|s| s.host == h)
                .unwrap_or_else(|| panic!("no swap at {h}"))
                .paths
                .clone()
        };
        assert_eq!(at("chatgpt.com"), want, "apps: {apps}");
        assert_eq!(at("auth.openai.com"), ["POST /oauth/token"], "apps: {apps}");
    }
    // Codex only: none of the account's hosted repositories, and no open
    // prefix over its Codex Cloud or apps.
    let codex_only = dine::api_guard::only_paths("CODEX_CHATGPT_OAUTH_TOKEN", "chatgpt.com");
    assert!(codex_only.contains(&"! /backend-api/codex/sites/".to_owned()));
    assert!(
        !codex_only
            .iter()
            .any(|p| p.starts_with("* /backend-api/wham") || p.starts_with("* /backend-api/ps")),
        "{codex_only:?}"
    );
}

/// A ChatGPT connection made with `--apps` reaches the apps and plugins of
/// the ChatGPT account (mail, files): more than a model sign-in. So an
/// orchestrator asks before typing into a sandbox that holds one, and a new
/// Codex never gets one by default; a Codex-only connection is still only
/// a sign-in, and still chosen.
#[test]
fn a_chatgpt_connection_with_the_apps_is_more_than_a_model_sign_in() {
    let cred = |name: &str, apps: bool| {
        dine::codex::credential(
            name.into(),
            dine::codex::Tokens {
                id_token: "h.p.s".into(),
                access_token: format!("real-{name}"),
                refresh_token: "r".into(),
                expires: 4_000_000_000,
                scopes: vec!["openid".into()],
            },
            dine::codex::IdInfo {
                email: Some("alice@example.com".into()),
                account_id: Some("acct-1".into()),
            },
            apps,
            1,
        )
    };
    // As stored: a new connection is not granted by default (`Vault::add`).
    let stored = |mut c: dine::vault::Credential| {
        c.grant_by_default = Some(false);
        c
    };
    let codex = stored(cred("chatgpt-codex", false));
    let apps = stored(cred("chatgpt-codex-apps", true));
    let both = vec![codex.clone(), apps.clone()];
    assert_eq!(
        dine::policy::powers(&s(&["chatgpt-codex", "chatgpt-codex-apps"]), &both),
        s(&["chatgpt-codex-apps"])
    );
    let sign_ins = dine::presets::sign_ins(dine::presets::find("codex").unwrap());
    let d = dine::policy::default_credentials(std::slice::from_ref(&apps), &sign_ins);
    assert!(d.granted.is_empty(), "{:?}", d.granted);
    let d = dine::policy::default_credentials(&[codex], &sign_ins);
    assert_eq!(d.granted, s(&["chatgpt-codex"]));
}
