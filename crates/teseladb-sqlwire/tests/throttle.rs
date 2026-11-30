//! The limit of failed password attempts of the ports of the SQL (025 FR-071, FR-076, security review): by user,
//! by address, for a window, and with a bounded memory.

use teseladb_sqlwire::throttle::{
    FailedLogins, MAX_FAILURES_PER_ADDRESS, MAX_FAILURES_PER_USER, MAX_KEYS, WINDOW_MS,
};

#[test]
fn a_user_that_fails_its_limit_is_refused_until_the_window_ends() {
    let mut f = FailedLogins::new();
    for i in 0..MAX_FAILURES_PER_USER {
        assert!(!f.refuses("10.0.0.1", Some("ana@admin"), 0), "attempt {i}");
        f.failed(&format!("10.0.0.{i}"), Some("ana@admin"), 0);
    }
    // From any address: the user's own count.
    assert!(f.refuses("10.9.9.9", Some("ana@admin"), 1_000));
    assert!(!f.refuses("10.9.9.9", Some("luis@admin"), 1_000), "another user is not refused");
    assert!(!f.refuses("10.0.0.1", Some("ana@admin"), WINDOW_MS), "the window ended");
}

#[test]
fn an_address_that_fails_its_limit_is_refused_whatever_user_it_names() {
    let mut f = FailedLogins::new();
    for i in 0..MAX_FAILURES_PER_ADDRESS {
        f.failed("10.0.0.1", Some(&format!("user{i}@admin")), 0);
    }
    assert!(f.refuses("10.0.0.1", Some("someone@admin"), 10));
    assert!(f.refuses("10.0.0.1", None, 10));
    assert!(!f.refuses("10.0.0.2", Some("someone@admin"), 10));
}

#[test]
fn a_success_forgets_the_users_failures_but_not_its_addresss() {
    let mut f = FailedLogins::new();
    for _ in 0..MAX_FAILURES_PER_USER {
        f.failed("10.0.0.1", Some("ana@admin"), 0);
    }
    f.succeeded("ana@admin");
    assert!(!f.refuses("10.0.0.2", Some("ana@admin"), 1));
    for _ in MAX_FAILURES_PER_USER..MAX_FAILURES_PER_ADDRESS {
        f.failed("10.0.0.1", None, 1);
    }
    assert!(f.refuses("10.0.0.1", Some("ana@admin"), 2), "the address kept its count");
}

#[test]
fn failures_after_the_window_start_a_new_one() {
    let mut f = FailedLogins::new();
    for _ in 0..MAX_FAILURES_PER_USER - 1 {
        f.failed("a", Some("ana@admin"), 0);
    }
    f.failed("a", Some("ana@admin"), WINDOW_MS + 1);
    assert!(!f.refuses("a", Some("ana@admin"), WINDOW_MS + 2), "one failure in the new window");
}

#[test]
fn the_followed_addresses_and_users_are_bounded() {
    let mut f = FailedLogins::new();
    for i in 0..MAX_KEYS {
        f.failed(&format!("{i}"), None, 0);
    }
    assert_eq!(f.followed(), MAX_KEYS);
    // Full and every window still open: a new address is not followed.
    f.failed("new", None, 1);
    assert_eq!(f.followed(), MAX_KEYS);
    // Once the old windows ended, they make room.
    f.failed("new", None, WINDOW_MS);
    assert_eq!(f.followed(), 1);
}
