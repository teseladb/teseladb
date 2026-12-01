//! The hash join of a keyed stage's partition under a tiny memory limit (025 FR-034, lane SIM1): its spilled
//! stretches come back too big and are split again with the next level's seed, and a stretch no split divides (the
//! rows of one heavy key) is joined in chunks of its build rows, each followed by a pass over all its probe rows, the
//! probe rows that a join gives by whether they found a match marked one bit per row across the chunks.
//!
//! A share of `sql-exchange`'s turns draws two sides with a heavy key, skewed keys and null keys, one kind of join
//! (inner, the outer ones, semi, anti, and the anti join of `NOT IN`), the side that builds, an operator limit of a few
//! KiB and a budget per step, and runs the node's `HashJoin` with them; the rows must be those of the same join
//! without a limit, which must be those of a join by a map (the oracle), and no spill file may be left. The faulty
//! variant `sql_chunk_unmatched_bit_lost` (the marks of earlier chunks lost) gives a semi join's rows once per chunk
//! and an outer or anti join's matched rows as unmatched.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{Array, ArrayRef, Int64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::join::{BuildSide, HashJoin, JoinType};
use teseladb_sqlexec::operator::StatementEnv;
use teseladb_sqlexec::source::BatchSource;

use super::SqlExchange;
use crate::world::World;

/// The kinds of join drawn.
const KINDS: [JoinType; 6] = [
    JoinType::Inner,
    JoinType::Left,
    JoinType::Right,
    JoinType::Full,
    JoinType::Semi,
    JoinType::Anti,
];
/// The operator limits drawn, in bytes: far below what the heavy key's rows hold.
const LIMITS: [usize; 3] = [8 << 10, 16 << 10, 32 << 10];
/// The units per step drawn; `None` is a step without a limit.
const UNITS: [Option<u64>; 4] = [None, Some(7), Some(97), Some(1_009)];
/// The rows of a batch of a side.
const PER_BATCH: usize = 256;

/// The schema of a side whose columns start with `prefix`: its key and its value.
fn side_schema(prefix: &str) -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new(format!("{prefix}k"), DataType::Int64, true),
        Field::new(format!("{prefix}v"), DataType::Utf8, false),
    ]))
}

/// The rows of a side: keys `keys`, values the prefix and the row's place.
fn side(prefix: &str, keys: &[Option<i64>]) -> Result<Node, String> {
    let schema = side_schema(prefix);
    let mut batches = Vec::new();
    for (chunk, keys) in keys.chunks(PER_BATCH).enumerate() {
        let k: ArrayRef = Rc::new(Int64Array::from(keys.to_vec()));
        let v: ArrayRef = Rc::new(StringArray::from_iter_values(
            (0..keys.len()).map(|i| format!("{prefix}{}", chunk * PER_BATCH + i)),
        ));
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![k, v])
            .map_err(|e| format!("a side of a join: {e}"))?;
        batches.push(batch);
    }
    Ok(Node::leaf(Box::new(BatchSource::new(schema, batches))))
}

/// What a join is: its kind, the side that builds, whether it is the anti join of `NOT IN`, and its two sides' keys.
#[derive(Debug, Clone)]
struct Drawn {
    kind: JoinType,
    build: BuildSide,
    null_aware: bool,
    left: Vec<Option<i64>>,
    right: Vec<Option<i64>>,
}

impl Drawn {
    fn node(&self) -> Result<Node, String> {
        let op = HashJoin::try_new(
            self.kind,
            side_schema("l"),
            side_schema("r"),
            vec![0],
            vec![0],
            self.build,
        )
        .map_err(|e| format!("a hash join: {e}"))?
        .with_null_aware(self.null_aware);
        Ok(Node::new(Box::new(op), vec![side("l", &self.left)?, side("r", &self.right)?]))
    }

    /// Whether the join gives the left rows alone.
    fn alone(&self) -> bool {
        matches!(self.kind, JoinType::Semi | JoinType::Anti)
    }

