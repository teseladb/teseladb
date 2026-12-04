//! The hash join (025 FR-049, FR-050): the seven kinds of join, the inputs split in stretches of the hash, the
//! stretches that do not fit spilled and joined after, and the side that builds chosen by the statistics.

mod common;

use std::collections::BTreeMap;
use std::rc::Rc;

use common::*;
use teseladb_columns::array::{Array, ArrayRef, Int64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::join::{BuildSide, HashJoin, JoinType, choose_build_side};
use teseladb_sqlexec::operator::Batch;
use teseladb_sqlexec::source::BatchSource;

fn side_schema(prefix: &str) -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new(format!("{prefix}k"), DataType::Int64, true),
        Field::new(format!("{prefix}v"), DataType::Utf8, false),
    ]))
}

/// Rows `(k, v)` with keys from `keys`, in batches of `per_batch`.
fn side(prefix: &str, keys: &[Option<i64>], per_batch: usize) -> Node {
    let schema = side_schema(prefix);
    let batches = keys
        .chunks(per_batch)
        .enumerate()
        .map(|(chunk, keys)| {
            let k: ArrayRef = Rc::new(Int64Array::from(keys.to_vec()));
            let v: ArrayRef = Rc::new(StringArray::from_iter_values(
                (0..keys.len()).map(|i| format!("{prefix}{}", chunk * per_batch + i)),
            ));
            RecordBatch::try_new(schema.clone(), vec![k, v]).expect("a batch")
        })
        .collect();
    Node::leaf(Box::new(BatchSource::new(schema, batches)))
}

fn join(kind: JoinType, left: Node, right: Node, build: BuildSide) -> Node {
    let op = HashJoin::try_new(kind, side_schema("l"), side_schema("r"), vec![0], vec![0], build)
        .expect("a join");
    Node::new(Box::new(op), vec![left, right])
}

/// The rows of a join result as text, sorted: the left value or `-`, then the right value or `-`.
fn pairs(batches: &[Batch], columns: usize) -> Vec<String> {
    let mut out = Vec::new();
    for batch in batches {
        for row in 0..batch.num_rows() {
            let text = |column: usize| {
                let array =
                    batch.column(column).as_any().downcast_ref::<StringArray>().expect("text");
                if array.is_null(row) { "-".to_owned() } else { array.value(row).to_owned() }
            };
            out.push(if columns == 4 { format!("{}|{}", text(1), text(3)) } else { text(1) });
        }
    }
    out.sort();
    out
}

fn oracle(kind: JoinType, left: &[Option<i64>], right: &[Option<i64>]) -> Vec<String> {
    let mut out = Vec::new();
    let mut right_matched = vec![false; right.len()];
    for (i, l) in left.iter().enumerate() {
        let matches: Vec<usize> =
            (0..right.len()).filter(|&j| l.is_some() && right[j] == *l).collect();
        for &j in &matches {
            right_matched[j] = true;
        }
        match kind {
            JoinType::Inner | JoinType::Left | JoinType::Right | JoinType::Full => {
                for &j in &matches {
                    out.push(format!("l{i}|r{j}"));
                }
                if matches.is_empty() && matches!(kind, JoinType::Left | JoinType::Full) {
                    out.push(format!("l{i}|-"));
                }
            }
            JoinType::Semi if !matches.is_empty() => out.push(format!("l{i}")),
            JoinType::Anti if matches.is_empty() => out.push(format!("l{i}")),
            _ => {}
        }
    }
    if matches!(kind, JoinType::Right | JoinType::Full) {
        for (j, matched) in right_matched.iter().enumerate() {
            if !matched {
                out.push(format!("-|r{j}"));
            }
        }
    }
    out.sort();
    out
}

fn keys(count: i64, modulo: i64, nulls: bool) -> Vec<Option<i64>> {
    (0..count).map(|i| if nulls && i % 11 == 0 { None } else { Some((i * 7) % modulo) }).collect()
}

const KINDS: [JoinType; 6] = [
    JoinType::Inner,
    JoinType::Left,
    JoinType::Right,
    JoinType::Full,
    JoinType::Semi,
    JoinType::Anti,
];

