//! The cut of a physical plan into stages (025 FR-039, FR-043): every keyed stage has its exchange by hash, a join
//! without equality broadcasts its small side, what has no key is gathered at the coordinator, no keyed stage runs
//! whole on one core, the coordinator only gathers, sorts and delivers, and `EXPLAIN` shows the stages, the
//! exchanges and the leaf fragments by range.

use teseladb_sqlexec::stage::{
    Cluster, ExchangeKind, JoinKind, PlanNode, RangeInfo, StageKind, StagedPlan, cut, explain,
};

fn scan(collection: &str, ranges: usize, rows_per_range: u64) -> PlanNode {
    PlanNode::Scan {
        collection: collection.to_owned(),
        columns: vec!["a".to_owned(), "b".to_owned()],
        ranges: (0..ranges)
            .map(|i| RangeInfo { id: i as u64 + 1, node: (i % 3) as u32, rows: rows_per_range })
            .collect(),
    }
}

fn cluster() -> Cluster {
    Cluster::new(vec![4, 4, 4])
}

fn keyed_stages(plan: &StagedPlan) -> Vec<&teseladb_sqlexec::stage::Stage> {
    plan.stages.iter().filter(|stage| matches!(stage.kind, StageKind::Partitioned { .. })).collect()
}

/// The coordinator only gathers what reaches it, merges sorted runs, applies the final limit, finishes the
/// aggregates without keys and the windows without partition, and delivers.
fn assert_coordinator_only_gathers(plan: &StagedPlan) {
    let coordinator = plan
        .stages
        .iter()
        .find(|stage| stage.kind == StageKind::Coordinator)
        .expect("a coordinator");
    for op in &coordinator.operators {
        let name = op.split(['(', ' ']).next().unwrap_or("");
        assert!(
            ["Gather", "SortedMerge", "Limit", "FinalAggregate", "Window", "Deliver"]
                .contains(&name),
            "the coordinator runs {op}"
        );
    }
    assert_eq!(coordinator.operators.last().map(String::as_str), Some("Deliver"));
}

fn assert_keyed_stages_spread(plan: &StagedPlan, cluster: &Cluster) {
    for stage in keyed_stages(plan) {
        let StageKind::Partitioned { partitions } = &stage.kind else { unreachable!() };
        assert_eq!(partitions.len(), cluster.cores(), "stage {} runs on every core", stage.id);
        assert!(partitions.len() > 1, "no keyed stage runs whole on one core");
        let into = plan.exchanges.iter().filter(|exchange| exchange.to == stage.id);
        assert!(
            into.clone().any(|exchange| matches!(exchange.kind, ExchangeKind::Hash { .. })),
            "stage {} has its exchange by hash",
            stage.id
        );
    }
}

#[test]
fn an_aggregation_by_key_is_partial_at_the_leaves_and_final_by_the_hash_of_its_key() {
    let plan = PlanNode::Aggregate {
        input: Box::new(scan("events", 6, 1_000_000)),
        group_by: vec!["a".to_owned()],
        aggregates: vec!["count(*)".to_owned()],
    };
    let staged = cut(&plan, &cluster()).expect("stages");
    assert_keyed_stages_spread(&staged, &cluster());
    assert_coordinator_only_gathers(&staged);
    let leaf = staged
        .stages
        .iter()
        .find(|stage| matches!(stage.kind, StageKind::Leaf { .. }))
        .expect("a leaf");
    assert!(
        leaf.operators.iter().any(|op| op.starts_with("PartialAggregate")),
        "{:?}",
        leaf.operators
    );
    assert!(
        staged
            .exchanges
            .iter()
            .any(|exchange| exchange.kind == ExchangeKind::Hash { keys: vec!["a".to_owned()] })
    );
}

#[test]
fn an_aggregation_without_keys_is_gathered_at_the_coordinator() {
    let plan = PlanNode::Aggregate {
        input: Box::new(scan("events", 4, 10)),
        group_by: Vec::new(),
        aggregates: vec!["sum(b)".to_owned()],
    };
    let staged = cut(&plan, &cluster()).expect("stages");
    assert!(keyed_stages(&staged).is_empty());
    assert!(staged.exchanges.iter().any(|exchange| exchange.kind == ExchangeKind::Gather));
    assert_coordinator_only_gathers(&staged);
}

#[test]
fn an_equi_join_repartitions_both_sides_by_the_hash_of_their_keys() {
    let plan = PlanNode::Join {
        left: Box::new(scan("orders", 6, 1_000_000)),
        right: Box::new(scan("users", 3, 1_000_000)),
        kind: JoinKind::Inner,
        on: vec![("user_id".to_owned(), "id".to_owned())],
        filter: None,
    };
    let staged = cut(&plan, &cluster()).expect("stages");
    assert_keyed_stages_spread(&staged, &cluster());
    let hashes: Vec<_> = staged
        .exchanges
        .iter()
        .filter_map(|exchange| match &exchange.kind {
            ExchangeKind::Hash { keys } => Some(keys.clone()),
            _ => None,
        })
        .collect();
    assert!(
        hashes.contains(&vec!["user_id".to_owned()]) && hashes.contains(&vec!["id".to_owned()]),
        "{hashes:?}"
    );
    assert_coordinator_only_gathers(&staged);
}

