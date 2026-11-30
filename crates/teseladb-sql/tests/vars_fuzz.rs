//! The variables of a session against random names and values (025 FR-077, FR-092): `SET`, the start's settings,
//! `RESET` and `SHOW` in any order. Nothing panics; a name or a value with a NUL is always refused, with a message
//! that carries no NUL, and changes nothing; and no variable ever holds a NUL, which would end the BI protocol's
//! strings (`ParameterStatus`, `SHOW`'s rows).
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::Instant;

use teseladb_sql::vars::Vars;
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

const CASES: u64 = if cfg!(miri) { 50 } else { 20_000 };
const NAMES: [&str; 8] = [
    "application_name",
    "TimeZone",
    "time zone",
    "statement_timeout",
    "database",
    "DateStyle",
    "teseladb.optimizer.max_passes",
    "x",
];
const CHARS: [char; 10] = ['a', '0', '5', ' ', '+', ':', '/', '\0', 'ñ', 's'];

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn text(rng: &mut StdRng) -> String {
    (0..rng.random_range(0..8u8)).map(|_| *fuzz::pick(rng, &CHARS)).collect()
}

fn name(rng: &mut StdRng) -> String {
    if rng.random_bool(0.8) { (*fuzz::pick(rng, &NAMES)).to_owned() } else { text(rng) }
}

#[test]
fn no_variable_ever_holds_a_nul_and_a_refusal_never_echoes_one() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5641_5253,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let settings: Vec<(String, String)> =
                (0..rng.random_range(0..3u8)).map(|_| (name(rng), text(rng))).collect();
            let nul_at_start = settings.iter().any(|(n, v)| n.contains('\0') || v.contains('\0'));
            let mut vars = match Vars::new(settings) {
                Ok(vars) => {
                    assert!(!nul_at_start, "a start with a NUL was taken");
                    vars
                }
                Err(refused) => {
                    assert!(!refused.to_string().contains('\0'), "{refused}");
                    Vars::default()
                }
            };
            for _ in 0..rng.random_range(1..12u8) {
                let (n, v) = (name(rng), text(rng));
                match rng.random_range(0..4u8) {
                    0 | 1 => {
                        let before = vars.clone();
                        match vars.set(&n, &v) {
                            Ok(()) => {
                                assert!(!n.contains('\0') && !v.contains('\0'), "{n:?} {v:?}");
                            }
                            Err(refused) => {
                                assert!(!refused.to_string().contains('\0'), "{refused}");
                                assert_eq!(vars, before, "a refused value changes nothing");
                            }
                        }
                    }
                    2 => vars.reset(&n),
                    _ => vars.reset_all(),
                }
                for (shown_name, value) in vars.all() {
                    assert!(!shown_name.contains('\0') && !value.contains('\0'), "{shown_name:?}");
                }
            }
        },
    );
}
