//! Translated from `check_new_partition_bound` of partitioning/partbounds.c of the reference (see NOTICE): that a new
//! partition takes no row of another.

use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::{
    PARTITION_STRATEGY_HASH, PARTITION_STRATEGY_LIST, PartitionBounds, PartitionDesc, PartitionKey,
    RangeBound, compare_range_bounds, need_partition_key, partition_desc,
};
use teseladb_rel_nodes::{Node, PartitionBoundSpec};

use super::range_bound_text;

fn wrong(message: String) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, message)
}

fn name_of(s: &mut Session, relation: Oid) -> SqlResult<String> {
    Ok(get_rel_name(s, relation)?.unwrap_or_default())
}

/// Fails if the bound of the new partition called `name` is empty or crosses that of another partition of the table. The
/// text is the one the bound was written in.
pub fn check_new_bound(
    s: &mut Session,
    name: &str,
    parent: Oid,
    spec: &PartitionBoundSpec,
    text: &str,
) -> SqlResult<()> {
    let key = need_partition_key(s, parent)?;
    let desc = partition_desc(s, parent, false)?;
    if spec.is_default {
        let Some(default) = desc.bounds.as_ref().and_then(|b| b.default_index) else {
            return Ok(());
        };
        let other = name_of(s, desc.oids[default])?;
        let message =
            format!("partition \"{name}\" conflicts with existing default partition \"{other}\"");
        return Err(wrong(message).at(text, spec.location));
    }
    let crossed = match key.strategy {
        PARTITION_STRATEGY_HASH => match &desc.bounds {
            Some(bounds) => hash_overlap(s, &desc, bounds, spec)?,
            None => None,
        },
        PARTITION_STRATEGY_LIST => match &desc.bounds {
            Some(bounds) => list_overlap(s, &key, bounds, spec)?,
            None => None,
        },
        _ => {
            let (lower, upper) = range_bounds(s, name, &key, spec, text)?;
            match &desc.bounds {
                Some(bounds) => range_overlap(s, &key, bounds, spec, &lower, &upper)?,
                None => None,
            }
        }
    };
    let Some((with, location)) = crossed else { return Ok(()) };
    let other = name_of(s, desc.oids[with])?;
    let message = format!("partition \"{name}\" would overlap partition \"{other}\"");
    Err(wrong(message).at(text, location))
}

type Overlap = Option<(usize, i32)>;

fn hash_overlap(
    s: &mut Session,
    desc: &PartitionDesc,
    bounds: &PartitionBounds,
    spec: &PartitionBoundSpec,
) -> SqlResult<Overlap> {
    let modulus = spec.modulus;
    let factor = |s: &mut Session, relation: &str, of: i32, at: usize| {
        let other = name_of(s, desc.oids[at])?;
        let message = "every hash partition modulus must be a factor of the next larger modulus";
        Err(wrong(message.to_owned()).detail(format!(
            "The new modulus {modulus} is not {relation} {of}, the modulus of existing partition \"{other}\"."
        )))
    };
    let at = bounds.search_hash(modulus, spec.remainder);
    let next = (at + 1) as usize;
    if at >= 0 {
        let before = bounds.moduli[at as usize].0;
        if modulus % before != 0 {
            return factor(s, "divisible by", before, at as usize);
        }
    }
    if let Some((after, _)) = bounds.moduli.get(next)
        && after % modulus != 0
    {
        return factor(s, "a factor of", *after, next);
    }
    let greatest = bounds.indexes.len();
    let taken = (spec.remainder as usize % greatest..greatest)
        .step_by(modulus as usize)
        .find_map(|remainder| bounds.indexes[remainder]);
    Ok(taken.map(|with| (with, spec.location)))
}

fn list_overlap(
    s: &mut Session,
    key: &PartitionKey,
    bounds: &PartitionBounds,
    spec: &PartitionBoundSpec,
) -> SqlResult<Overlap> {
    for node in &spec.listdatums {
        let Node::Const(value) = node else {
            return Err(SqlError::internal(format!("a bound holds a {}", node.tag())));
        };
        let with = match &value.constvalue {
            None => bounds.null_index,
            Some(datum) => match bounds.search_list(s, &key.support[0], datum)? {
                (at, true) => bounds.indexes[at as usize],
                _ => None,
            },
        };
        if let Some(with) = with {
            return Ok(Some((with, value.location)));
        }
    }
    Ok(None)
}

/// Where a column of a bound was written.
fn location(datums: &[Node], column: usize) -> i32 {
    match datums.get(column) {
        Some(Node::PartitionRangeDatum(datum)) => datum.location,
        _ => -1,
    }
}

/// The column, from 0, in which a comparison ended.
fn column(compared: i32) -> usize {
    (compared.unsigned_abs() as usize).saturating_sub(1)
}

fn range_bounds(
    s: &mut Session,
    name: &str,
    key: &PartitionKey,
    spec: &PartitionBoundSpec,
    text: &str,
) -> SqlResult<(RangeBound, RangeBound)> {
    let lower = RangeBound::new(0, &spec.lowerdatums, true)?;
    let upper = RangeBound::new(0, &spec.upperdatums, false)?;
    let compared = compare_range_bounds(s, &key.support, &lower, &upper)?;
    if compared <= 0 {
        return Ok((lower, upper));
    }
    let from = range_bound_text(s, &spec.lowerdatums)?;
    let to = range_bound_text(s, &spec.upperdatums)?;
    Err(wrong(format!("empty range bound specified for partition \"{name}\""))
        .detail(format!(
            "Specified lower bound {from} is greater than or equal to upper bound {to}."
        ))
        .at(text, location(&spec.lowerdatums, column(compared))))
}

fn range_overlap(
    s: &mut Session,
    key: &PartitionKey,
    bounds: &PartitionBounds,
    spec: &PartitionBoundSpec,
    lower: &RangeBound,
    upper: &RangeBound,
) -> SqlResult<Overlap> {
    let (at, compared) = bounds.search_bound(s, &key.support, lower)?;
    let next = (at + 1) as usize;
    // The bound above the lower one ends a partition: the lower one is inside it.
    if let Some(with) = bounds.indexes[next] {
        return Ok(Some((with, location(&spec.lowerdatums, column(compared)))));
    }
    // Or it starts one, or it is the end of a gap: the new partition has to end before it.
    let Some(datums) = bounds.datums.get(next) else { return Ok(None) };
    let after = RangeBound { index: 0, datums: datums.clone(), lower: true };
    let compared = compare_range_bounds(s, &key.support, &after, upper)?;
    if compared >= 0 {
        return Ok(None);
    }
    let with = bounds.indexes.get(next + 1).copied().flatten();
    let with = with.ok_or_else(|| SqlError::internal("a range bound with no partition above"))?;
    Ok(Some((with, location(&spec.upperdatums, column(compared)))))
}
