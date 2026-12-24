//! The partitions that can hold rows a condition accepts, from the steps the planner made of it. Translated from the part
//! of partitioning/partprune.c of the reference that runs the steps (see NOTICE).

use std::ops::Range;

use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult};

use super::bounds::{BoundDatum, PartitionBounds, Support, compare_to_values, hash_values};
use super::{
    PARTITION_STRATEGY_HASH, PARTITION_STRATEGY_LIST, PARTITION_STRATEGY_RANGE, PartitionDesc,
    PartitionKey,
};
use crate::{
    Bitmapset, Node, PartitionPruneCombineOp, PartitionPruneStepCombine, PartitionPruneStepOp,
};

/// The strategies of a B-tree.
const LESS: u16 = 1;
const LESS_EQUAL: u16 = 2;
const EQUAL: u16 = 3;
const GREATER_EQUAL: u16 = 4;
const GREATER: u16 = 5;
/// The strategy the planner gives to `<>`.
const NOT_EQUAL: u16 = 0;

/// Gives the value of an expression of a step that is not a constant: the step, the column of the key and the expression.
pub type StepValue<'a> =
    dyn FnMut(&mut Session, i32, usize, &Node) -> SqlResult<Option<Datum>> + 'a;

/// What a step found: places in `PartitionBounds::indexes`, and the partitions that have none.
#[derive(Clone, Debug, Default)]
struct Found {
    offsets: Bitmapset,
    null: bool,
    default: bool,
}

/// The partitions, by their place, in which there can be rows that meet the steps.
pub fn matching_partitions(
    s: &mut Session,
    key: &PartitionKey,
    desc: &PartitionDesc,
    steps: &[Node],
    value: &mut StepValue<'_>,
) -> SqlResult<Bitmapset> {
    let Some(bounds) = &desc.bounds else { return Ok(Bitmapset::new()) };
    if steps.is_empty() {
        return Ok((0..desc.oids.len()).collect());
    }
    let mut results: Vec<Option<Found>> = vec![None; steps.len()];
    for step in steps {
        let (id, found) = match step {
            Node::PartitionPruneStepOp(op) => {
                (op.step.step_id, base_step(s, key, bounds, op, value)?)
            }
            Node::PartitionPruneStepCombine(combine) => {
                (combine.step.step_id, combine_step(bounds, combine, &results)?)
            }
            other => {
                let text = format!("invalid pruning step type: {}", other.tag());
                return Err(SqlError::internal(text));
            }
        };
        *results.get_mut(id as usize).ok_or_else(wrong_argument)? = Some(found);
    }
    let last = results.pop().flatten().ok_or_else(wrong_argument)?;
    let mut partitions = Bitmapset::new();
    let mut default = last.default;
    for offset in last.offsets.iter() {
        match bounds.indexes.get(offset).copied().flatten() {
            Some(partition) => {
                partitions.insert(partition);
            }
            // The values here have no partition of their own: they are in the default one.
            None => default = true,
        }
    }
    let null = bounds.null_index.filter(|_| last.null);
    for special in [null, bounds.default_index.filter(|_| default)].into_iter().flatten() {
        partitions.insert(special);
    }
    Ok(partitions)
}

fn wrong_argument() -> SqlError {
    SqlError::internal("invalid pruning combine step argument")
}

fn combine_step(
    bounds: &PartitionBounds,
    step: &PartitionPruneStepCombine,
    results: &[Option<Found>],
) -> SqlResult<Found> {
    let mut found: Option<Found> = None;
    for source in &step.source_stepids {
        let source = match source {
            Node::IntItem(id) if *id < step.step.step_id => results.get(*id as usize),
            _ => None,
        };
        let source = source.and_then(Option::as_ref).ok_or_else(wrong_argument)?;
        found = Some(match (found, step.combine_op) {
            (None, _) => source.clone(),
            (Some(before), PartitionPruneCombineOp::PartpruneCombineUnion) => Found {
                offsets: before.offsets.union(&source.offsets),
                null: before.null || source.null,
                default: before.default || source.default,
            },
            (Some(before), PartitionPruneCombineOp::PartpruneCombineIntersect) => Found {
                offsets: before.offsets.intersect(&source.offsets),
                null: before.null && source.null,
                default: before.default && source.default,
            },
        });
    }
    // A step with no sources asks for everything.
    Ok(found.unwrap_or_else(|| Found {
        offsets: (0..bounds.indexes.len()).collect(),
        null: bounds.null_index.is_some(),
        default: bounds.default_index.is_some(),
    }))
}