    /// The rows the join gives, by a map of the right keys, sorted: a null key matches nothing, and the anti join of
    /// `NOT IN` gives no row when the right side has a null key and every left row when it has no row.
    fn oracle(&self) -> Vec<String> {
        let mut by_key: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
        for (j, key) in self.right.iter().enumerate() {
            if let Some(key) = key {
                by_key.entry(*key).or_default().push(j);
            }
        }
        let right_has_null = self.right.iter().any(Option::is_none);
        let mut matched = vec![false; self.right.len()];
        let mut out = Vec::new();
        for (i, key) in self.left.iter().enumerate() {
            let found = key.and_then(|key| by_key.get(&key)).cloned().unwrap_or_default();
            for &j in &found {
                matched[j] = true;
            }
            match self.kind {
                JoinType::Semi if !found.is_empty() => out.push(format!("l{i}")),
                JoinType::Semi => {}
                JoinType::Anti if self.null_aware => {
                    let keeps = self.right.is_empty()
                        || (!right_has_null && key.is_some() && found.is_empty());
                    if keeps {
                        out.push(format!("l{i}"));
                    }
                }
                JoinType::Anti if found.is_empty() => out.push(format!("l{i}")),
                JoinType::Anti => {}
                _ => {
                    out.extend(found.iter().map(|j| format!("l{i}|r{j}")));
                    if found.is_empty() && matches!(self.kind, JoinType::Left | JoinType::Full) {
                        out.push(format!("l{i}|-"));
                    }
                }
            }
        }
        if matches!(self.kind, JoinType::Right | JoinType::Full) {
            out.extend(
                matched
                    .iter()
                    .enumerate()
                    .filter(|(_, done)| !**done)
                    .map(|(j, _)| format!("-|r{j}")),
            );
        }
        out.sort();
        out
    }
}

/// The rows of a join's batches as text, sorted: the left value alone, or the left and the right value, `-` for a
/// null.
fn pairs(batches: &[RecordBatch], alone: bool) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for batch in batches {
        let text = |column: usize, row: usize| -> Result<String, String> {
            let array = batch
                .columns()
                .get(column)
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .ok_or_else(|| format!("a join's row without its text column {column}"))?;
            Ok(if array.is_null(row) { "-".to_owned() } else { array.value(row).to_owned() })
        };
        for row in 0..batch.num_rows() {
            out.push(if alone {
                text(1, row)?
            } else {
                format!("{}|{}", text(1, row)?, text(3, row)?)
            });
        }
    }
    out.sort();
    Ok(out)
}

/// The keys of a side of `rows` rows: a heavy key in a share of them, null keys in another, skewed or spread keys in
/// the rest.
fn keys(w: &mut World, rows: u64, heavy: Option<i64>) -> Vec<Option<i64>> {
    let heavy_share = w.rng.range(0, 80);
    let null_share = w.rng.range(0, 15);
    let spread = w.rng.range(5, 3_000);
    (0..rows)
        .map(|_| {
            let draw = w.rng.range(0, 100);
            match heavy {
                Some(key) if draw < heavy_share => Some(key),
                _ if draw >= 100 - null_share => None,
                _ if draw.is_multiple_of(3) => Some(w.rng.range(0, 4) as i64),
                _ => Some(w.rng.range(0, spread) as i64 + 10),
            }
        })
        .collect()
}

impl SqlExchange {
    /// A join of drawn sides under a tiny limit and a drawn budget against the same join without a limit and the
    /// oracle.
    pub(super) fn join_spill(&mut self, w: &mut World) {
        let heavy = w.rng.chance(0.8).then(|| w.rng.range(0, 4) as i64);
        let left_rows = w.rng.range(50, 2_500);
        let right_rows = w.rng.range(50, 4_000);
        let kind = KINDS[w.rng.below(KINDS.len())];
        let null_aware = kind == JoinType::Anti && w.rng.chance(0.4);
        let build =
            if null_aware || w.rng.chance(0.5) { BuildSide::Right } else { BuildSide::Left };
        let drawn = Drawn {
            kind,
            build,
            null_aware,
            left: keys(w, left_rows, heavy),
            right: keys(w, right_rows, heavy),
        };
        let limit = LIMITS[w.rng.below(LIMITS.len())];
        let units = UNITS[w.rng.below(UNITS.len())];
        let seed = w.rng.next_u64();
        if let Err(detail) = self.check_join(&drawn, (limit, units, seed)) {
            self.fail(detail);
        }
    }

