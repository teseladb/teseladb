//! Cases of the battery of the reference with several sessions (033 SC-001), with its files as they are.

#[path = "../cluster/mod.rs"]
mod cluster;
mod node;
mod rows;
mod serial;
mod talk;

use teseladb_rel_testkit::isolation::{Spec, run};

fn told(spec: &str) -> String {
    let spec = Spec::parse(spec).unwrap();
    run(&spec, &mut node::Node::new(spec.sessions.len())).unwrap_or_else(|e| panic!("{e}"))
}

/// Compares what a case writes with what it has to write, line by line.
fn same(told: &str, expected: &str) {
    let lines = |text: &str| text.lines().map(str::trim_end).map(str::to_owned).collect::<Vec<_>>();
    let (told, expected) = (lines(told), lines(expected));
    let at = told.iter().zip(&expected).position(|(a, b)| a != b);
    let at = at.or((told.len() != expected.len()).then(|| told.len().min(expected.len())));
    if let Some(at) = at {
        let from = told[..at].iter().rposition(|l| l.starts_with("starting")).unwrap_or(0);
        let some = |lines: &[String]| lines[from..lines.len().min(at + 12)].join("\n");
        panic!("line {}\n--- told\n{}\n--- expected\n{}", at + 1, some(&told), some(&expected));
    }
}

macro_rules! cases {
    ($($test:ident $file:literal)*) => {$(
        #[test]
        fn $test() {
            let spec = include_str!(concat!("cases/", $file, ".spec"));
            same(&told(spec), include_str!(concat!("cases/", $file, ".out")));
        }
    )*};
}

cases! {
    aborted_keyrevoke "aborted-keyrevoke"
    deadlock_hard "deadlock-hard"
    deadlock_simple "deadlock-simple"
    deadlock_soft "deadlock-soft"
    deadlock_soft_2 "deadlock-soft-2"
    deadlock_soft_advisory "deadlock-soft-advisory"
    delete_abort_savept "delete-abort-savept"
    delete_abort_savept_2 "delete-abort-savept-2"
    lock_nowait "lock-nowait"
    lock_update_traversal "lock-update-traversal"
    multixact_no_deadlock "multixact-no-deadlock"
    multixact_no_forget "multixact-no-forget"
    nowait "nowait"
    nowait_2 "nowait-2"
    nowait_3 "nowait-3"
    nowait_4 "nowait-4"
    propagate_lock_delete "propagate-lock-delete"
    read_only_anomaly "read-only-anomaly"
    skip_locked "skip-locked"
    skip_locked_2 "skip-locked-2"
    skip_locked_3 "skip-locked-3"
    skip_locked_4 "skip-locked-4"
    timeouts "timeouts"
    tuplelock_conflict "tuplelock-conflict"
    tuplelock_upgrade_no_deadlock "tuplelock-upgrade-no-deadlock"
    update_locked_tuple "update-locked-tuple"
    lock_committed_keyupdate "lock-committed-keyupdate"
    lock_committed_update "lock-committed-update"
    lock_update_delete "lock-update-delete"
    read_write_unique "read-write-unique"
    read_write_unique_2 "read-write-unique-2"
    simple_write_skew "simple-write-skew"
    tuplelock_update "tuplelock-update"
}

macro_rules! serial {
    ($($test:ident $file:literal $count:literal $all:literal $($without:literal)*)*) => {$(
        #[test]
        fn $test() {
            let spec = include_str!(concat!("cases/", $file, ".spec"));
            assert_eq!(serial::check(spec, &[$($without),*]), ($count, $all));
        }
    )*};
}

// How many orders each one has, and in how many of them all the transactions commit.
serial! {
    classroom_scheduling "classroom-scheduling" 20 2
    project_manager "project-manager" 20 2
    total_cash "total-cash" 20 2
    two_ids "two-ids" 90 60
    read_only_anomaly_2 "read-only-anomaly-2" 2 0
    read_only_anomaly_3 "read-only-anomaly-3" 1 0
    serializable_parallel "serializable-parallel" 2 0
    update_conflict_out "update-conflict-out" 2 0
    referential_integrity "referential-integrity" 35 2
    receipt_report "receipt-report" 210 140
    temporal_range_integrity "temporal-range-integrity" 20 2
    read_write_unique_4 "read-write-unique-4" 3 0
    prepared_transactions "prepared-transactions" 1432 0 "check"
}