#[test]
fn each_kind_of_join_gives_what_the_oracle_gives_and_nulls_never_match() {
    let left = keys(700, 500, true);
    let right = keys(400, 650, true);
    for kind in KINDS {
        for build in [BuildSide::Right, BuildSide::Left] {
            let (out, _) = run_with(
                &env(),
                &mut join(kind, side("l", &left, 64), side("r", &right, 50), build),
                Some(97),
            );
            let columns = if matches!(kind, JoinType::Semi | JoinType::Anti) { 2 } else { 4 };
            assert_eq!(
                pairs(&out, columns),
                oracle(kind, &left, &right),
                "{kind:?} building {build:?}"
            );
        }
    }
}

/// An inner join on one key of numbers goes through a direct table when its build side has one row a key and
/// its keys close together, and through the tables of its partitions when it does not (module `join::hash::direct`).
/// Whichever it goes through, it gives the pairs of its keys: with nulls on both sides, probe keys before, among
/// and after those of the build side, a key of two rows at the end of the build side, keys far apart, keys below
/// zero, and whatever the side that builds and the budget of its steps.
#[test]
fn an_inner_join_gives_the_same_pairs_through_a_direct_table_and_through_its_partitions() {
    let nulls = |keys: Vec<Option<i64>>| -> Vec<Option<i64>> {
        keys.into_iter()
            .enumerate()
            .map(|(at, key)| if at % 13 == 5 { None } else { key })
            .collect()
    };
    // One row a key, a key in five missing, in the order a hash leaves them.
    let close: Vec<Option<i64>> = (0..3_000_i64)
        .map(|n| (n * 1_103) % 3_000)
        .filter(|n| n % 5 != 0)
        .map(|n| Some(1_000 + n))
        .collect();
    let mut twice = close.clone();
    twice.push(Some(1_007));
    let apart: Vec<Option<i64>> = (0..2_000_i64).map(|n| Some(n * 1_000_003)).collect();
    let below: Vec<Option<i64>> = (0..2_000_i64).map(|n| Some(n - 1_000)).collect();
    let alone = vec![Some(42)];
    let probe: Vec<Option<i64>> =
        (0..9_000_i64).map(|n| Some((n * 7_919) % 6_000 - 1_200)).collect();
    let builds = [
        ("keys close together", close.clone()),
        ("with nulls", nulls(close)),
        ("a key of two rows", twice),
        ("keys far apart", apart),
        ("keys below zero", below),
        ("one row", alone),
        ("no row", Vec::new()),
    ];
    for (name, right) in &builds {
        for left in [probe.clone(), nulls(probe.clone())] {
            for build in [BuildSide::Right, BuildSide::Left] {
                for units in [None, Some(1), Some(97)] {
                    let mut root =
                        join(JoinType::Inner, side("l", &left, 700), side("r", right, 300), build);
                    let (out, _) = run_with(&env(), &mut root, units);
                    assert_eq!(
                        pairs(&out, 4),
                        oracle(JoinType::Inner, &left, right),
                        "{name}, building {build:?}, {units:?} units a step"
                    );
                }
            }
        }
    }
    let (left, right) = (probe, builds[1].1.clone());
    assert_contract("an inner join through a direct table", || {
        join(JoinType::Inner, side("l", &left, 700), side("r", &right, 300), BuildSide::Right)
    });
}

/// A build side kept together that passes what its join may hold goes to its partitions, and from there to the
/// temporary store, as one that never was kept together: the join gives the same pairs with any limit.
#[test]
fn a_build_side_kept_together_that_does_not_fit_is_joined_through_its_partitions() {
    let right: Vec<Option<i64>> = (0..20_000_i64).map(|n| Some((n * 7_919) % 20_000)).collect();
    let left: Vec<Option<i64>> = (0..30_000_i64).map(|n| Some((n * 31) % 25_000)).collect();
    let expected = oracle(JoinType::Inner, &left, &right);
    for limit in [64 << 10, 256 << 10, 1 << 20, 4 << 20] {
        let env = env().with_operator_memory_limit(limit);
        for units in [None, Some(97)] {
            let mut root = join(
                JoinType::Inner,
                side("l", &left, 1_000),
                side("r", &right, 1_000),
                BuildSide::Right,
            );
            let (out, _) = run_with(&env, &mut root, units);
            assert_eq!(pairs(&out, 4), expected, "{limit} bytes, {units:?} units a step");
        }
    }
}

