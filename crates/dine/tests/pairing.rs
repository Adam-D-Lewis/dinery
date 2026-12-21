use dine::pairing::{CODE_TTL, PairError, Pairings};
use std::time::{Duration, Instant};

#[test]
fn a_code_works_once() {
    let mut p = Pairings::default();
    let now = Instant::now();
    let code = p.create(now);
    assert!(code.len() >= 26, "at least 128 bits: {code}");
    assert!(p.redeem(&code, now).is_ok());
    assert!(matches!(p.redeem(&code, now), Err(PairError::Invalid)));
}

#[test]
fn a_code_expires() {
    let mut p = Pairings::default();
    let now = Instant::now();
    let code = p.create(now);
    assert!(matches!(
        p.redeem(&code, now + CODE_TTL + Duration::from_secs(1)),
        Err(PairError::Invalid)
    ));
}

/// A code is 128 random bits, so guessing cannot find it; wrong guesses,
/// which anyone who knows a machine id can send, never spoil an open code.
#[test]
fn wrong_guesses_never_spoil_an_open_code() {
    let mut p = Pairings::default();
    let now = Instant::now();
    let code = p.create(now);
    for _ in 0..1000 {
        assert!(matches!(
            p.redeem("aaaaaaaaaaaaaaaaaaaaaaaaaa", now),
            Err(PairError::Invalid)
        ));
    }
    assert!(p.redeem(&code, now).is_ok(), "the owner's code was spoiled");
}

#[test]
fn codes_are_unique() {
    let mut p = Pairings::default();
    let now = Instant::now();
    let a = p.create(now);
    let b = p.create(now);
    assert_ne!(a, b);
    assert!(p.redeem(&b, now).is_ok());
    assert!(p.redeem(&a, now).is_ok());
}
