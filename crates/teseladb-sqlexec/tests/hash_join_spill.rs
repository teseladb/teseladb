//! The spilled stretches of the hash join that do not fit when they come back (025 FR-034): they are split again
//! with another seed, and joined in chunks of their build rows when no split divides them (one heavy key). Every kind of
//! join, building either side, and the anti join of `NOT IN`, gives the rows of a run without a limit, under several
//! budgets, and leaves no file in the temporary store.

mod common;

use std::collections::BTreeMap;
use std::rc::Rc;

use common::env;
use teseladb_columns::array::{Array, ArrayRef, Int64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::join::{BuildSide, HashJoin, JoinType};
use teseladb_sqlexec::operator::{Batch, StatementEnv};
use teseladb_sqlexec::source::BatchSource;

/// The operator's limit of the bounded runs: far below what either side holds, so both spill.
const LIMIT: usize = 64 << 10;

/// The budgets of the bounded runs, in units per step; `None` is a step without a limit.
const BUDGETS: [Option<u64>; 3] = [None, Some(97), Some(1009)];

const KINDS: [JoinType; 6] = [
    JoinType::Inner,
    JoinType::Left,
    JoinType::Right,
    JoinType::Full,
    JoinType::Semi,
    JoinType::Anti,
];

fn side_schema(prefix: &str) -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new(format!("{prefix}k"), DataType::Int64, true),
        Field::new(format!("{prefix}v"), DataType::Utf8, false),
    ]))
}

/// Rows `(k, v)` with keys from `keys` and `v` the prefix and the row's place, in batches of 512 rows.
fn side(prefix: &str, keys: &[Option<i64>]) -> Node {
    const PER_BATCH: usize = 512;
    let schema = side_schema(prefix);
    let batches = keys
        .chunks(PER_BATCH)
        .enumerate()
        .map(|(chunk, keys)| {
            let k: ArrayRef = Rc::new(Int64Array::from(keys.to_vec()));
            let v: ArrayRef = Rc::new(StringArray::from_iter_values(
                (0..keys.len()).map(|i| format!("{prefix}{}", chunk * PER_BATCH + i)),
            ));
            RecordBatch::try_new(schema.clone(), vec![k, v]).expect("a batch")
        })
        .collect();
    Node::leaf(Box::new(BatchSource::new(schema, batches)))
}

fn join(
    kind: JoinType,
    left: &[Option<i64>],
    right: &[Option<i64>],
    build: BuildSide,
    null_aware: bool,
) -> Node {
    let op = HashJoin::try_new(kind, side_schema("l"), side_schema("r"), vec![0], vec![0], build)
        .expect("a join")
        .with_null_aware(null_aware);
    Node::new(Box::new(op), vec![side("l", left), side("r", right)])
}

/// The rows of a join result as text, sorted: the left value alone for a semi or anti join, else the left value and
/// the right value, `-` for a null.
fn pairs(batches: &[Batch], alone: bool) -> Vec<String> {
    let mut out = Vec::new();
    for batch in batches {
        for row in 0..batch.num_rows() {
            let text = |column: usize| {
                let array =
                    batch.column(column).as_any().downcast_ref::<StringArray>().expect("text");
                if array.is_null(row) { "-".to_owned() } else { array.value(row).to_owned() }
            };
            out.push(if alone { text(1) } else { format!("{}|{}", text(1), text(3)) });
        }
    }
    out.sort();
    out
}

