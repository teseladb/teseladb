//! A statement runs with what the node fixes for it (025 FR-040): `now()` is its instant, and `random()` draws from
//! its seed, so the same seed gives the same rows and another seed other values.

mod sql;

use sql::{Catalogue, text_rows};
use teseladb_columns::account::MemoryAccount;
use teseladb_sqlexec::operator::StatementEnv;

fn env(seed: u64) -> StatementEnv {
    StatementEnv::new(1_700_000_000_000_000, seed, MemoryAccount::new(1 << 30))
}

#[test]
fn now_is_the_instant_of_the_statement_and_random_repeats_with_its_seed() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT _id, random(), now() FROM users ORDER BY _id LIMIT 50";
    let (first, _) = catalogue.run_in(sql, Some(7), &env(9)).expect("a run");
    let (second, _) = catalogue.run_in(sql, None, &env(9)).expect("a run");
    let (other, _) = catalogue.run_in(sql, None, &env(10)).expect("a run");
    assert_eq!(text_rows(&first), text_rows(&second));
    assert_ne!(text_rows(&first), text_rows(&other));
    assert!(
        text_rows(&first).iter().all(|row| row.ends_with("|1700000000000000000")),
        "{:?}",
        text_rows(&first)[0]
    );
}
