//! The cut of a physical plan into stages (025 FR-039, FR-043): every keyed stage has its exchange by hash, a join
//! without equality broadcasts its right side, what has no key is gathered at the coordinator, no keyed stage runs
//! whole on one core, the coordinator only gathers, merges and delivers, and `EXPLAIN` shows the stages, the
//! exchanges and the leaf fragments by range. The plans are those the physical planner makes of SQL statements.

mod sql;

use sql::Catalogue;
use sql::tables;
use teseladb_sqlexec::physical_planner::OperatorSpec;
use teseladb_sqlexec::stage::{
    Cluster, ExchangeKind, RangeInfo, Stage, StageKind, StagedPlan, cut, explain,
};

fn ranges(count: usize, rows: u64) -> Vec<RangeInfo> {
    (0..count).map(|i| RangeInfo { id: i as u64 + 1, node: (i % 3) as u32, rows }).collect()
}

/// The tables of the operator queries, `events` over `events_ranges` ranges of `events_rows` rows.
fn catalogue(events_ranges: usize, events_rows: u64) -> Catalogue {
    let mut catalogue = Catalogue::new();
    for (name, batches) in tables::all() {
        let spread = match name {
            "events" => ranges(events_ranges, events_rows),
            "users" => ranges(3, 1_000_000),
            "sessions" => ranges(3, 2_000_000),
            _ => ranges(1, 50),
        };
        catalogue = catalogue.with_table(name, batches, spread);
    }
    catalogue
}

fn staged(catalogue: &Catalogue, sql: &str, cluster: &Cluster) -> StagedPlan {
    let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    cut(&plan, cluster).unwrap_or_else(|e| panic!("{sql}: {e}\n{plan}"))
}

fn cluster() -> Cluster {
    Cluster::new(vec![4, 4, 4])
}

fn keyed_stages(plan: &StagedPlan) -> Vec<&Stage> {
    plan.stages.iter().filter(|stage| matches!(stage.kind, StageKind::Partitioned { .. })).collect()
}

fn names(stage: &Stage) -> Vec<&'static str> {
    stage.operators.iter().map(OperatorSpec::name).collect()
}

fn hash_keys(plan: &StagedPlan) -> Vec<Vec<String>> {
    plan.exchanges
        .iter()
        .filter_map(|exchange| match &exchange.kind {
            ExchangeKind::Hash { keys, .. } => Some(keys.clone()),
            _ => None,
        })
        .collect()
}

/// The coordinator only gathers what reaches it, merges sorted runs, applies the final limit, finishes the
/// aggregates without keys and the windows without partition, projects the few rows it has, and delivers.
fn assert_coordinator_only_gathers(plan: &StagedPlan) {
    let coordinator = plan.stages.last().expect("a coordinator");
    assert_eq!(coordinator.kind, StageKind::Coordinator);
    for op in &coordinator.operators {
        assert!(
            ["Gather", "SortedMerge", "Limit", "FinalAggregate", "Window", "Projection", "Deliver"]
                .contains(&op.name()),
            "the coordinator runs {op}"
        );
    }
    assert_eq!(coordinator.operators.last().map(OperatorSpec::name), Some("Deliver"));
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

fn leaf<'a>(plan: &'a StagedPlan, collection: &str) -> &'a Stage {
    plan.stages
        .iter()
        .find(
            |stage| matches!(&stage.kind, StageKind::Leaf { collection: c, .. } if c == collection),
        )
        .unwrap_or_else(|| panic!("a leaf of {collection}:\n{}", explain(plan)))
}

#[test]
fn an_aggregation_by_key_is_partial_at_the_leaves_and_final_by_the_hash_of_its_key() {
    let staged = staged(
        &catalogue(6, 1_000_000),
        "SELECT country, count(*) FROM events GROUP BY country",
        &cluster(),
    );
    assert_keyed_stages_spread(&staged, &cluster());
    assert_coordinator_only_gathers(&staged);
    assert!(names(leaf(&staged, "events")).contains(&"PartialAggregate"), "{}", explain(&staged));
    assert!(hash_keys(&staged).contains(&vec!["country".to_owned()]), "{}", explain(&staged));
    assert!(keyed_stages(&staged).iter().any(|stage| names(stage).contains(&"FinalAggregate")));
}