#[test]
fn keys_of_the_null_type_match_nothing() {
    // A column of the Null type has no validity buffer: its values are null all the same.
    let schema = |prefix: &str| -> SchemaRef {
        Rc::new(Schema::new(vec![
            Field::new(format!("{prefix}k"), DataType::Null, true),
            Field::new(format!("{prefix}v"), DataType::Utf8, false),
        ]))
    };
    let side = |prefix: &str| {
        let k: ArrayRef = Rc::new(teseladb_columns::array::NullArray::new(2));
        let v: ArrayRef =
            Rc::new(StringArray::from_iter_values([format!("{prefix}0"), format!("{prefix}1")]));
        let batch = RecordBatch::try_new(schema(prefix), vec![k, v]).expect("a batch");
        Node::leaf(Box::new(BatchSource::new(schema(prefix), vec![batch])))
    };
    for (kind, expected) in [
        (JoinType::Inner, Vec::<String>::new()),
        (JoinType::Left, vec!["l0|-".to_owned(), "l1|-".to_owned()]),
    ] {
        let op =
            HashJoin::try_new(kind, schema("l"), schema("r"), vec![0], vec![0], BuildSide::Right)
                .expect("a join");
        let mut root = Node::new(Box::new(op), vec![side("l"), side("r")]);
        let env = env();
        let batches = Driver::with_units(&env, 97).run(&mut root).expect("rows");
        assert_eq!(pairs(&batches, 4), expected, "{kind:?}");
    }
}

#[test]
fn a_cross_join_gives_every_pair() {
    let left = keys(30, 10, false);
    let right = keys(20, 10, false);
    let (out, _) = run_with(
        &env(),
        &mut join(JoinType::Cross, side("l", &left, 7), side("r", &right, 6), BuildSide::Right),
        Some(13),
    );
    assert_eq!(rows(&out), 600);
}

#[test]
fn a_join_gives_the_same_batches_under_any_budget() {
    let left = keys(3000, 1000, true);
    let right = keys(2000, 1500, true);
    for kind in [JoinType::Inner, JoinType::Full, JoinType::Anti] {
        assert_contract("hash join", || {
            join(kind, side("l", &left, 300), side("r", &right, 200), BuildSide::Right)
        });
    }
}

#[test]
fn stretches_that_do_not_fit_are_spilled_and_joined_after() {
    let left = keys(60_000, 40_000, true);
    let right = keys(40_000, 50_000, true);
    let env = env().with_operator_memory_limit(512 << 10);
    for kind in [JoinType::Inner, JoinType::Full, JoinType::Anti] {
        let mut driver = Driver::with_units(&env, 997);
        let out = driver
            .run(&mut join(kind, side("l", &left, 1024), side("r", &right, 1024), BuildSide::Right))
            .expect("the run ends");
        assert!(driver.store.written_bytes > 0, "{kind:?}: nothing was spilled");
        assert_eq!(driver.store.open_files(), 0);
        assert!(driver.store.largest_chunk <= 1 << 20);
        let columns = if kind == JoinType::Anti { 2 } else { 4 };
        let got = pairs(&out, columns);
        let expected = oracle_by_hash(kind, &left, &right);
        assert_eq!(got.len(), expected.len(), "{kind:?}");
        assert_eq!(got, expected, "{kind:?}");
    }
}

#[test]
fn a_spilled_chunk_is_read_back_in_the_rows_each_step_pays_for() {
    let left = keys(60_000, 40_000, true);
    let right = keys(40_000, 50_000, true);
    let env = env().with_operator_memory_limit(512 << 10);
    for kind in [JoinType::Inner, JoinType::Full] {
        let mut driver = Driver::with_units(&env, 97);
        let out = driver
            .run(&mut join(kind, side("l", &left, 1024), side("r", &right, 1024), BuildSide::Right))
            .expect("the run ends");
        assert!(driver.store.written_bytes > 0, "{kind:?}: nothing was spilled");
        assert_eq!(driver.stats.over_budget, 0, "{kind:?}: {:?}", driver.stats);
        assert!(driver.stats.most_rows <= 97, "{kind:?}: {:?}", driver.stats);
        assert_eq!(pairs(&out, 4), oracle_by_hash(kind, &left, &right), "{kind:?}");
    }
}