    /// Runs `drawn` without a limit and under the operator limit `limit` with `units` per step, both with `seed`.
    fn check_join(
        &mut self,
        drawn: &Drawn,
        (limit, units, seed): (usize, Option<u64>, u64),
    ) -> Result<(), String> {
        let what = format!(
            "a {:?} join building {:?} (null aware {}) of {} and {} rows under {limit} bytes and {units:?} units",
            drawn.kind,
            drawn.build,
            drawn.null_aware,
            drawn.left.len(),
            drawn.right.len()
        );
        let env = StatementEnv::new(1_700_000_000_000_000, seed, MemoryAccount::new(1 << 34));
        let (whole, _) = run(&env, &mut drawn.node()?, None, &what)?;
        let whole = pairs(&whole, drawn.alone())?;
        if whole != drawn.oracle() {
            return Err(format!("{what}: without a limit, other rows than a join by a map"));
        }
        let tight = env.with_operator_memory_limit(limit);
        let (out, spilled) = run(&tight, &mut drawn.node()?, units, &what)?;
        self.joins_checked += 1;
        if spilled {
            self.joins_spilled += 1;
        }
        let out = pairs(&out, drawn.alone())?;
        if out != whole {
            return Err(format!(
                "{what}: {} rows under the limit, {} without it (spilled: {spilled})",
                out.len(),
                whole.len()
            ));
        }
        Ok(())
    }
}

/// Runs `node` in `env` with `units` per step, or steps without a limit: its batches and whether it wrote to the
/// temporary store; a spill file left there is a violation.
fn run(
    env: &StatementEnv,
    node: &mut Node,
    units: Option<u64>,
    what: &str,
) -> Result<(Vec<RecordBatch>, bool), String> {
    let mut driver = match units {
        Some(units) => Driver::with_units(env, units),
        None => Driver::new(env, Budget::unlimited),
    };
    let out = driver.run(node).map_err(|error| format!("{what}: {error}"))?;
    if driver.store.open_files() != 0 {
        return Err(format!("{what}: {} spill files left", driver.store.open_files()));
    }
    Ok((out, driver.store.written_bytes > 0))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_heavy_key_beside_null_keys_joins_in_chunks_with_the_rows_of_a_join_without_a_limit() {
        let mut spread = SqlExchange::default();
        let left: Vec<Option<i64>> = (0..600)
            .map(|i| if i % 7 == 0 { None } else { Some(if i % 3 == 0 { 2 } else { i + 10 }) })
            .collect();
        let right: Vec<Option<i64>> = std::iter::repeat_n(Some(2), 3_000)
            .chain((0..200).map(|i| if i % 9 == 0 { None } else { Some(i + 10) }))
            .collect();
        for kind in KINDS {
            for build in [BuildSide::Right, BuildSide::Left] {
                let drawn = Drawn {
                    kind,
                    build,
                    null_aware: false,
                    left: left.clone(),
                    right: right.clone(),
                };
                assert_eq!(
                    spread.check_join(&drawn, (8 << 10, Some(97), 42)),
                    Ok(()),
                    "{kind:?} {build:?}"
                );
            }
        }
        let not_in = Drawn {
            kind: JoinType::Anti,
            build: BuildSide::Right,
            null_aware: true,
            left: left.clone(),
            right: right.iter().copied().filter(Option::is_some).collect(),
        };
        assert_eq!(spread.check_join(&not_in, (8 << 10, None, 7)), Ok(()));
        assert!(spread.joins_spilled >= 12, "{}", spread.joins_spilled);
    }

    #[test]
    fn drawn_joins_spill_and_give_the_rows_of_one_core_without_a_limit() {
        let mut w = World::new(37, 1, 1, false);
        let mut spread = SqlExchange::default();
        for _ in 0..40 {
            spread.join_spill(&mut w);
        }
        assert_eq!(spread.failed, None);
        assert!(spread.joins_spilled > 10, "{} of {}", spread.joins_spilled, spread.joins_checked);
    }
}