fn base_step(
    s: &mut Session,
    key: &PartitionKey,
    bounds: &PartitionBounds,
    step: &PartitionPruneStepOp,
    value: &mut StepValue<'_>,
) -> SqlResult<Found> {
    let mut sides = step.exprs.iter().zip(&step.cmpfns);
    // The value of each column of the key, and how to compare it with the bounds.
    let mut values: Vec<Option<Datum>> = Vec::with_capacity(key.columns.len());
    let mut by: Vec<Support> = Vec::with_capacity(key.columns.len());
    let mut given = 0;
    for (column, support) in key.support.iter().enumerate() {
        let is_null = step.nullkeys.contains(column);
        if !is_null && column > given && key.strategy == PARTITION_STRATEGY_RANGE {
            // Only a prefix of the key says anything of a range.
            break;
        }
        let side = if is_null { None } else { sides.next() };
        let Some((expr, function)) = side else {
            values.push(None);
            by.push(support.clone());
            continue;
        };
        let found = match expr {
            Node::Const(constant) => constant.constvalue.clone(),
            expr => value(s, step.step.step_id, column, expr)?,
        };
        // The operators are strict: nothing is equal to a null, or less, or greater.
        let Some(found) = found else { return Ok(Found::default()) };
        let Node::OidItem(function) = function else { return Err(wrong_argument()) };
        by.push(compare_with(s, support, *function)?);
        values.push(Some(found));
        given += 1;
    }
    let strategy = step.opstrategy;
    match key.strategy {
        PARTITION_STRATEGY_HASH => hash(s, key, bounds, &by, &values, given + step.nullkeys.len()),
        PARTITION_STRATEGY_LIST => {
            let value = values.into_iter().flatten().next();
            list(s, bounds, by.first(), strategy, value, !step.nullkeys.is_empty())
        }
        _ => {
            let values: Vec<Datum> = values.into_iter().map_while(|v| v).collect();
            let columns = key.columns.len();
            range(s, bounds, &by, strategy, &values, columns, !step.nullkeys.is_empty())
        }
    }
}

/// The comparison of a step, which between two types is not the one of the key.
fn compare_with(s: &mut Session, support: &Support, function: Oid) -> SqlResult<Support> {
    if function == support.function.oid {
        return Ok(support.clone());
    }
    Ok(Support { function: s.function(function)?, collation: support.collation })
}

fn hash(
    s: &mut Session,
    key: &PartitionKey,
    bounds: &PartitionBounds,
    by: &[Support],
    values: &[Option<Datum>],
    known: usize,
) -> SqlResult<Found> {
    // Without every column there is no hash, and any partition will do.
    if known != key.columns.len() {
        return Ok(Found { offsets: (0..bounds.indexes.len()).collect(), ..Found::default() });
    }
    let at = (hash_values(s, by, values)? % bounds.indexes.len() as u64) as usize;
    let offsets =
        if bounds.indexes[at].is_some() { Bitmapset::singleton(at) } else { Bitmapset::new() };
    Ok(Found { offsets, ..Found::default() })
}

