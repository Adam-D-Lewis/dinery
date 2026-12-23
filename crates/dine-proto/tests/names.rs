//! Names an owner gives an agent or a group (`Request::RenameAgent`,
//! `Request::RenameGroup`): what is kept, and what is refused.

use dine_proto::{MAX_NAME, given_name};

#[test]
fn a_name_is_kept_without_the_spaces_around_it_and_a_blank_one_clears_it() {
    assert_eq!(
        given_name(Some("  Billing fixes ")),
        Ok(Some("Billing fixes".into()))
    );
    assert_eq!(given_name(Some("   ")), Ok(None));
    assert_eq!(given_name(Some("")), Ok(None));
    assert_eq!(given_name(None), Ok(None));
}

#[test]
fn a_name_is_one_line_of_at_most_max_name_characters() {
    let long = "é".repeat(MAX_NAME);
    assert_eq!(given_name(Some(&long)), Ok(Some(long.clone())));
    let err = given_name(Some(&format!("{long}x"))).unwrap_err();
    assert!(err.contains(&MAX_NAME.to_string()), "{err}");
    assert!(given_name(Some("Billing\nfixes")).is_err());
    assert!(given_name(Some("Billing\u{1b}[31mfixes")).is_err());
    // Characters that hide or reorder text, or break the line: a name
    // reads as what it is.
    for c in ['\u{202e}', '\u{200b}', '\u{2028}', '\u{2029}', '\u{feff}'] {
        assert!(
            given_name(Some(&format!("Billing{c}fixes"))).is_err(),
            "{c:?}"
        );
    }
}