/// What the join gives, by a map of the right keys; a null key matches nothing, and the anti join of `NOT IN` gives
/// no row when the right side has a null key and every left row when it has no row.
fn expected(
    kind: JoinType,
    null_aware: bool,
    left: &[Option<i64>],
    right: &[Option<i64>],
) -> Vec<String> {
    let mut by_key: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (j, key) in right.iter().enumerate() {
        if let Some(key) = key {
            by_key.entry(*key).or_default().push(j);
        }
    }
    let right_has_null = right.iter().any(Option::is_none);
    let mut matched = vec![false; right.len()];
    let mut out = Vec::new();
    for (i, key) in left.iter().enumerate() {
        let found = key.and_then(|key| by_key.get(&key)).cloned().unwrap_or_default();
        for &j in &found {
            matched[j] = true;
        }
        match kind {
            JoinType::Semi if !found.is_empty() => out.push(format!("l{i}")),
            JoinType::Semi => {}
            JoinType::Anti if null_aware => {
                if right.is_empty() || (!right_has_null && key.is_some() && found.is_empty()) {
                    out.push(format!("l{i}"));
                }
            }
            JoinType::Anti if found.is_empty() => out.push(format!("l{i}")),
            JoinType::Anti => {}
            _ => {
                for &j in &found {
                    out.push(format!("l{i}|r{j}"));
                }
                if found.is_empty() && matches!(kind, JoinType::Left | JoinType::Full) {
                    out.push(format!("l{i}|-"));
                }
            }
        }
    }
    if matches!(kind, JoinType::Right | JoinType::Full) {
        for (j, done) in matched.iter().enumerate() {
            if !done {
                out.push(format!("-|r{j}"));
            }
        }
    }
    out.sort();
    out
}

/// Runs `node` in `env` with `units` units per step, or steps without a limit; gives its rows and whether it wrote
/// to the temporary store, and checks that it left no file there.
fn run(env: &StatementEnv, node: &mut Node, units: Option<u64>, what: &str) -> (Vec<Batch>, bool) {
    let mut driver = match units {
        Some(units) => Driver::with_units(env, units),
        None => Driver::new(env, Budget::unlimited),
    };
    let out = driver.run(node).unwrap_or_else(|error| panic!("{what}: {error}"));
    assert_eq!(driver.store.open_files(), 0, "{what}: a file was left");
    (out, driver.store.written_bytes > 0)
}

/// Every kind of join of `left` and `right`, building either side, and the anti join of `NOT IN` building its right
/// side, gives under the limit [`LIMIT`] and each of [`BUDGETS`] what it gives without a limit, which is the oracle's.
fn assert_joins_under_the_limit(name: &str, left: &[Option<i64>], right: &[Option<i64>]) {
    let tight = env().with_operator_memory_limit(LIMIT);
    let mut cases: Vec<(JoinType, BuildSide, bool)> = KINDS
        .iter()
        .flat_map(|&kind| [BuildSide::Right, BuildSide::Left].map(|build| (kind, build, false)))
        .collect();
    cases.push((JoinType::Anti, BuildSide::Right, true));
    for (kind, build, null_aware) in cases {
        let what = format!("{name}: {kind:?} building {build:?}, null aware {null_aware}");
        let alone = matches!(kind, JoinType::Semi | JoinType::Anti);
        let (whole, _) = run(&env(), &mut join(kind, left, right, build, null_aware), None, &what);
        let whole = pairs(&whole, alone);
        assert_eq!(whole, expected(kind, null_aware, left, right), "{what}: without a limit");
        for units in BUDGETS {
            let (out, spilled) =
                run(&tight, &mut join(kind, left, right, build, null_aware), units, &what);
            assert!(spilled, "{what}, {units:?} units: nothing was spilled");
            assert_eq!(pairs(&out, alone), whole, "{what}, {units:?} units");
        }
    }
}

#[test]
fn a_heavy_key_on_either_side_is_joined_in_chunks_without_passing_the_limit() {
    // 10,000 rows of key 7 on the right side: no split divides them. Two left rows of key 7 match them all.
    let left: Vec<Option<i64>> =
        (0..10_000).map(|i| Some(i + 100)).chain([Some(7), None, Some(7)]).collect();
    let right: Vec<Option<i64>> = std::iter::repeat_n(Some(7), 10_000)
        .chain((0..50).map(|i| Some(i * 3 + 100)))
        .chain([None])
        .collect();
    assert_joins_under_the_limit("heavy key", &left, &right);
}