fn list(
    s: &mut Session,
    bounds: &PartitionBounds,
    by: Option<&Support>,
    strategy: u16,
    value: Option<Datum>,
    is_null: bool,
) -> SqlResult<Found> {
    let has_default = bounds.default_index.is_some();
    let count = bounds.datums.len();
    if is_null {
        let null = bounds.null_index.is_some();
        return Ok(Found { null, default: !null && has_default, ..Found::default() });
    }
    if count == 0 {
        return Ok(Found { default: has_default, ..Found::default() });
    }
    let all = || (0..count).collect::<Bitmapset>();
    let (Some(value), Some(by)) = (value, by) else {
        return Ok(Found { offsets: all(), default: has_default, null: false });
    };
    let (at, equal) = bounds.search_list(s, by, &value)?;
    let next = (at + 1) as usize;
    let offsets = match strategy {
        NOT_EQUAL => {
            let mut offsets = all();
            if equal {
                offsets.remove(at as usize);
            }
            offsets
        }
        EQUAL if equal => {
            return Ok(Found { offsets: Bitmapset::singleton(at as usize), ..Found::default() });
        }
        EQUAL => Bitmapset::new(),
        GREATER_EQUAL if equal => (next - 1..count).collect(),
        GREATER_EQUAL | GREATER => (next..count).collect(),
        LESS if equal => (0..next - 1).collect(),
        LESS_EQUAL | LESS => (0..next).collect(),
        other => return Err(wrong_strategy(other)),
    };
    // The values between those of the partitions are in the default one.
    Ok(Found { offsets, default: has_default, null: false })
}

fn wrong_strategy(strategy: u16) -> SqlError {
    SqlError::internal(format!("invalid strategy number {strategy}"))
}

/// The bounds around the one at `at` whose first columns are these values too.
fn same_prefix(
    s: &mut Session,
    bounds: &PartitionBounds,
    by: &[Support],
    values: &[Datum],
    at: usize,
) -> SqlResult<Range<usize>> {
    let mut same = |i: usize| Ok(compare_to_values(s, by, &bounds.datums[i], values)? == 0);
    let (mut first, mut last) = (at, at);
    while first > 0 && same(first - 1)? {
        first -= 1;
    }
    while last + 1 < bounds.datums.len() && same(last + 1)? {
        last += 1;
    }
    Ok(first..last + 1)
}

/// Every place found is that of the upper bound of the partition with the values.
fn range(
    s: &mut Session,
    bounds: &PartitionBounds,
    by: &[Support],
    strategy: u16,
    values: &[Datum],
    columns: usize,
    has_nulls: bool,
) -> SqlResult<Found> {
    let has_default = bounds.default_index.is_some();
    let count = bounds.datums.len();
    if count == 0 || has_nulls {
        return Ok(Found { default: has_default, ..Found::default() });
    }
    if values.is_empty() {
        return Ok(Found { offsets: (0..=count).collect(), default: has_default, null: false });
    }
    let partial = values.len() < columns;
    let default = partial && has_default;
    let (at, equal) = bounds.search_range(s, by, values)?;
    let next = (at + 1) as usize;
    let same = if equal && partial {
        Some(same_prefix(s, bounds, by, values, at as usize)?)
    } else {
        None
    };
    let (mut low, mut high) = (0, count);
    match (strategy, same) {
        (EQUAL, Some(same)) => {
            // The column after the values says whether a bound leaves rows with them at that side.
            let after = |at: usize| &bounds.datums[at][values.len()];
            low = same.start + usize::from(*after(same.start) == BoundDatum::Min);
            high = same.end - usize::from(*after(same.end - 1) == BoundDatum::Max);
        }
        (EQUAL, None) => {
            return Ok(Found { offsets: Bitmapset::singleton(next), default, null: false });
        }
        (GREATER_EQUAL, Some(same)) => low = same.start,
        (GREATER, Some(same)) => low = same.end,
        (GREATER_EQUAL | GREATER, None) => low = next,
        (LESS_EQUAL, Some(same)) => high = same.end,
        (LESS, Some(same)) => high = same.start,
        (LESS, None) if equal => high = next - 1,
        (LESS_EQUAL | LESS, None) => high = next,
        (other, _) => return Err(wrong_strategy(other)),
    }
    if values.len() == 1 && strategy != EQUAL {
        // Where the first or the last partition has no end, there is nothing outside for the default one.
        if low < count && bounds.indexes[low].is_none() && bounds.datums[low][0] == BoundDatum::Min
        {
            low += 1;
        }
        if high >= 1
            && bounds.indexes[high].is_none()
            && bounds.datums[high - 1][0] == BoundDatum::Max
        {
            high -= 1;
        }
    }
    let offsets = if low <= high { (low..=high).collect() } else { Bitmapset::new() };
    Ok(Found { offsets, default, null: false })
}
