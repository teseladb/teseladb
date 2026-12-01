//! The limit of failed password attempts of the node (013, 025 FR-071, FR-076, security review): by user, by
//! address, for a window, and with a bounded memory.

use teseladb_auth::throttle::{
    FailedLogins, MAX_ADDRESSES, MAX_FAILURES_PER_ADDRESS, MAX_FAILURES_PER_USER, MAX_KEYS,
    MAX_USERS, WINDOW_MS, address_of, user_key,
};

#[test]
fn a_user_that_fails_its_limit_is_refused_until_the_window_ends() {
    let mut f = FailedLogins::new();
    let ana = user_key("ana", "admin");
    for i in 0..MAX_FAILURES_PER_USER {
        assert!(!f.refuses(Some("10.0.0.1"), Some(&ana), 0), "attempt {i}");
        f.failed(Some(&format!("10.0.0.{i}")), Some(&ana), 0);
    }
    // From any address: the user's own count.
    assert!(f.refuses(Some("10.9.9.9"), Some(&ana), 1_000));
    assert!(f.refuses(None, Some(&ana), 1_000), "also from a connection without an address");
    let luis = user_key("luis", "admin");
    assert!(!f.refuses(Some("10.9.9.9"), Some(&luis), 1_000), "another user is not refused");
    assert!(!f.refuses(Some("10.0.0.1"), Some(&ana), WINDOW_MS), "the window ended");
}

#[test]
fn an_address_that_fails_its_limit_is_refused_whatever_user_it_names() {
    let mut f = FailedLogins::new();
    for i in 0..MAX_FAILURES_PER_ADDRESS {
        f.failed(Some("10.0.0.1"), Some(&user_key(&format!("user{i}"), "admin")), 0);
    }
    assert!(f.refuses(Some("10.0.0.1"), Some("someone@admin"), 10));
    assert!(f.refuses(Some("10.0.0.1"), None, 10));
    assert!(!f.refuses(Some("10.0.0.2"), Some("someone@admin"), 10));
    assert!(!f.refuses(None, Some("someone@admin"), 10));
}

#[test]
fn a_success_forgets_the_users_failures_but_not_its_addresss() {
    let mut f = FailedLogins::new();
    let ana = user_key("ana", "admin");
    for _ in 0..MAX_FAILURES_PER_USER {
        f.failed(Some("10.0.0.1"), Some(&ana), 0);
    }
    f.succeeded(&ana);
    assert!(!f.refuses(Some("10.0.0.2"), Some(&ana), 1));
    for _ in MAX_FAILURES_PER_USER..MAX_FAILURES_PER_ADDRESS {
        f.failed(Some("10.0.0.1"), None, 1);
    }
    assert!(f.refuses(Some("10.0.0.1"), Some(&ana), 2), "the address kept its count");
}

#[test]
fn failures_after_the_window_start_a_new_one() {
    let mut f = FailedLogins::new();
    for _ in 0..MAX_FAILURES_PER_USER - 1 {
        f.failed(Some("a"), Some("ana@admin"), 0);
    }
    f.failed(Some("a"), Some("ana@admin"), WINDOW_MS + 1);
    assert!(
        !f.refuses(Some("a"), Some("ana@admin"), WINDOW_MS + 2),
        "one failure in the new window"
    );
}

#[test]
fn the_followed_addresses_and_users_are_bounded() {
    let mut f = FailedLogins::new();
    for i in 0..MAX_ADDRESSES {
        f.failed(Some(&format!("{i}")), None, 0);
    }
    assert_eq!(f.followed(), MAX_ADDRESSES);
    // Full and every window still open: a new address is not followed.
    f.failed(Some("new"), None, 1);
    assert_eq!(f.followed(), MAX_ADDRESSES);
    // Once the old windows ended, they make room.
    f.failed(Some("new"), None, WINDOW_MS);
    assert_eq!(f.followed(), 1);
    const { assert!(MAX_ADDRESSES + MAX_USERS <= MAX_KEYS) };
}

/// Security review R54: a client with many addresses (an IPv6 network) fills the addresses the table follows; the
/// users keep their own room, so a user it then guesses from new addresses is still refused after its failures.
#[test]
fn a_flood_of_addresses_leaves_the_users_followed() {
    let mut f = FailedLogins::new();
    for i in 0..MAX_ADDRESSES {
        f.failed(Some(&format!("10.{}.{}.{}", i >> 16, (i >> 8) & 0xff, i & 0xff)), None, 0);
    }
    let ana = user_key("ana", "admin");
    for i in 0..MAX_FAILURES_PER_USER {
        f.failed(Some(&format!("2001:db8:{i:x}::1")), Some(&ana), 1);
    }
    assert!(f.refuses(Some("2001:db8:ffff::1"), Some(&ana), 2), "the user is still followed");
}

/// Security review R54: the addresses of one IPv6 `/64` are one client's, and count together.
#[test]
fn the_addresses_of_one_ipv6_block_count_together() {
    let mut f = FailedLogins::new();
    for i in 0..MAX_FAILURES_PER_ADDRESS {
        f.failed(Some(&format!("2001:db8:0:7:{i:x}::1")), None, 0);
    }
    assert!(f.refuses(Some("2001:db8::7:abcd:0:0:1"), None, 1), "the same /64");
    assert!(
        f.refuses(Some("2001:0db8:0000:0007::9%eth0"), None, 1),
        "written in full, with a zone"
    );
    assert!(!f.refuses(Some("2001:db8:0:8::1"), None, 1), "another /64");
    // An IPv4 address written as IPv6 is that IPv4 address.
    for _ in 0..MAX_FAILURES_PER_ADDRESS {
        f.failed(Some("::ffff:10.0.0.9"), None, 0);
    }
    assert!(f.refuses(Some("10.0.0.9"), None, 1));
    assert!(!f.refuses(Some("10.0.0.8"), None, 1));
}

/// Text that is not an IPv6 address counts as itself, never for the `/64` of an address it resembles.
#[test]
fn text_that_is_not_an_ipv6_address_never_counts_for_a_block() {
    for text in [
        "1::2::3",
        "1:::5",
        ":1:0:0:0:0:0:0:9",
        "1:0:0:0:0:0:0:9:",
        "1:2:3:4:5:6:7:8::",
        "+1::5",
        "1::-5",
    ] {
        let mut f = FailedLogins::new();
        for _ in 0..MAX_FAILURES_PER_ADDRESS {
            f.failed(Some(text), None, 0);
        }
        assert!(f.refuses(Some(text), None, 1), "{text} counts as itself");
        for address in ["1::5", "1::9", "1:2:3:4::1"] {
            assert!(!f.refuses(Some(address), None, 1), "{text} counted for {address}");
        }
    }
}

#[test]
fn every_connection_of_a_client_counts_for_its_ip() {
    assert_eq!(address_of("10.1.2.3:51000"), "10.1.2.3");
    assert_eq!(address_of("[::1]:27017"), "::1");
    assert_eq!(address_of("10.1.2.3"), "10.1.2.3");
    assert_eq!(address_of("/tmp/teseladb.sock"), "/tmp/teseladb.sock");
}
