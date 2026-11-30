//! The loop of the fuzzing targets (025 FR-092, SC-014): a fixed number of inputs without a budget, the batch of
//! one seed when it is replayed, until the seconds are spent with a budget, and a failing input stops the run;
//! the mutations stay inside what they were given.

use std::cell::Cell;
use std::time::Duration;

use teseladb_sqltest::fuzz::{BATCH, Budget, damage, pick, random_bytes, run};
use teseladb_sqltest::rand::StdRng;

fn never() -> Duration {
    Duration::ZERO
}

#[test]
fn without_a_budget_a_target_runs_its_fixed_number_of_inputs_in_whole_batches() {
    let mut seen = 0u64;
    let done = run(Budget::default(), 7, 1_000, never, |_| seen += 1);
    assert_eq!(done, 1_000);
    assert_eq!(seen, 1_000);
    let done = run(Budget::default(), 7, 1_050, never, |_| {});
    assert_eq!(done, 1_100, "the last batch runs whole");
}

#[test]
fn a_target_of_fewer_inputs_than_a_batch_runs_just_those() {
    let mut seen = 0u64;
    let done = run(Budget::default(), 7, 8, never, |_| seen += 1);
    assert_eq!((done, seen), (8, 8));
}

#[test]
fn the_same_seed_draws_the_same_inputs() {
    let draw = |budget| {
        let mut values = Vec::new();
        run(budget, 11, 300, never, |rng: &mut StdRng| values.push(rng.random::<u64>()));
        values
    };
    assert_eq!(draw(Budget::default()), draw(Budget::default()));
    let replayed = draw(Budget { secs: None, replay: Some(12) });
    assert_eq!(replayed.len() as u64, BATCH, "a replay runs one batch");
    let all = draw(Budget::default());
    assert_eq!(
        replayed[..],
        all[BATCH as usize..2 * BATCH as usize],
        "the second batch of a fixed run is seed 12"
    );
}

#[test]
fn with_a_budget_a_target_runs_until_its_seconds_are_spent() {
    let clock = Cell::new(0u64);
    let elapsed = || {
        clock.set(clock.get() + 1);
        Duration::from_secs(clock.get())
    };
    let done = run(Budget { secs: Some(5), replay: None }, 1, 10, elapsed, |_| {});
    assert_eq!(done, 5 * BATCH, "a batch per second of the fake clock, past the fixed 10");
}

#[test]
fn a_budget_reads_numbers_and_ignores_the_rest() {
    assert_eq!(
        Budget::parse(Some("86400"), Some(" 42 ")),
        Budget { secs: Some(86_400), replay: Some(42) }
    );
    assert_eq!(Budget::parse(Some("a day"), None), Budget::default());
}

#[test]
#[should_panic(expected = "the decoder broke")]
fn a_failing_input_stops_the_run_with_its_own_failure() {
    let mut count = 0;
    run(Budget::default(), 3, 1_000, never, |_| {
        count += 1;
        assert!(count < 150, "the decoder broke");
    });
}

#[test]
fn damaged_bytes_are_changed_and_bounded() {
    let mut rng = StdRng::seed_from_u64(5);
    let good: Vec<u8> = (0..64).collect();
    let other = b"another input";
    let mut changed = 0;
    for _ in 0..2_000 {
        let bad = damage(&mut rng, &good, 4, other);
        assert!(bad.len() <= good.len() + 4 * other.len().max(4));
        changed += usize::from(bad != good);
    }
    assert!(changed > 1_900, "{changed} of 2000 changed");
    // Nothing to damage still gives bytes.
    let _ = damage(&mut rng, &[], 4, &[]);
}

#[test]
fn random_bytes_and_picks_stay_in_their_bounds() {
    let mut rng = StdRng::seed_from_u64(6);
    for _ in 0..500 {
        assert!(random_bytes(&mut rng, 32).len() < 32);
        assert!([1, 2, 3].contains(pick(&mut rng, &[1, 2, 3])));
    }
    assert!(random_bytes(&mut rng, 0).is_empty());
}