/// A statement whose memory account fails past `limit` bytes, with the operators' own limit far above it.
fn statement_limited(limit: usize) -> StatementEnv {
    StatementEnv::new(
        1_700_000_000_000_000,
        42,
        teseladb_columns::account::MemoryAccount::new(limit),
    )
}

#[test]
fn a_build_side_past_the_statements_limit_spills_and_gives_the_rows_of_a_run_without_a_limit() {
    // The operator's limit (100 MB) is never reached: only the statement's limit makes the join spill.
    let left: Vec<Option<i64>> = (0..20_000_i64).map(|i| Some(i * 7 % 15_000)).collect();
    let right: Vec<Option<i64>> = (0..20_000_i64).map(|i| Some(i * 3 % 15_000)).collect();
    let what = "statement limit";
    let (whole, _) =
        run(&env(), &mut join(JoinType::Inner, &left, &right, BuildSide::Right, false), None, what);
    let tight = statement_limited(256 << 10);
    for units in BUDGETS {
        let (out, spilled) = run(
            &tight,
            &mut join(JoinType::Inner, &left, &right, BuildSide::Right, false),
            units,
            what,
        );
        assert!(spilled, "{units:?} units: nothing was spilled");
        assert_eq!(pairs(&out, false), pairs(&whole, false), "{units:?} units");
    }
}

#[test]
fn a_statement_past_its_limit_with_nothing_left_to_spill_ends_with_146() {
    // The statement's memory is taken by others: whatever the join spills, it stays past the limit.
    let left: Vec<Option<i64>> = (0..2_000_i64).map(Some).collect();
    let right: Vec<Option<i64>> = (0..2_000_i64).map(Some).collect();
    let tight = statement_limited(64 << 10);
    tight.memory.add(1 << 20);
    let mut node = join(JoinType::Inner, &left, &right, BuildSide::Right, false);

    let error = Driver::new(&tight, Budget::unlimited)
        .run(&mut node)
        .expect_err("past the statement's limit");

    assert_eq!(teseladb_sqlexec::error::code_of(&error), Some(146), "{error}");
}

/// The bytes the join of `left` and `right`, building its right side under the limit [`LIMIT`], writes to the
/// temporary store.
fn spilled_bytes(left: &[Option<i64>], right: &[Option<i64>]) -> u64 {
    let tight = env().with_operator_memory_limit(LIMIT);
    let mut node = join(JoinType::Inner, left, right, BuildSide::Right, false);
    let mut driver = Driver::new(&tight, Budget::unlimited);
    driver.run(&mut node).expect("the join runs");
    assert_eq!(driver.store.open_files(), 0, "a file was left");
    driver.store.written_bytes
}

#[test]
fn null_keys_dealt_among_the_stretches_do_not_keep_a_heavy_key_from_its_chunks() {
    // 10,000 build rows of key 7, which no split divides. The null keys dealt in turn among the stretches of each
    // split land beside them too: counted as divided, the heavy rows would be written again at every level until the
    // nulls run out, instead of being joined in chunks after the first split.
    // The left side is past the limit too, so that every kind of join spills whichever side it builds; two of its
    // rows have key 7.
    let left: Vec<Option<i64>> =
        (0..10_000).map(|i| Some(i + 100)).chain([Some(7), None, Some(7)]).collect();
    let heavy: Vec<Option<i64>> = std::iter::repeat_n(Some(7), 10_000).collect();
    let with_nulls: Vec<Option<i64>> =
        heavy.iter().copied().chain(std::iter::repeat_n(None, 400)).collect();

    let alone = spilled_bytes(&left, &heavy);
    let beside_nulls = spilled_bytes(&left, &with_nulls);

    // The nulls add about 4 % of rows; each level written again would add the heavy rows once more.
    assert!(
        beside_nulls * 4 < alone * 5,
        "{beside_nulls} bytes spilled with 400 null keys against {alone} without them"
    );
    assert_joins_under_the_limit("heavy key beside null keys", &left, &with_nulls);
}