#[test]
fn an_aggregation_without_keys_is_gathered_at_the_coordinator() {
    let staged = staged(&catalogue(4, 10), "SELECT sum(amount) FROM events", &cluster());
    assert!(keyed_stages(&staged).is_empty(), "{}", explain(&staged));
    assert!(staged.exchanges.iter().any(|exchange| exchange.kind == ExchangeKind::Gather));
    assert_coordinator_only_gathers(&staged);
}

#[test]
fn an_equi_join_repartitions_both_sides_by_the_hash_of_their_keys() {
    let staged = staged(
        &catalogue(6, 1_000_000),
        "SELECT count(*) FROM events AS e JOIN users AS u ON e.user_id = u._id",
        &cluster(),
    );
    assert_keyed_stages_spread(&staged, &cluster());
    let hashes = hash_keys(&staged);
    assert!(
        hashes.contains(&vec!["user_id".to_owned()]) && hashes.contains(&vec!["_id".to_owned()]),
        "{hashes:?}"
    );
    assert_coordinator_only_gathers(&staged);
}

#[test]
fn a_semi_or_anti_join_without_equality_is_spread_by_its_left_side_and_broadcasts_the_right() {
    for sql in [
        "SELECT count(*) FROM users AS u WHERE EXISTS (SELECT 1 FROM segments AS g WHERE u.score >= g.lo AND u.score < g.hi)",
        "SELECT count(*) FROM users AS u WHERE NOT EXISTS (SELECT 1 FROM segments AS g WHERE u.score >= g.lo AND u.score < g.hi)",
    ] {
        let staged = staged(&catalogue(6, 1_000_000), sql, &cluster());
        assert!(
            staged.exchanges.iter().any(|exchange| exchange.kind == ExchangeKind::Broadcast),
            "{sql}: {}",
            explain(&staged)
        );
        assert!(names(leaf(&staged, "users")).contains(&"NestedLoopJoin"), "{}", explain(&staged));
        assert_coordinator_only_gathers(&staged);
    }
}

#[test]
fn a_full_join_without_equality_is_spread_as_a_left_join_and_the_right_rows_without_a_match() {
    let sql = "SELECT count(*) FROM users AS u FULL JOIN segments AS g ON u.score >= g.lo AND u.score < g.hi";
    let spread_plan = staged(&catalogue(6, 1_000_000), sql, &cluster());
    let explained = explain(&spread_plan);
    assert!(
        spread_plan.stages.iter().all(|stage| !names(stage).contains(&"HashJoin")),
        "no keyless hash join on one partition: {explained}"
    );
    for collection in ["users", "segments"] {
        let spread = spread_plan.stages.iter().any(|stage| {
            matches!(&stage.kind, StageKind::Leaf { collection: c, .. } if c == collection)
                && names(stage).contains(&"NestedLoopJoin")
        });
        assert!(spread, "a nested loop spread over {collection}: {explained}");
    }
    let broadcasts =
        spread_plan.exchanges.iter().filter(|e| e.kind == ExchangeKind::Broadcast).count();
    assert_eq!(broadcasts, 2, "each side broadcast to the other: {explained}");
    // A side read twice must give the same rows twice: one with a volatile expression is read once.
    let volatile = "SELECT count(*) FROM (SELECT _id, random() AS r FROM users) AS u FULL JOIN segments AS g ON u.r < g.lo";
    let once = staged(&catalogue(6, 1_000_000), volatile, &cluster());
    assert!(
        once.stages.iter().any(|stage| names(stage).contains(&"HashJoin")),
        "{}",
        explain(&once)
    );
}

