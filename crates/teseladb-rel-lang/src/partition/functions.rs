//! Translated from utils/adt/partitionfuncs.c and `satisfies_hash_partition` of partitioning/partbounds.c of the reference
//! (see NOTICE).

use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lock::ACCESS_SHARE;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_class, get_rel_name, get_rel_relkind};
use teseladb_rel_catalog::typcache::is_binary_coercible;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::{
    PARTITION_STRATEGY_HASH, PartitionKey, combine, hash_values, partition_ancestors, partition_key,
};

type Value = SqlResult<Option<Datum>>;

/// The functions of the partitions.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_partition_tree", pg_partition_tree),
    ("pg_partition_root", pg_partition_root),
    ("pg_partition_ancestors", pg_partition_ancestors),
    ("satisfies_hash_partition", satisfies_hash_partition),
];

fn has_partitions(kind: u8) -> bool {
    matches!(kind, pg_class::RELKIND_PARTITIONED_TABLE | pg_class::RELKIND_PARTITIONED_INDEX)
}

/// Whether a relation is in a tree of partitions.
fn in_a_tree(s: &mut Session, relation: Oid) -> SqlResult<bool> {
    let class = get_class(s, relation)?;
    Ok(class.is_some_and(|c| c.relispartition || has_partitions(c.relkind)))
}

/// Gives all the rows in one call.
fn rows(call: &mut FnCall<'_>, rows: Vec<Row>) -> Value {
    call.state.set.rows = Some(rows);
    call.state.set.done = true;
    Ok(None)
}

fn pg_partition_tree(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let root = call.arg_oid(0)?;
    if !in_a_tree(s, root)? {
        return rows(call, Vec::new());
    }
    let mut out = Vec::new();
    for (relation, _) in all_inheritors(s, root, ACCESS_SHARE)? {
        let ancestors = partition_ancestors(s, relation)?;
        let level = if relation == root {
            0
        } else {
            ancestors.iter().position(|a| *a == root).map_or(ancestors.len(), |at| at + 1)
        };
        let leaf = !has_partitions(get_rel_relkind(s, relation)?);
        out.push(Row(vec![
            Some(relation.into()),
            ancestors.first().map(|parent| (*parent).into()),
            Some(leaf.into()),
            Some((level as i32).into()),
        ]));
    }
    rows(call, out)
}

fn pg_partition_root(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let relation = call.arg_oid(0)?;
    if !in_a_tree(s, relation)? {
        return Ok(None);
    }
    let ancestors = partition_ancestors(s, relation)?;
    Ok(Some(ancestors.last().copied().unwrap_or(relation).into()))
}

fn pg_partition_ancestors(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let relation = call.arg_oid(0)?;
    if !in_a_tree(s, relation)? {
        return rows(call, Vec::new());
    }
    let mut out = vec![relation];
    out.extend(partition_ancestors(s, relation)?);
    rows(call, out.into_iter().map(|oid| Row(vec![Some(oid.into())])).collect())
}

fn invalid(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

fn wrong_count(key: &PartitionKey, given: usize) -> SqlError {
    let wanted = key.columns.len();
    invalid(format!(
        "number of partitioning columns ({wanted}) does not match number of partition keys provided ({given})"
    ))
}

/// Whether the row with these values in the key goes to the partition with that modulus and that remainder.
fn satisfies_hash_partition(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    if call.args.iter().take(3).any(Option::is_none) {
        return Ok(Some(false.into()));
    }
    let (parent, modulus, remainder) = (call.arg_oid(0)?, call.arg_i32(1)?, call.arg_i32(2)?);
    if modulus <= 0 {
        return Err(invalid(
            "modulus for hash partition must be an integer value greater than zero",
        ));
    }
    if remainder < 0 {
        return Err(invalid(
            "remainder for hash partition must be an integer value greater than or equal to zero",
        ));
    }
    if remainder >= modulus {
        return Err(invalid("remainder for hash partition must be less than modulus"));
    }
    let Some(class) = get_class(s, parent)? else {
        return Err(SqlError::internal(format!("could not open relation with OID {parent}")));
    };
    let key = if class.relkind == pg_class::RELKIND_PARTITIONED_TABLE {
        partition_key(s, parent)?.filter(|k| k.strategy == PARTITION_STRATEGY_HASH)
    } else {
        None
    };
    let Some(key) = key else {
        let name = get_rel_name(s, parent)?.unwrap_or_default();
        return Err(invalid(format!("\"{name}\" is not a hash partitioned table")));
    };
    let hash = if call.info.variadic {
        let Some(values) = call.arg_opt(3) else { return Ok(Some(false.into())) };
        array_hash(s, &key, values, call.info.arg_types.get(3).copied().unwrap_or_default())?
    } else {
        let values = call.args.get(3..).unwrap_or_default();
        if key.columns.len() != values.len() {
            return Err(wrong_count(&key, values.len()));
        }
        check_types(s, &key, call.info.arg_types.get(3..).unwrap_or_default())?;
        hash_values(s, &key.support, values)?
    };
    Ok(Some((hash % modulus as u64 == remainder as u64).into()))
}

fn check_types(s: &mut Session, key: &PartitionKey, given: &[Oid]) -> SqlResult<()> {
    for (i, (column, given)) in key.columns.iter().zip(given).enumerate() {
        let wanted = column.typed.oid;
        if *given != wanted && !is_binary_coercible(s, *given, wanted)? {
            let (wanted, given) = (format_type_be(s, wanted)?, format_type_be(s, *given)?);
            return Err(invalid(format!(
                "column {} of the partition key has type {wanted}, but supplied value is of type {given}",
                i + 1
            )));
        }
    }
    Ok(())
}

fn array_hash(
    s: &mut Session,
    key: &PartitionKey,
    values: &Datum,
    array_type: Oid,
) -> SqlResult<u64> {
    let element = s.type_info(array_type)?.element;
    for (i, column) in key.columns.iter().enumerate() {
        let wanted = column.typed.oid;
        if wanted != element {
            let (wanted, given) = (format_type_be(s, wanted)?, format_type_be(s, element)?);
            return Err(invalid(format!(
                "column {} of the partition key has type \"{wanted}\", but supplied value is of type \"{given}\"",
                i + 1
            )));
        }
    }
    let layout = s.type_info(element)?.layout;
    let values = Array::from_datum(values, layout)?.values;
    if values.len() != key.columns.len() {
        return Err(wrong_count(key, values.len()));
    }
    // They are all of one type, so the function of the first column does for all.
    let by = &key.support[0];
    let mut hash = 0;
    for value in values.iter().flatten() {
        hash = combine(hash, by.hash(s, value)?);
    }
    Ok(hash)
}
