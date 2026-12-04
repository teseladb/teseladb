//! A node dedicated to reads (025 T200; FR-029, FR-082): a non-voting node tagged `workload=analytics`. Its
//! statements run with batches of 8,192 rows, the rows of a fold thread, as those of any other node do since a
//! batch holds a run of column blocks everywhere (FR-029; a reactor used 1,024); `sqlBatchRows` set by hand wins on
//! both. Neither the tag alone nor `--non-voting` alone makes a node dedicated.
#![cfg(target_os = "linux")]

mod common;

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
fn every_node_runs_batches_of_a_fold_threads_rows_unless_the_parameter_says_otherwise() {
    let params = SqlParams::default();
    assert_eq!(params.batch_rows, 0, "unset: the node's default");
    assert_eq!(batch_rows(&params, false), 8_192);
    assert_eq!(batch_rows(&params, true), 8_192);
    let set = SqlParams { batch_rows: 4_096, ..params };
    assert_eq!((batch_rows(&set, false), batch_rows(&set, true)), (4_096, 4_096));
}

/// 025 FR-082, T200: on a node dedicated to reads the SQL's scheduling group has the shares of the engine's main group,
/// so its fragments meet no competition on any reactor; elsewhere `sqlShares`.
#[test]
fn a_dedicated_node_gives_the_sql_group_the_shares_of_the_main_group() {
    use teseladb_server::sql::driver::{DEDICATED_SHARES, group_shares};
    let params = SqlParams::default();
    assert_eq!(group_shares(&params, true), DEDICATED_SHARES);
    assert_eq!(DEDICATED_SHARES, 1000.0, "the engine's main group");
    let set = SqlParams { shares: 250, ..params };
    assert_eq!(group_shares(&set, false), 250.0);
    assert_eq!(group_shares(&set, true), DEDICATED_SHARES);
}

/// 025 FR-029, FR-082, T200: a leaf fragment on a node dedicated to reads takes the batches of that node (its
/// `sqlBatchRows`, or 8,192), whatever rows its coordinator asked for; on any other node the coordinator's.
#[test]
fn a_leaf_fragment_on_a_dedicated_node_takes_that_nodes_batches() {
    use teseladb_server::sql::driver::leaf_batch_rows;
    let own = SqlParams::default();
    assert_eq!(leaf_batch_rows(1_024, &own, true), 8_192);
    assert_eq!(leaf_batch_rows(1_024, &own, false), 1_024);
    let set = SqlParams { batch_rows: 2_048, ..own };
    assert_eq!(leaf_batch_rows(1_024, &set, true), 2_048, "the dedicated node's own parameter");
    assert_eq!(leaf_batch_rows(0, &own, false), 1, "never an empty batch");
}

/// FR-028, FR-084: the fragments and keyed stages a node hosts take the shares of their group and the budget of
/// their steps from that node's parameters as `setParameter` left them, not from the defaults.
#[test]
fn the_fragments_a_node_hosts_take_its_parameters_as_set_parameter_left_them() {
    use teseladb_bson::Document;
    use teseladb_io::engine::disk::DiskPlace;
    use teseladb_server::node::Node;
    let node = Node::start(common::config(Vec::new()), DiskPlace::Memory, None).expect("a node");
    assert!(node.wait_ready(common::READY));
    let mut c = common::Client::new(&node);
    let set = Document::new()
        .with("setParameter", 1)
        .with("sqlStepBudgetMicros", 700)
        .with("sqlShares", 300);
    let r = c.run("admin", set);
    assert!(common::ok(&r), "{r:?}");
    let live = teseladb_server::sql_host::live_params();
    assert_eq!((live.step_budget_micros, live.shares), (700, 300));
    node.stop();
}
