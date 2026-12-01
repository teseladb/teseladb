//! The `?` placeholders of the JDBC drivers as `$n` (025 FR-076, `flight::placeholders`) against any statement
//! text (025 FR-092): statements put together from pieces whose answer is known (placeholders, escaped
//! operators, quotes, escape strings, dollar quotes, quoted names, comments that nest or end at the line), and
//! any text at all. The mapper never panics; a statement of pieces comes out as its pieces say; a statement that
//! numbers its parameters already, or has no `?` outside quotes and comments, comes out as it went in; and a `?`
//! glued to a name's character or a `$` (`a?`, `x$?`, `c??`) is that token's, never a placeholder.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::borrow::Cow;
use std::time::Instant;

use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;
use teseladb_sqlwire::flight::placeholders::numbered;

const CASES: u64 = if cfg!(miri) { 200 } else { 100_000 };

/// Pieces that the mapper leaves as they are wherever they stand: a `?` glued to a name's character or a `$` is
/// that token's, not a placeholder.
const KEPT: [&str; 27] = [
    "a?",
    "x$?",
    "c??",
    "10?",
    "ñ?",
    "SELECT",
    "FROM t",
    "WHERE",
    "a",
    "a$1",
    "ñandú",
    "=",
    "(",
    ")",
    ",",
    "12",
    "'a?b'",
    "'it''s ?'",
    "E'x\\'?'",
    "\"c?\"",
    "`c?`",
    "$$ ? $$",
    "$tag$ ? $$ ? $tag$",
    "/* a /* ? */ ? */",
    "-- ? ?\n",
    "'$1'",
    "$q$ $2 $q$",
];

/// The characters of the random texts: the ones the mapper reads, a few others, and some beyond ASCII.
const CHARS: [char; 22] = [
    '?', '$', '\'', '"', '`', '-', '/', '*', '\\', '\n', 'e', 'E', '1', '0', 'a', '_', ' ', ',',
    'ñ', '字', '😀', '\0',
];

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// A statement of pieces, what the mapper must give for it, and whether it holds a placeholder (a `?` piece of its
/// own, not one inside a quote or a dollar quote, nor an escaped `??`).
fn pieces(rng: &mut StdRng) -> (String, String, bool) {
    let numbers_already = rng.random_bool(0.1);
    let (mut text, mut expected) = (Vec::new(), Vec::new());
    let mut number = 0;
    for _ in 0..rng.random_range(0..24u8) {
        match rng.random_range(0..6u8) {
            0 => {
                number += 1;
                text.push("?".to_owned());
                expected.push(format!("${number}"));
            }
            1 => {
                text.push("??".to_owned());
                expected.push("?".to_owned());
            }
            _ => {
                let piece = (*fuzz::pick(rng, &KEPT)).to_owned();
                expected.push(piece.clone());
                text.push(piece);
            }
        }
    }
    if numbers_already {
        text.push("$3".to_owned());
    }
    let text = text.join(" ");
    let changes = text.split(' ').any(|piece| piece == "?" || piece == "??");
    let expected = if numbers_already || !changes { text.clone() } else { expected.join(" ") };
    (text, expected, number > 0)
}

fn random_text(rng: &mut StdRng) -> String {
    (0..rng.random_range(0..64u8)).map(|_| *fuzz::pick(rng, &CHARS)).collect()
}

#[test]
fn a_statement_of_known_pieces_is_numbered_as_its_pieces_say() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x504c_4143,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (text, expected, placeholder) = pieces(rng);
            let out = numbered(&text);
            assert_eq!(out, expected, "{text:?}");
            // With a placeholder, what it gives numbers its parameters: mapped again, it stays as it is. Without one,
            // an escaped `??` came out as a `?`, which a second mapping reads as a placeholder, as the drivers do: the
            // escape holds for one pass.
            if placeholder {
                assert!(matches!(numbered(&out), Cow::Borrowed(_)), "{text:?} gave {out:?}");
            }
        },
    );
}

#[test]
fn any_text_is_numbered_without_a_panic_and_left_as_it_is_without_a_question_mark() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x504c_4144,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let text = random_text(rng);
            let out = numbered(&text);
            // When every run of `?` starts right after a name's character or a `$`, none is a placeholder.
            let word = |p: char| {
                p.is_ascii_alphanumeric() || matches!(p, '_' | '$' | '#' | '@') || !p.is_ascii()
            };
            let mut previous: Option<char> = None;
            let mut glued = true;
            for c in text.chars() {
                if c == '?' && previous != Some('?') && !previous.is_some_and(word) {
                    glued = false;
                }
                previous = Some(c);
            }
            if glued {
                assert!(matches!(out, Cow::Borrowed(_)), "{text:?} gave {out:?}");
            }
            match &out {
                Cow::Borrowed(same) => assert_eq!(*same, text),
                // Only `?` changes: every other character is kept, in order.
                Cow::Owned(mapped) => {
                    let others = |s: &str| s.chars().filter(|c| *c != '?').collect::<String>();
                    let mut rest = others(mapped);
                    for c in others(&text).chars() {
                        let at = rest.find(c).unwrap_or_else(|| {
                            panic!("{text:?} gave {mapped:?}: its {c:?} went away")
                        });
                        rest = rest[at + c.len_utf8()..].to_owned();
                    }
                }
            }
        },
    );
}

#[test]
fn damaged_statements_of_pieces_are_numbered_without_a_panic() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x504c_4145,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (a, _, _) = pieces(rng);
            let (b, _, _) = pieces(rng);
            let damaged = fuzz::damage(rng, a.as_bytes(), 4, b.as_bytes());
            let text = String::from_utf8_lossy(&damaged);
            if let Cow::Borrowed(same) = numbered(&text) {
                assert_eq!(same, text);
            }
        },
    );
}
