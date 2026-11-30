//! A node dedicated to reads (025 T200; FR-029, FR-082): a non-voting node tagged `workload=analytics` runs its
//! statements with batches of 8,192 rows, the rows of a fold thread, and any other node with 1,024; `sqlBatchRows`
//! set by hand wins on both. Neither the tag alone nor `--non-voting` alone makes a node dedicated.
#![cfg(target_os = "linux")]

use teseladb_server::sql::driver::{WORKLOAD_TAG, batch_rows, is_dedicated};
use teseladb_wire::commands::server_params::SqlParams;

fn tags(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

#[test]
fn only_a_non_voting_node_tagged_for_analytics_is_dedicated() {
    let analytics = tags(&[("dc", "east"), WORKLOAD_TAG]);
    assert!(is_dedicated(true, &analytics));
    assert!(!is_dedicated(false, &analytics), "a voter is never dedicated");
    assert!(!is_dedicated(true, &tags(&[("workload", "oltp")])));
    assert!(!is_dedicated(true, &[]));
}

#[test]
fn a_dedicated_node_runs_batches_of_a_fold_threads_rows_unless_the_parameter_says_otherwise() {
    let params = SqlParams::default();
    assert_eq!(params.batch_rows, 0, "the default depends on the node");
    assert_eq!(batch_rows(&params, false), 1_024);
    assert_eq!(batch_rows(&params, true), 8_192);
    let set = SqlParams { batch_rows: 4_096, ..params };
    assert_eq!((batch_rows(&set, false), batch_rows(&set, true)), (4_096, 4_096));
}
