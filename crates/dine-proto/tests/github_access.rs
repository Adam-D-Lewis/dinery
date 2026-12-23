//! The words and rules of limited GitHub access.

use dine_proto::github_access::{Access, Ask, Level, PERMISSIONS, all, repo, repo_name};

fn of(a: &str, workflows: bool) -> Result<String, String> {
    let a: Access = a.parse()?;
    a.of(&all(workflows))
        .map(|p| serde_json::to_string(&p).unwrap())
}

#[test]
fn full_is_all_the_connection_may_do_and_read_changes_nothing() {
    assert_eq!(Access::Full.of(&all(false)).unwrap(), all(false));
    assert_eq!(Access::Full.of(&all(true)).unwrap(), all(true));
    assert!(!all(false).contains_key("workflows"));
    for workflows in [false, true] {
        let read = Access::Read.of(&all(workflows)).unwrap();
        assert!(read.values().all(|l| *l == Level::Read), "{read:?}");
        assert!(!read.contains_key("workflows"), "GitHub has no such access");
        assert_eq!(read.len(), 5);
    }
}

#[test]
fn custom_is_what_is_listed_and_never_more_than_the_connection_may_do() {
    assert_eq!(
        of("contents=write, issues=read", false).unwrap(),
        r#"{"contents":"write","issues":"read"}"#
    );
    assert!(of("workflows=write,contents=write", true).is_ok());
    assert!(of("workflows=write,contents=write", false).is_err());
    let reading = Access::Read.of(&all(false)).unwrap();
    let write: Access = "contents=write".parse().unwrap();
    let e = write.of(&reading).unwrap_err();
    assert!(e.contains("may only read contents"), "{e}");
    // Full and Read of a narrower connection are as narrow.
    assert_eq!(Access::Full.of(&reading).unwrap(), reading);
    let issues: Access = "issues=read".parse().unwrap();
    let issues = issues.of(&all(false)).unwrap();
    assert_eq!(Access::Read.of(&issues).unwrap(), issues);
}

#[test]
fn a_permission_the_app_does_not_have_is_refused() {
    for (bad, says) in [
        ("administration=write", "not a permission"),
        ("actions=write", "only read"),
        ("workflows=read", "only write"),
        ("contents=admin", "not read or write"),
        ("contents", "PERMISSION=read|write"),
        ("", "at least one"),
    ] {
        let e = bad.parse::<Access>().unwrap_err();
        assert!(e.contains(says), "{bad}: {e}");
    }
    // And one that comes over the wire, not through the parser.
    let a: Access =
        serde_json::from_str(r#"{"level":"custom","permissions":{"administration":"write"}}"#)
            .unwrap();
    assert!(a.check().is_err());
    assert!(a.of(&all(true)).is_err());
}

#[test]
fn an_access_reads_back_as_it_was_written() {
    for a in [Access::Full, Access::Read, "contents=read".parse().unwrap()] {
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(serde_json::from_str::<Access>(&json).unwrap(), a, "{json}");
    }
    assert_eq!(
        serde_json::from_str::<Ask>("{}").unwrap(),
        Ask::default(),
        "full access to the agent's own repositories"
    );
}

#[test]
fn a_repository_is_a_name_or_its_address() {
    assert_eq!(repo("acme/web").unwrap(), "acme/web");
    assert_eq!(repo("https://github.com/acme/web.git").unwrap(), "acme/web");
    for bad in [
        "acme",
        "acme/",
        "/web",
        "acme/web/pulls",
        "a b/c",
        "acme/..",
        "-a/b",
        "https://github.com.evil.example/acme/web",
    ] {
        assert!(repo(bad).is_err(), "{bad}");
    }
    for bad in ["", ".", "..", "a/b", "a b", "a\"b"] {
        assert!(!repo_name(bad), "{bad}");
    }
}

#[test]
fn every_permission_can_be_given() {
    for p in PERMISSIONS {
        assert!(p.least <= p.most, "{}", p.id);
    }
}