#[test]
fn a_join_without_equality_broadcasts_its_right_side() {
    let staged = staged(
        &catalogue(6, 1_000_000),
        "SELECT count(*) FROM users AS u JOIN segments AS g ON u.score >= g.lo AND u.score < g.hi",
        &cluster(),
    );
    let broadcast = staged
        .exchanges
        .iter()
        .find(|exchange| exchange.kind == ExchangeKind::Broadcast)
        .expect("a broadcast");
    let StageKind::Leaf { collection, .. } = &staged.stages[broadcast.from].kind else {
        panic!("the broadcast comes from a leaf")
    };
    assert_eq!(collection, "segments");
    assert!(names(leaf(&staged, "users")).contains(&"NestedLoopJoin"), "{}", explain(&staged));
    assert_coordinator_only_gathers(&staged);
}

#[test]
fn a_window_by_partition_is_spread_and_one_without_partition_runs_at_the_coordinator() {
    let catalogue = catalogue(6, 1000);
    let staged = staged(
        &catalogue,
        "SELECT rank() OVER (PARTITION BY country ORDER BY amount) FROM events",
        &cluster(),
    );
    assert_keyed_stages_spread(&staged, &cluster());
    assert_coordinator_only_gathers(&staged);
    let keyed = keyed_stages(&staged);
    assert!(
        keyed.iter().any(|stage| names(stage).starts_with(&["Sort", "Window"])),
        "{}",
        explain(&staged)
    );
    let staged = staged_whole(&catalogue);
    assert!(keyed_stages(&staged).is_empty(), "{}", explain(&staged));
    assert_coordinator_only_gathers(&staged);
}

fn staged_whole(catalogue: &Catalogue) -> StagedPlan {
    staged(catalogue, "SELECT rank() OVER (ORDER BY amount) FROM events", &cluster())
}

#[test]
fn an_order_with_a_limit_sorts_at_the_leaves_and_merges_at_the_coordinator() {
    let staged = staged(
        &catalogue(6, 1000),
        "SELECT _id FROM events ORDER BY amount DESC LIMIT 10",
        &cluster(),
    );
    let sorts = leaf(&staged, "events")
        .operators
        .iter()
        .any(|op| matches!(op, OperatorSpec::Sort { fetch: Some(10), .. }));
    assert!(sorts, "{}", explain(&staged));
    let coordinator = staged.stages.last().expect("coordinator");
    assert!(names(coordinator).contains(&"SortedMerge"), "{}", explain(&staged));
    assert_coordinator_only_gathers(&staged);
}

#[test]
fn explain_shows_the_stages_the_exchanges_and_the_leaf_fragments_by_range() {
    let text = explain(&staged(
        &catalogue(3, 100),
        "SELECT country, count(*) FROM events WHERE amount > 1 GROUP BY country ORDER BY country",
        &cluster(),
    ));
    for expected in [
        "Stage 0",
        "leaf events",
        "range 1 on node 0",
        "range 2 on node 1",
        "range 3 on node 2",
        "Scan(events: ",
        " where ",
        "PartialAggregate",
        "exchange hash [country]",
        "partitioned over 12 cores",
        "FinalAggregate",
        "exchange gather",
        "coordinator",
        "SortedMerge",
        "Deliver",
    ] {
        assert!(text.contains(expected), "EXPLAIN lacks {expected:?}:\n{text}");
    }
}

#[test]
fn a_cluster_of_one_core_still_cuts_but_says_its_keyed_stage_has_one_partition() {
    let staged = staged(
        &catalogue(2, 10),
        "SELECT country, count(*) FROM events GROUP BY country",
        &Cluster::new(vec![1]),
    );
    let stage = keyed_stages(&staged)[0];
    assert_eq!(stage.kind, StageKind::Partitioned { partitions: vec![(0, 0)] });
}

#[test]
fn a_cluster_without_cores_has_no_stages() {
    let plan = catalogue(2, 10).physical("SELECT count(*) FROM events").expect("a plan");
    assert!(cut(&plan, &Cluster::new(Vec::new())).is_err());
}
