//! The credentials of the port of Flight SQL against random and damaged input (025 FR-076, FR-079, FR-092): the
//! `authorization` field of `Handshake` (`Basic` of any case and spacing, user and password of any characters,
//! damaged base64) and of the calls after it (`Bearer` with the handshake's token or another), and the table of a
//! connection's tokens under random sequences of handshakes and calls at times that move on, jump past the
//! tokens' life or go back. Nothing panics; a `Basic` field reads as the user and password it encodes or is
//! refused as `UNAUTHENTICATED`; what reads encodes back to the same; a token is the handshake's only with its
//! prefix; and the table never keeps more than [`MAX_TOKENS`], always finds the token it just gave, and never
//! finds one it did not give or one whose life ended.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::collections::BTreeMap;
use std::time::Instant;

use teseladb_auth::users::UserName;
use teseladb_http::grpc::Code;
use teseladb_http::http1::Request;
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

use super::{
    AUTH_DB, MAX_TOKENS, TOKEN_PREFIX, TOKEN_TTL_MS, Tokens, basic_credentials, handshake_token,
    new_token,
};

const CASES: u64 = 20_000;
/// The characters of drawn users and passwords: the separator, spaces and some beyond ASCII among them.
const CHARS: [char; 10] = ['a', 'Z', '0', ':', ' ', '%', '+', '/', 'ñ', '😀'];

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn text(rng: &mut StdRng, most: u8) -> String {
    (0..rng.random_range(0..=most)).map(|_| *fuzz::pick(rng, &CHARS)).collect()
}

fn with_authorization(value: &str) -> Request {
    let mut r = Request::new("POST", "/arrow.flight.protocol.FlightService/Handshake");
    r.headers.push(("authorization".to_owned(), value.to_owned()));
    r
}

/// Checks what the port reads of `value`.
fn check(value: &str) {
    let request = with_authorization(value);
    match basic_credentials(&request) {
        Some(Ok((user, password))) => {
            assert!(!user.is_empty() && !user.contains(':'), "{value:?} gave the user {user:?}");
            let encoded =
                teseladb_x509::pem::base64_encode(format!("{user}:{password}").as_bytes());
            let again = basic_credentials(&with_authorization(&format!("Basic {encoded}")));
            assert_eq!(again.map(Result::ok), Some(Some((user, password))), "{value:?}");
        }
        Some(Err(status)) => assert_eq!(status.code, Code::Unauthenticated, "{value:?}"),
        None => {}
    }
    if let Some(token) = handshake_token(&request) {
        assert!(
            token.starts_with(TOKEN_PREFIX) && value.contains(token),
            "{value:?} gave {token:?}"
        );
    }
}

#[test]
fn basic_fields_of_any_user_and_password_read_back_or_are_refused_as_unauthenticated() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x464c_4155,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (user, password) = (text(rng, 8), text(rng, 12));
            let encoded =
                teseladb_x509::pem::base64_encode(format!("{user}:{password}").as_bytes());
            let scheme = *fuzz::pick(rng, &["Basic", "basic", "BASIC", "Bearer", "Digest", ""]);
            let space = *fuzz::pick(rng, &[" ", " ", "  ", "\t"]);
            let edge = *fuzz::pick(rng, &["", "", " ", "\t"]);
            let value = format!("{edge}{scheme}{space}{encoded}{edge}");
            check(&value);
            // A user without the separator, under the scheme in any case and one space: read as written.
            if scheme.eq_ignore_ascii_case("basic")
                && space == " "
                && edge != "\t"
                && !user.is_empty()
                && !user.contains(':')
            {
                let read = basic_credentials(&with_authorization(&value));
                assert_eq!(read.map(Result::ok), Some(Some((user, password))), "{value:?}");
            }
            // The same field damaged, and a token's field.
            let damaged = fuzz::damage(rng, value.as_bytes(), 3, encoded.as_bytes());
            check(&String::from_utf8_lossy(&damaged));
            let mut random = [0u8; 32];
            rng.fill_bytes(&mut random);
            let token = new_token(&random);
            let bearer = format!("{scheme} {token}");
            check(&bearer);
            if scheme.eq_ignore_ascii_case("bearer") {
                assert_eq!(handshake_token(&with_authorization(&bearer)), Some(token.as_str()));
            }
        },
    );
}

#[test]
fn a_connections_tokens_stay_few_and_sign_in_only_while_they_live() {
    let users = [UserName::new("ana", AUTH_DB), UserName::new("eva", AUTH_DB)];
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x464c_4156,
        CASES / 10,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut tokens = Tokens::default();
            // Every token given, with its tenant, user and end of life.
            let mut given: BTreeMap<String, (u32, UserName, u64)> = BTreeMap::new();
            let mut now: u64 = rng.random_range(0..1_000_000);
            for step in 0..200u32 {
                now = match rng.random_range(0..10u8) {
                    0..=5 => now + rng.random_range(0..60_000u64),
                    6 => now + TOKEN_TTL_MS + rng.random_range(0..TOKEN_TTL_MS),
                    7 => now.saturating_sub(rng.random_range(0..TOKEN_TTL_MS)),
                    _ => now,
                };
                if rng.random_bool(0.4) {
                    let token = if rng.random_bool(0.1) && !given.is_empty() {
                        // A token given before, given again.
                        given.keys().nth(rng.random_range(0..given.len())).cloned().expect("one")
                    } else {
                        format!("{TOKEN_PREFIX}{step}-{}", rng.random::<u32>())
                    };
                    let tenant = rng.random_range(0..3u32);
                    let user = fuzz::pick(rng, &users).clone();
                    tokens.issue(token.clone(), tenant, user.clone(), now);
                    given.insert(token.clone(), (tenant, user.clone(), now + TOKEN_TTL_MS));
                    assert!(tokens.by_token.len() <= MAX_TOKENS, "{} kept", tokens.by_token.len());
                    let found = tokens.find(&token, now).expect("the token just given");
                    assert_eq!((found.tenant, found.user), (tenant, user));
                }
                let asked = if rng.random_bool(0.8) && !given.is_empty() {
                    given.keys().nth(rng.random_range(0..given.len())).cloned().expect("one")
                } else {
                    format!("{TOKEN_PREFIX}never-{}", rng.random::<u32>())
                };
                if let Some(found) = tokens.find(&asked, now) {
                    let (tenant, user, expires) = given.get(&asked).expect("only a token it gave");
                    assert!(*expires > now, "{asked} found after its life ended");
                    assert_eq!((&found.tenant, &found.user), (tenant, user));
                }
            }
        },
    );
}