/// The oracle of large inputs, by a map of the right keys.
fn oracle_by_hash(kind: JoinType, left: &[Option<i64>], right: &[Option<i64>]) -> Vec<String> {
    let mut by_key: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (j, key) in right.iter().enumerate() {
        if let Some(key) = key {
            by_key.entry(*key).or_default().push(j);
        }
    }
    let mut matched = vec![false; right.len()];
    let mut out = Vec::new();
    for (i, key) in left.iter().enumerate() {
        let found = key.and_then(|key| by_key.get(&key)).cloned().unwrap_or_default();
        for &j in &found {
            matched[j] = true;
        }
        match kind {
            JoinType::Anti if found.is_empty() => out.push(format!("l{i}")),
            JoinType::Anti => {}
            JoinType::Semi if !found.is_empty() => out.push(format!("l{i}")),
            JoinType::Semi => {}
            _ => {
                for &j in &found {
                    out.push(format!("l{i}|r{j}"));
                }
                if found.is_empty() && kind == JoinType::Full {
                    out.push(format!("l{i}|-"));
                }
            }
        }
    }
    if kind == JoinType::Full {
        for (j, done) in matched.iter().enumerate() {
            if !done {
                out.push(format!("-|r{j}"));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn the_statistics_choose_the_smaller_side_to_build_where_the_kind_allows() {
    assert_eq!(choose_build_side(JoinType::Inner, 1_000_000, 10, false), BuildSide::Right);
    assert_eq!(choose_build_side(JoinType::Inner, 10, 1_000_000, false), BuildSide::Left);
    assert_eq!(choose_build_side(JoinType::Left, 10, 1_000_000, false), BuildSide::Left);
    assert_eq!(
        choose_build_side(JoinType::Semi, 10, 1_000_000, false),
        BuildSide::Left,
        "a semi join whose outer side is smaller builds it and gives its matched rows at the end"
    );
    assert_eq!(choose_build_side(JoinType::Anti, 10, 1_000_000, false), BuildSide::Left);
    assert_eq!(choose_build_side(JoinType::Semi, 1_000_000, 10, false), BuildSide::Right);
    assert_eq!(
        choose_build_side(JoinType::Anti, 10, 1_000_000, true),
        BuildSide::Right,
        "a null-aware anti join (NOT IN) keeps building its right side"
    );
    assert_eq!(choose_build_side(JoinType::Inner, 0, 0, false), BuildSide::Right);
}

#[test]
fn a_semi_or_anti_join_that_builds_its_left_side_gives_the_same_rows_under_any_budget_and_spill() {
    let left = keys(3000, 1000, true);
    let right = keys(2000, 1500, true);
    for kind in [JoinType::Semi, JoinType::Anti] {
        assert_contract("hash join building left", || {
            join(kind, side("l", &left, 300), side("r", &right, 200), BuildSide::Left)
        });
    }
    let left = keys(60_000, 40_000, true);
    let right = keys(40_000, 50_000, true);
    let env = env().with_operator_memory_limit(512 << 10);
    for kind in [JoinType::Semi, JoinType::Anti] {
        let mut driver = Driver::with_units(&env, 997);
        let out = driver
            .run(&mut join(kind, side("l", &left, 1024), side("r", &right, 1024), BuildSide::Left))
            .expect("the run ends");
        assert!(driver.store.written_bytes > 0, "{kind:?}: nothing was spilled");
        assert_eq!(driver.store.open_files(), 0);
        assert_eq!(pairs(&out, 2), oracle_by_hash(kind, &left, &right), "{kind:?}");
    }
}

#[test]
fn a_null_aware_anti_join_refuses_to_build_its_left_side() {
    let op = HashJoin::try_new(
        JoinType::Anti,
        side_schema("l"),
        side_schema("r"),
        vec![0],
        vec![0],
        BuildSide::Left,
    )
    .expect("a join")
    .with_null_aware(true);
    let mut node = Node::new(
        Box::new(op),
        vec![side("l", &keys(10, 5, false), 4), side("r", &keys(10, 5, false), 4)],
    );
    let env = env();
    let mut driver = Driver::with_units(&env, 97);
    assert!(driver.run(&mut node).is_err());
}

#[test]
fn a_join_with_keys_of_another_count_on_each_side_is_refused_by_the_plan() {
    let Err(error) = HashJoin::try_new(
        JoinType::Inner,
        side_schema("l"),
        side_schema("r"),
        vec![0, 1],
        vec![0],
        BuildSide::Right,
    ) else {
        panic!("a join with keys of another count on each side was planned");
    };
    assert!(
        matches!(&error, teseladb_sqlplan::common::SqlError::Plan(m) if m.contains("as many keys")),
        "{error}"
    );
}

#[test]
fn a_join_condition_that_gives_no_booleans_fails_the_join_naming_its_type() {
    let condition = teseladb_sqlexec::physical_expr::expressions::lit(7_i64);
    let op = HashJoin::try_new(
        JoinType::Inner,
        side_schema("l"),
        side_schema("r"),
        vec![0],
        vec![0],
        BuildSide::Right,
    )
    .expect("a join")
    .with_filter(Some(condition));
    let mut node = Node::new(
        Box::new(op),
        vec![side("l", &keys(10, 5, false), 4), side("r", &keys(10, 5, false), 4)],
    );
    let env = env();
    let error = Driver::with_units(&env, 97).run(&mut node).expect_err("no booleans");
    assert!(
        matches!(&error, teseladb_sqlplan::common::SqlError::Internal(m) if m == "a join condition gave Int64"),
        "{error}"
    );
}

#[test]
fn empty_batches_on_either_side_change_nothing_of_the_join() {
    use teseladb_sqlexec::operator::Operator;
    let left = keys(40, 9, true);
    let right = keys(30, 7, true);
    // Each side with an empty batch before its rows.
    let with_empty = |prefix: &str, keys: &[Option<i64>]| {
        let mut full = side_kept(prefix, keys, 8, &|_| true);
        let schema = side_schema(prefix);
        let empty = RecordBatch::new_empty(Rc::clone(&schema));
        let (out, _) = run_with(&env(), &mut full, None);
        let mut batches = vec![empty];
        batches.extend(out);
        Node::leaf(Box::new(BatchSource::new(schema, batches)))
    };
    let op = HashJoin::try_new(
        JoinType::Inner,
        side_schema("l"),
        side_schema("r"),
        vec![0],
        vec![0],
        BuildSide::Right,
    )
    .expect("a join");
    assert_eq!((op.name(), op.inputs(), op.schema().fields().len()), ("HashJoin", 2, 4));
    let mut node = Node::new(Box::new(op), vec![with_empty("l", &left), with_empty("r", &right)]);
    let (out, _) = run_with(&env(), &mut node, Some(13));
    assert_eq!(pairs(&out, 4), oracle(JoinType::Inner, &left, &right));
}

/// The rows of `keys` whose key `keep` keeps, labelled by their place among all of `keys`, in batches of `per_batch`.
fn side_kept(
    prefix: &str,
    keys: &[Option<i64>],
    per_batch: usize,
    keep: &dyn Fn(Option<i64>) -> bool,
) -> Node {
    let schema = side_schema(prefix);
    let kept: Vec<(usize, Option<i64>)> =
        keys.iter().copied().enumerate().filter(|&(_, key)| keep(key)).collect();
    let batches = kept
        .chunks(per_batch)
        .map(|rows| {
            let k: ArrayRef =
                Rc::new(Int64Array::from(rows.iter().map(|&(_, k)| k).collect::<Vec<_>>()));
            let v: ArrayRef = Rc::new(StringArray::from_iter_values(
                rows.iter().map(|&(i, _)| format!("{prefix}{i}")),
            ));
            RecordBatch::try_new(schema.clone(), vec![k, v]).expect("a batch")
        })
        .collect();
    Node::leaf(Box::new(BatchSource::new(schema, batches)))
}

/// 025 FR-052: a join that never gives a probe row without a match sends, once its build side is whole, the bounds of
/// the build side's keys named by the probe side's key column; dropping the probe rows outside them (the null keys
/// too) changes nothing of what it gives. Any other join sends none.
#[test]
fn the_bounds_a_join_sends_of_its_build_side_never_drop_a_probe_row_that_matches() {
    use std::cell::RefCell;
    use teseladb_sqlexec::join::{BoundsSink, KeyBounds, drops_unmatched_probe_rows};
    use teseladb_sqlplan::common::ScalarValue;

    let left = keys(700, 500, true);
    // The right keys cover a part of the left ones, and a few are far outside them.
    let right: Vec<Option<i64>> =
        keys(60, 130, true).into_iter().map(|k| k.map(|k| k + 200)).chain([Some(9_999)]).collect();
    for kind in KINDS {
        for build in [BuildSide::Right, BuildSide::Left] {
            let sent: Rc<RefCell<Vec<KeyBounds>>> = Rc::default();
            let into = Rc::clone(&sent);
            let sink = BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
                into.borrow_mut().extend_from_slice(bounds)
            }));
            let op = HashJoin::try_new(
                kind,
                side_schema("l"),
                side_schema("r"),
                vec![0],
                vec![0],
                build,
            )
            .expect("a join")
            .with_build_bounds(Some(sink))
            .expect("bounds");
            let mut whole =
                Node::new(Box::new(op), vec![side("l", &left, 64), side("r", &right, 50)]);
            let (out, _) = run_with(&env(), &mut whole, Some(97));
            let columns = if matches!(kind, JoinType::Semi | JoinType::Anti) { 2 } else { 4 };
            let expected = oracle(kind, &left, &right);
            assert_eq!(pairs(&out, columns), expected, "{kind:?} building {build:?}");
            let sent = sent.borrow().clone();
            if !drops_unmatched_probe_rows(kind, build, false, false) {
                assert!(sent.is_empty(), "{kind:?} building {build:?} sends no bounds");
                continue;
            }
            let [bounds] = sent.as_slice() else { panic!("one key's bounds: {sent:?}") };
            let probe = if build == BuildSide::Right { "lk" } else { "rk" };
            assert_eq!(bounds.column, probe);
            let int = |v: &Option<ScalarValue>| match v {
                Some(ScalarValue::Int64(Some(v))) => *v,
                other => panic!("an integer bound: {other:?}"),
            };
            let (low, high) = (int(&bounds.low), int(&bounds.high));
            let within = move |key: Option<i64>| key.is_some_and(|k| low <= k && k <= high);
            let (l, r) = match build {
                BuildSide::Right => (side_kept("l", &left, 64, &within), side("r", &right, 50)),
                BuildSide::Left => (side("l", &left, 64), side_kept("r", &right, 50, &within)),
            };
            let op = HashJoin::try_new(
                kind,
                side_schema("l"),
                side_schema("r"),
                vec![0],
                vec![0],
                build,
            )
            .expect("a join");
            let (filtered, _) =
                run_with(&env(), &mut Node::new(Box::new(op), vec![l, r]), Some(97));
            assert_eq!(
                pairs(&filtered, columns),
                expected,
                "{kind:?} building {build:?}, probe filtered"
            );
        }
    }
}

#[test]
fn a_build_side_goes_whole_to_every_partition_only_for_joins_that_never_give_its_rows() {
    use teseladb_sqlexec::join::broadcasts_build;
    let small = (1_000, 10_000);
    assert!(broadcasts_build(JoinType::Inner, BuildSide::Right, small, false));
    assert!(broadcasts_build(JoinType::Left, BuildSide::Right, small, false));
    assert!(!broadcasts_build(JoinType::Cross, BuildSide::Right, small, false), "a cross join");
    assert!(
        !broadcasts_build(JoinType::Full, BuildSide::Right, small, false),
        "its unmatched rows"
    );
    assert!(!broadcasts_build(JoinType::Semi, BuildSide::Left, small, false), "its matched rows");
    assert!(!broadcasts_build(JoinType::Anti, BuildSide::Right, small, true), "NOT IN");
    assert!(!broadcasts_build(JoinType::Inner, BuildSide::Right, (0, 0), false), "no statistics");
    assert!(
        !broadcasts_build(JoinType::Inner, BuildSide::Right, (1 << 20, 10), false),
        "too many rows"
    );
    assert!(
        !broadcasts_build(JoinType::Inner, BuildSide::Right, (10, 1 << 30), false),
        "too many bytes"
    );
}

#[test]
fn bounds_need_a_name_for_each_key_and_a_join_that_keeps_its_unmatched_probe_rows_sends_none() {
    use std::cell::Cell;

    use teseladb_sqlexec::join::{BoundsSink, BoundsTracker};
    let error = BoundsTracker::try_new(vec!["a".to_owned()], &[DataType::Int64, DataType::Int64])
        .expect_err("two keys, one name");
    assert!(error.to_string().contains("without their names"), "{error}");
    let sent = Rc::new(Cell::new(0));
    let counted = Rc::clone(&sent);
    let sink = BoundsSink(Rc::new(move |bounds| counted.set(counted.get() + bounds.len())));
    assert_eq!(format!("{sink:?}"), "BoundsSink");
    // A full join gives its unmatched probe rows: no bound may drop them.
    let op = HashJoin::try_new(
        JoinType::Full,
        side_schema("l"),
        side_schema("r"),
        vec![0],
        vec![0],
        BuildSide::Right,
    )
    .expect("a join")
    .with_build_bounds(Some(sink))
    .expect("no bounds tracked");
    let (left, right) = (side("l", &[Some(1), Some(2)], 2), side("r", &[Some(2)], 1));
    let (out, _) = run_with(&env(), &mut Node::new(Box::new(op), vec![left, right]), Some(97));
    assert_eq!(out.iter().map(RecordBatch::num_rows).sum::<usize>(), 2);
    assert_eq!(sent.get(), 0);
}
