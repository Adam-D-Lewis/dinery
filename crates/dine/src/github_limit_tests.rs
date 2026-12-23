use super::*;
use crate::vault::Connection;
use dine_proto::github_access::Level;

fn app(name: &str, account: &str) -> Credential {
    Credential {
        name: name.into(),
        env: "GH_TOKEN".into(),
        hosts: vec!["api.github.com".into()],
        grant_by_default: Some(true),
        oauth: Some(Refresh {
            github_installation: Some(42),
            ..Default::default()
        }),
        connection: Some(Connection {
            provider: "github".into(),
            account: account.into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn off(mut c: Credential) -> Credential {
    c.grant_by_default = Some(false);
    c
}

fn with(mut c: Credential, f: impl FnOnce(&mut Refresh)) -> Credential {
    f(c.oauth.as_mut().unwrap());
    c
}

fn part_cred(name: &str, account: &str, from: &str, repos: &[&str]) -> Credential {
    off(with(app(name, account), |o| {
        o.github_copy = true;
        o.github_part_of = Some(from.into());
        o.github_repositories = strs(repos);
    }))
}

fn token(name: &str) -> Credential {
    Credential {
        name: name.into(),
        env: "GH_TOKEN".into(),
        hosts: vec!["api.github.com".into()],
        ..Default::default()
    }
}

fn strs(l: &[&str]) -> Vec<String> {
    l.iter().map(|s| (*s).to_owned()).collect()
}

fn git(repos: &[&str]) -> Vec<ProjectSource> {
    repos
        .iter()
        .map(|r| ProjectSource::Git {
            url: match r.contains("://") {
                true => (*r).to_owned(),
                false => format!("https://github.com/{r}"),
            },
            branch: None,
        })
        .collect()
}

fn lim(repos: &[&str], permissions: Permissions) -> Limits {
    Limits {
        repositories: strs(repos),
        permissions,
    }
}

fn full(from: &str, repos: &[&str]) -> Part {
    Part {
        from: from.into(),
        limits: lim(repos, github_access::all(false)),
    }
}

fn read() -> Permissions {
    Access::Read.of(&github_access::all(false)).unwrap()
}

/// The plan for defaults `picked`.
fn defaults(
    mine: &[Credential],
    on: &[&str],
    picked: &[&str],
    ask: Option<&Ask>,
) -> Result<Plan, String> {
    plan(
        mine,
        Start {
            projects: &git(on),
            resume: None,
            picked: &strs(picked),
            named: false,
            unattended: false,
            ask,
        },
    )
}

/// The plan for chosen credentials `picked`.
fn chosen(
    mine: &[Credential],
    on: &[&str],
    picked: &[&str],
    ask: Option<&Ask>,
) -> Result<Plan, String> {
    plan(
        mine,
        Start {
            projects: &git(on),
            resume: None,
            picked: &strs(picked),
            named: true,
            unattended: false,
            ask,
        },
    )
}

fn ask(access: Access, repos: &[&str], all_repos: bool) -> Ask {
    Ask {
        access,
        repos: strs(repos),
        all_repos,
    }
}

#[test]
fn an_agent_gets_the_part_of_a_connection_that_reaches_its_repositories() {
    let mine = [app("gh-acme", "acme")];
    for p in [
        defaults(&mine, &["Acme/web"], &["claude", "gh-acme"], None).unwrap(),
        chosen(&mine, &["Acme/web"], &["claude", "gh-acme"], None).unwrap(),
    ] {
        assert_eq!(p.parts, [full("gh-acme", &["web"])]);
        assert_eq!(p.drop, ["gh-acme"]);
        assert!(p.whole.is_empty());
    }
}

#[test]
fn nothing_changes_without_a_connection_to_limit() {
    let mine = [token("github"), off(app("gh-acme", "acme"))];
    for p in [
        defaults(&mine, &["acme/web"], &["github"], None),
        chosen(&mine, &["acme/web"], &["github"], None),
        chosen(&mine, &["acme/web"], &[], None),
    ] {
        assert_eq!(p.unwrap(), Plan::default());
    }
    // A second connection for chosen repositories is given as it is.
    let site = with(app("gh-acme-2", "acme"), |o| {
        o.github_copy = true;
        o.github_repositories = strs(&["web", "api"]);
    });
    let p = chosen(&[site], &["acme/web"], &["gh-acme-2"], None).unwrap();
    assert_eq!(p, Plan::default());
}

#[test]
fn a_part_never_reaches_more_than_its_connection() {
    let mine = [with(app("gh-acme", "acme"), |o| {
        o.github_repositories = strs(&["web", "docs"]);
        o.github_permissions = Some(read());
    })];
    let p = defaults(&mine, &["acme/Web", "acme/api"], &["gh-acme"], None).unwrap();
    assert_eq!(p.parts[0].limits, lim(&["Web"], read()));
    let more = ask(Access::Full, &["acme/api"], false);
    let e = defaults(&mine, &["acme/web"], &["gh-acme"], Some(&more)).unwrap_err();
    assert!(e.contains("limited to acme/web, acme/docs"), "{e}");
    let write = ask("contents=write".parse().unwrap(), &[], false);
    let e = defaults(&mine, &["acme/web"], &["gh-acme"], Some(&write)).unwrap_err();
    assert!(e.contains("may only read contents"), "{e}");
    let all = ask(Access::Full, &[], true);
    let p = defaults(&mine, &["acme/web"], &["gh-acme"], Some(&all)).unwrap();
    assert_eq!((p.whole, p.parts.len()), (strs(&["gh-acme"]), 0));
}

#[test]
fn workflow_files_only_where_the_connection_allows_them() {
    let plain = [app("gh-acme", "acme")];
    let ask_for = ask(
        "contents=write,workflows=write".parse().unwrap(),
        &[],
        false,
    );
    let e = defaults(&plain, &["acme/web"], &["gh-acme"], Some(&ask_for)).unwrap_err();
    assert!(e.contains("limit --workflows"), "{e}");
    let ci = [with(app("gh-acme", "acme"), |o| o.github_workflows = true)];
    let p = defaults(&ci, &["acme/web"], &["gh-acme"], None).unwrap();
    assert_eq!(p.parts[0].limits, lim(&["web"], github_access::all(true)));
    let p = defaults(
        &ci,
        &["acme/web"],
        &["gh-acme"],
        Some(&ask(Access::Read, &[], false)),
    );
    assert_eq!(p.unwrap().parts[0].limits, lim(&["web"], read()));
}

#[test]
fn someone_elses_repository_gets_none_of_yours() {
    let mine = [app("gh-acme", "acme")];
    for theirs in [
        "stranger/tool",
        "https://gitlab.com/stranger/tool",
        "https://github.com.evil.example/acme/web",
    ] {
        let p = defaults(&mine, &[theirs], &["gh-acme"], None).unwrap();
        assert_eq!((p.parts.len(), p.whole.len()), (0, 0), "{theirs}");
        assert_eq!((p.drop, p.notes.len()), (strs(&["gh-acme"]), 1));
        let e = chosen(&mine, &[theirs], &["gh-acme"], None).unwrap_err();
        assert!(e.contains("--github-all-repos"), "{e}");
        let e = defaults(
            &mine,
            &[theirs],
            &["gh-acme"],
            Some(&ask(Access::Read, &[], false)),
        );
        assert!(e.unwrap_err().contains("--github-repo"));
    }
    // Beside its own, it is cloned as anyone may.
    let p = defaults(&mine, &["acme/web", "stranger/tool"], &["gh-acme"], None).unwrap();
    assert_eq!(p.parts, [full("gh-acme", &["web"])]);
    // Named, the connection's repositories are what it may use.
    let fork = ask(Access::Full, &["https://github.com/acme/tool.git"], false);
    let p = chosen(&mine, &["stranger/tool"], &["gh-acme"], Some(&fork)).unwrap();
    assert_eq!(p.parts, [full("gh-acme", &["tool"])]);
    let e = defaults(
        &mine,
        &["acme/web"],
        &[],
        Some(&ask(Access::Full, &["stranger/x"], false)),
    );
    assert!(e.unwrap_err().contains("reaches stranger"));
}

#[test]
fn an_agent_on_no_repository_gets_the_connection_and_is_told() {
    let mine = [app("gh-acme", "acme"), app("gh-me", "me")];
    let p = defaults(&mine, &[], &["gh-acme"], None).unwrap();
    assert_eq!((p.whole, p.notes.len()), (strs(&["gh-acme"]), 2));
    let p = defaults(
        &mine,
        &[],
        &["gh-acme"],
        Some(&ask(Access::Read, &[], false)),
    )
    .unwrap();
    assert_eq!(p.parts[0].limits, lim(&[], read()));
    let mine = [off(app("gh-acme", "acme")), off(app("gh-me", "me"))];
    let e = defaults(&mine, &[], &[], Some(&ask(Access::Read, &[], false))).unwrap_err();
    assert!(e.contains("gh-acme, gh-me"), "{e}");
}

#[test]
fn the_agents_repositories_say_which_account_not_the_first_by_name() {
    let mine = [
        app("gh-acme", "acme"),
        app("gh-me", "me"),
        token("github-work"),
    ];
    // The default took gh-acme for the variable.
    let p = defaults(&mine, &["me/dotfiles"], &["gh-acme"], None).unwrap();
    assert_eq!(p.parts, [full("gh-me", &["dotfiles"])]);
    assert_eq!(p.drop, ["gh-acme", "gh-me", "github-work"]);
    let p = defaults(&mine, &["me/dotfiles", "acme/web"], &["gh-acme"], None).unwrap();
    assert_eq!(
        p.parts,
        [full("gh-acme", &["web"]), full("gh-me", &["dotfiles"])]
    );
    // Every repository, of the account it works on.
    let all = ask(Access::Full, &[], true);
    let p = defaults(&mine, &["me/dotfiles"], &["gh-acme"], Some(&all)).unwrap();
    assert_eq!(p.whole, ["gh-me"]);
    // One named says which: the other account is not added to it.
    let p = chosen(
        &mine,
        &["me/dotfiles", "acme/web"],
        &["gh-me"],
        Some(&ask(Access::Read, &[], false)),
    );
    assert_eq!(p.unwrap().parts.len(), 1);
}

#[test]
fn asked_for_a_connection_that_is_off_is_found_by_its_account() {
    let set_apart = with(app("gh-acme-ci", "acme"), |o| {
        o.github_copy = true;
        o.github_workflows = true;
    });
    let mine = [off(set_apart), off(app("gh-acme", "acme"))];
    let r = ask(Access::Read, &[], false);
    for p in [
        defaults(&mine, &["acme/web"], &[], Some(&r)),
        chosen(&mine, &["acme/web"], &["claude"], Some(&r)),
    ] {
        let p = p.unwrap();
        assert_eq!(p.parts.len(), 1);
        assert_eq!(p.parts[0].from, "gh-acme", "never the one set apart");
        assert_eq!(p.parts[0].limits, lim(&["web"], read()));
    }
}

#[test]
fn nothing_picked_undoes_what_was_asked_for() {
    let site = off(with(app("gh-site", "acme"), |o| {
        o.github_copy = true;
        o.github_repositories = strs(&["web"]);
    }));
    let mine = [token("github"), app("gh-acme", "acme"), site];
    let r = ask(Access::Read, &[], false);
    let p = defaults(&mine, &["acme/web"], &["github"], Some(&r)).unwrap();
    assert!(p.drop.contains(&"github".to_owned()));
    assert_eq!(p.parts.len(), 1);
    let e = chosen(&mine, &["acme/web"], &["github"], Some(&r)).unwrap_err();
    assert!(e.contains("github is a token of its own"), "{e}");
    let e = chosen(&mine, &["acme/web"], &["gh-site"], Some(&r)).unwrap_err();
    assert!(e.contains("gh-site has limits of its own"), "{e}");
}

#[test]
fn a_child_gets_its_parents_part_in_place_of_the_default() {
    let known = [
        app("gh-acme", "acme"),
        off(app("gh-me", "me")),
        part_cred("gh-acme-web", "acme", "gh-acme", &["web"]),
        part_cred("gh-me-x", "me", "gh-me", &["x"]),
    ];
    let holds = |l: &[&str]| {
        crate::delegate::child_policy(
            &dine_proto::delegate::Limits {
                credentials: strs(l),
                ..Default::default()
            },
            hand_down(&known, &strs(l), strs(&["claude", "gh-acme"])),
        )
        .credentials
    };
    assert_eq!(holds(&["claude", "gh-acme-web"]), ["claude", "gh-acme-web"]);
    assert_eq!(holds(&["claude", "gh-acme"]), ["claude", "gh-acme"]);
    assert_eq!(
        holds(&["gh-me-x"]),
        strs(&[]),
        "its connection is no default"
    );
    assert_eq!(holds(&["claude"]), ["claude"]);
}

#[test]
fn limits_survive_the_vault_and_never_widen() {
    for p in [
        github_access::all(false),
        github_access::all(true),
        read(),
        [
            ("contents".to_owned(), Level::Write),
            (WORKFLOWS.to_owned(), Level::Write),
        ]
        .into(),
    ] {
        let l = lim(&["web"], p);
        let mut r = Refresh::default();
        l.put(&mut r);
        let back: Refresh = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(Limits::of(&back), l);
    }
    let most = lim(&["web"], read());
    assert_eq!(
        lim(&["WEB", "api"], github_access::all(true)).within(&most),
        Some(lim(&["WEB"], read()))
    );
    assert_eq!(lim(&["api"], read()).within(&most), None);
    assert_eq!(lim(&[], read()).within(&most), Some(most.clone()));
}

#[test]
fn work_handed_off_counts_as_its_own_repository_and_is_never_blank() {
    let mine = [app("gh-acme", "acme")];
    let start = |github: Option<&str>, named| {
        let work = dine_proto::Resume {
            pack: dine_proto::files::Attachment {
                name: "resume.sh".into(),
                sha256: String::new(),
                size: 0,
            },
            session: None,
            from: None,
            github: github.map(str::to_owned),
        };
        plan(
            &mine,
            Start {
                projects: &[ProjectSource::Empty { name: "web".into() }],
                resume: Some(&work),
                picked: &strs(&["gh-acme"]),
                named,
                unattended: false,
                ask: None,
            },
        )
    };
    let p = start(Some("acme/web"), false).unwrap();
    assert_eq!(p.parts, [full("gh-acme", &["web"])]);
    // From a clone of something else, or an older dine that does not say.
    for other in [Some("stranger/tool"), Some("not a repository"), None] {
        let p = start(other, false).unwrap();
        assert!(p.parts.is_empty() && p.whole.is_empty(), "{p:?}");
        assert_eq!(p.drop, ["gh-acme"]);
        assert!(p.notes[0].starts_with("Started without gh-acme"), "{p:?}");
        assert!(start(other, true).is_err());
    }
}

#[test]
fn a_run_starts_without_a_named_connection_it_cannot_use_and_says_so() {
    let mine = [app("gh-acme", "acme"), app("gh-bob", "bob")];
    let run = |on: &[&str], picked: &[&str], ask: Option<&Ask>| {
        plan(
            &mine,
            Start {
                projects: &git(on),
                resume: None,
                picked: &strs(picked),
                named: true,
                unattended: true,
                ask,
            },
        )
    };
    let p = run(&["acme/web"], &["gh-acme"], None).unwrap();
    assert_eq!(p.parts, [full("gh-acme", &["web"])]);
    assert!(p.notes.is_empty(), "{p:?}");
    let p = run(&["stranger/tool"], &["gh-acme"], None).unwrap();
    assert!(p.parts.is_empty() && p.whole.is_empty(), "{p:?}");
    assert_eq!(p.drop, ["gh-acme"]);
    assert!(p.notes[0].starts_with("Started without gh-acme"), "{p:?}");
    // One of two it names is of use.
    let p = run(&["acme/web"], &["gh-acme", "gh-bob"], None).unwrap();
    assert_eq!(p.parts, [full("gh-acme", &["web"])]);
    assert_eq!(p.drop, ["gh-acme", "gh-bob"]);
    assert!(p.notes[0].starts_with("Started without gh-bob"), "{p:?}");
    // It names no GitHub: it gets none of the defaults' either.
    assert!(run(&["acme/web"], &[], None).unwrap().is_nothing());
    // The same with less chosen than all.
    let read = ask(Access::Read, &[], false);
    let p = run(&["stranger/tool"], &["gh-acme"], Some(&read)).unwrap();
    assert!(p.parts.is_empty() && p.whole.is_empty(), "{p:?}");
    assert_eq!(p.drop, ["gh-acme"]);
    assert!(p.notes[0].starts_with("Started without gh-acme"), "{p:?}");
    // A repository its owner named and no connection reaches fails it.
    let more = ask(Access::Read, &["stranger/lib"], false);
    assert!(run(&["acme/web"], &["gh-acme"], Some(&more)).is_err());
}

#[test]
fn by_default_an_account_gives_one_connection_and_rather_not_the_one_set_apart() {
    let ci = |repos: &[&str]| {
        with(app("gh-acme-ci", "acme"), |o| {
            o.github_copy = true;
            o.github_workflows = true;
            o.github_repositories = strs(repos);
        })
    };
    let main = |repos: &[&str]| {
        with(app("gh-acme", "acme"), |o| {
            o.github_repositories = strs(repos)
        })
    };
    // Whichever the vault lists first.
    for mine in [[main(&[]), ci(&[])], [ci(&[]), main(&[])]] {
        let p = defaults(&mine, &["acme/web"], &["gh-acme"], None).unwrap();
        assert_eq!(p.parts, [full("gh-acme", &["web"])]);
        assert!(p.drop.contains(&"gh-acme-ci".to_owned()));
        assert!(p.notes[0].starts_with("gh-acme-ci was left out"), "{p:?}");
        // Both, when both are named.
        let p = chosen(&mine, &["acme/web"], &["gh-acme", "gh-acme-ci"], None).unwrap();
        assert_eq!(p.parts.len(), 2);
    }
    // The first one does not reach the repository; the other does.
    let mine = [main(&["docs"]), ci(&[])];
    let p = defaults(&mine, &["acme/web"], &["gh-acme"], None).unwrap();
    assert_eq!(p.parts[0].from, "gh-acme-ci");
}

/// A part is minted only with its connection's own key, for the same
/// installation: one connected again elsewhere leaves its parts behind.
#[test]
fn a_part_of_a_connection_connected_again_elsewhere_is_outgrown() {
    let whole = app("whole", "acme");
    let part = part_cred("p", "acme", "whole", &["web"]);
    assert_eq!(outgrown(&[whole.clone(), part.clone()], &part), None);
    let moved = with(whole, |o| o.github_installation = Some(7));
    let why = outgrown(&[moved, part.clone()], &part).unwrap();
    assert!(why.contains("whole"), "{why}");
}