#[test]
fn skewed_keys_are_split_level_after_level_and_the_heaviest_joined_in_chunks() {
    // Half the left rows have one of three keys, about 2,000 rows each, more than the limit holds; the rest spread.
    let left: Vec<Option<i64>> = (0..12_000_i64)
        .map(|i| match i {
            _ if i % 13 == 0 => None,
            _ if i % 2 == 0 => Some(i % 3),
            _ => Some(i % 5_000),
        })
        .collect();
    let right: Vec<Option<i64>> =
        (0..8_000_i64).map(|i| if i % 17 == 0 { None } else { Some(i % 6_000) }).collect();
    assert_joins_under_the_limit("skew", &left, &right);
}

#[test]
fn build_rows_that_never_fit_are_split_to_the_last_level_and_joined_there_in_chunks() {
    // Under a limit of one byte no build row ever fits. Null keys are dealt in turn among the stretches and never
    // count as one key no split divides, so a stretch of them is split again at every level, even with one row, up
    // to the last level, where its rows are joined in chunks.
    let nulls: Vec<Option<i64>> = vec![None; 16];
    let keyed: Vec<Option<i64>> =
        (0..40_i64).map(|i| if i % 5 == 0 { None } else { Some(i) }).collect();
    let none = env().with_operator_memory_limit(1);
    let more = [
        (JoinType::Left, BuildSide::Left, false),
        (JoinType::Semi, BuildSide::Left, false),
        (JoinType::Anti, BuildSide::Right, true),
    ];
    let cases = KINDS.iter().map(|&kind| (kind, BuildSide::Right, false)).chain(more);
    for (kind, build, null_aware) in cases {
        let (left, right) = match build {
            BuildSide::Right => (&keyed, &nulls),
            BuildSide::Left => (&nulls, &keyed),
        };
        let what = format!("{kind:?} building {build:?}, null aware {null_aware}");
        let alone = matches!(kind, JoinType::Semi | JoinType::Anti);
        // One unit a step yields between every read of the stretches being split and joined.
        for units in [Some(1), Some(97), None] {
            let (out, spilled) =
                run(&none, &mut join(kind, left, right, build, null_aware), units, &what);
            assert!(spilled, "{what}, {units:?} units: nothing was spilled");
            assert_eq!(
                pairs(&out, alone),
                expected(kind, null_aware, left, right),
                "{what}, {units:?} units"
            );
        }
    }
}

#[test]
fn both_sides_spilled_and_split_give_the_rows_of_a_run_without_a_limit() {
    let left: Vec<Option<i64>> =
        (0..20_000_i64).map(|i| if i % 11 == 0 { None } else { Some(i * 7 % 15_000) }).collect();
    let right: Vec<Option<i64>> =
        (0..20_000_i64).map(|i| if i % 11 == 5 { None } else { Some(i * 3 % 15_000) }).collect();
    assert_joins_under_the_limit("both spilled", &left, &right);
}

#[test]
fn a_not_in_whose_right_side_has_no_null_keeps_the_left_rows_without_a_match_across_chunks() {
    // The right side has no null key, so the anti join of `NOT IN` gives the left rows with a key and no match; its
    // heavy key makes the right side be joined in chunks.
    let left: Vec<Option<i64>> = (0..6_000_i64)
        .map(|i| match i {
            _ if i % 9 == 0 => None,
            4 | 5 => Some(3),
            _ => Some(i % 40 + 1_000),
        })
        .collect();
    let right: Vec<Option<i64>> =
        std::iter::repeat_n(Some(3), 8_000).chain((0..20).map(|i| Some(i + 1_000))).collect();
    assert_joins_under_the_limit("not in", &left, &right);
}