#[test]
fn a_join_without_equality_broadcasts_its_small_side() {
    let plan = PlanNode::Join {
        left: Box::new(scan("big", 6, 1_000_000)),
        right: Box::new(scan("small", 1, 50)),
        kind: JoinKind::Inner,
        on: Vec::new(),
        filter: Some("big.a < small.b".to_owned()),
    };
    let staged = cut(&plan, &cluster()).expect("stages");
    let broadcast = staged
        .exchanges
        .iter()
        .find(|exchange| exchange.kind == ExchangeKind::Broadcast)
        .expect("a broadcast");
    let from = &staged.stages[broadcast.from];
    let StageKind::Leaf { collection, .. } = &from.kind else {
        panic!("the broadcast comes from a leaf")
    };
    assert_eq!(collection, "small");
    assert_coordinator_only_gathers(&staged);
}

#[test]
fn a_window_by_partition_is_spread_and_one_without_partition_runs_at_the_coordinator() {
    let by_partition = PlanNode::Window {
        input: Box::new(scan("events", 6, 1000)),
        partition_by: vec!["a".to_owned()],
        order_by: vec!["b".to_owned()],
        functions: vec!["row_number()".to_owned()],
    };
    let staged = cut(&by_partition, &cluster()).expect("stages");
    assert_keyed_stages_spread(&staged, &cluster());
    assert_coordinator_only_gathers(&staged);
    let whole = PlanNode::Window {
        input: Box::new(scan("events", 6, 1000)),
        partition_by: Vec::new(),
        order_by: vec!["b".to_owned()],
        functions: vec!["rank()".to_owned()],
    };
    let staged = cut(&whole, &cluster()).expect("stages");
    assert!(keyed_stages(&staged).is_empty());
    assert_coordinator_only_gathers(&staged);
}

#[test]
fn an_order_with_a_limit_sorts_at_the_leaves_and_merges_at_the_coordinator() {
    let plan = PlanNode::Sort {
        input: Box::new(scan("events", 6, 1000)),
        keys: vec!["b DESC".to_owned()],
        fetch: Some(10),
    };
    let staged = cut(&plan, &cluster()).expect("stages");
    let leaf = staged
        .stages
        .iter()
        .find(|stage| matches!(stage.kind, StageKind::Leaf { .. }))
        .expect("a leaf");
    assert!(leaf.operators.iter().any(|op| op.starts_with("TopK")), "{:?}", leaf.operators);
    let coordinator = staged
        .stages
        .iter()
        .find(|stage| stage.kind == StageKind::Coordinator)
        .expect("coordinator");
    assert!(
        coordinator.operators.iter().any(|op| op.starts_with("SortedMerge")),
        "{:?}",
        coordinator.operators
    );
    assert_coordinator_only_gathers(&staged);
}

#[test]
fn explain_shows_the_stages_the_exchanges_and_the_leaf_fragments_by_range() {
    let plan = PlanNode::Sort {
        input: Box::new(PlanNode::Aggregate {
            input: Box::new(PlanNode::Filter {
                input: Box::new(scan("events", 3, 100)),
                predicate: "b > 1".to_owned(),
            }),
            group_by: vec!["a".to_owned()],
            aggregates: vec!["count(*)".to_owned()],
        }),
        keys: vec!["a".to_owned()],
        fetch: None,
    };
    let text = explain(&cut(&plan, &cluster()).expect("stages"));
    for expected in [
        "Stage 0",
        "leaf events",
        "range 1 on node 0",
        "range 2 on node 1",
        "range 3 on node 2",
        "Filter(b > 1)",
        "PartialAggregate",
        "exchange hash [a]",
        "partitioned over 12 cores",
        "FinalAggregate",
        "exchange gather",
        "coordinator",
        "SortedMerge",
    ] {
        assert!(text.contains(expected), "EXPLAIN lacks {expected:?}:\n{text}");
    }
}

#[test]
fn a_cluster_of_one_core_still_cuts_but_says_its_keyed_stage_has_one_partition() {
    let plan = PlanNode::Aggregate {
        input: Box::new(scan("events", 2, 10)),
        group_by: vec!["a".to_owned()],
        aggregates: vec!["count(*)".to_owned()],
    };
    let staged = cut(&plan, &Cluster::new(vec![1])).expect("stages");
    let stage = keyed_stages(&staged)[0];
    assert_eq!(stage.kind, StageKind::Partitioned { partitions: vec![(0, 0)] });
}
