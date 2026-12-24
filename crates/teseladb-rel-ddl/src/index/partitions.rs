//! Translated from the parts of `DefineIndex` of commands/indexcmds.c of the reference (see NOTICE) about the partitioned
//! tables: what their unique indexes need, and the indexes of their partitions.

use teseladb_rel_catalog::forms::PgIndex;
use teseladb_rel_catalog::inherit::has_superclass;
use teseladb_rel_catalog::lsyscache::*;
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::pg_class::RELKIND_FOREIGN_TABLE;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::partition::{
    index_constraint, same_index, set_constraint_parent, set_index_parent,
};
use teseladb_rel_nodes::definitions::{Definitions, IndexClone};
use teseladb_rel_nodes::partition::{
    PARTITION_STRATEGY_HASH, map_by_name, need_partition_key, partition_desc,
};
use teseladb_rel_nodes::{CompareType, IndexStmt};

use super::columns::Shape;
use super::{Defining, define_index};
use crate::rows::{cached, class, column, save};

/// The strategies of the equality in a hash and in a B-tree.
const HASH_EQUAL: i16 = 1;
const BTREE_EQUAL: i16 = 3;

/// Fails if an index cannot keep a partitioned table without two equal rows: its key has to have all the columns of that of
/// the partitions, compared in the same way.
pub(super) fn check_unique(
    s: &mut Session,
    table: Oid,
    stmt: &IndexStmt,
    shape: &Shape,
) -> SqlResult<()> {
    let key = need_partition_key(s, table)?;
    let kind = super::constraint_name(stmt);
    for of in &key.columns {
        let hash = key.strategy == PARTITION_STRATEGY_HASH;
        let strategy = if hash { HASH_EQUAL } else { BTREE_EQUAL };
        let (family, input) = (of.family, of.input_type);
        let equal = get_opfamily_member(s, family, input, input, strategy)?;
        if !equal.is_valid() {
            return Err(SqlError::internal(format!(
                "missing operator {strategy}({input},{input}) in partition opfamily {family}"
            )));
        }
        if of.attribute == 0 {
            let text = format!("unsupported {kind} constraint with partition key definition");
            return Err(SqlError::unsupported(text).detail(format!(
                "{kind} constraints cannot be used when partition keys include expressions."
            )));
        }
        let mut found = false;
        for (i, number) in shape.columns[..shape.key].iter().enumerate() {
            if *number != of.attribute || shape.collations[i] != of.collation {
                continue;
            }
            let operator = equality(s, stmt, shape, i)?;
            if operator == equal {
                found = true;
                break;
            }
            if !shape.exclusions.is_empty() {
                let name = column(s, table, of.attribute)?.attname;
                let operator = get_opname(s, operator)?.unwrap_or_default();
                return Err(SqlError::unsupported(format!(
                    "cannot match partition key to index on column \"{name}\" using non-equal operator \"{operator}\""
                )));
            }
        }
        if !found {
            let name = column(s, table, of.attribute)?.attname;
            let of = get_rel_name(s, table)?.unwrap_or_default();
            let text = format!(
                "{kind} constraint on partitioned table must include all partitioning columns"
            );
            return Err(SqlError::unsupported(text).detail(format!(
                "{kind} constraint on table \"{of}\" lacks column \"{name}\" which is part of the partition key."
            )));
        }
    }
    Ok(())
}

/// The operator that says whether two values of a column of the key are the same.
fn equality(s: &mut Session, stmt: &IndexStmt, shape: &Shape, i: usize) -> SqlResult<Oid> {
    let class = shape.classes[i];
    let (family, input) = get_opclass_opfamily_and_input_type(s, class)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for opclass {class}")))?;
    let operator = if stmt.unique && !stmt.iswithoutoverlaps {
        get_opfamily_member_for_cmptype(s, family, input, input, CompareType::CompareEq)?
    } else {
        shape.exclusions.get(i).copied().unwrap_or(Oid::INVALID)
    };
    if operator.is_valid() {
        return Ok(operator);
    }
    let name = format_type_be(s, input)?;
    let method = get_opfamily_method(s, family)?;
    let method = get_am_name(s, method)?.unwrap_or_default();
    let family = get_opfamily_name(s, family)?.unwrap_or_default();
    let text = format!("could not identify an equality operator for type {name}");
    Err(SqlError::new(states::UNDEFINED_OBJECT, text).detail(format!(
        "There is no suitable operator in operator family \"{family}\" for access method \"{method}\"."
    )))
}

/// Gives every partition of a table its part of a new index: one it has that is alike, or a new one.
pub(super) fn define_parts(
    s: &mut Session,
    table: Oid,
    index: Oid,
    constraint: Oid,
    stmt: &IndexStmt,
    how: Defining,
) -> SqlResult<()> {
    let parts = partition_desc(s, table, true)?.oids.clone();
    let mut valid = true;
    for part in parts {
        s.txn().lock_table(s, part, lock::SHARE, WaitPolicy::Block)?;
        if class(s, part)?.relkind == RELKIND_FOREIGN_TABLE {
            if stmt.unique || stmt.primary {
                let name = get_rel_name(s, table)?.unwrap_or_default();
                return Err(super::no_unique_with_foreign_tables(&name));
            }
            continue;
        }
        valid &= match adopt(s, table, part, index, constraint)? {
            Some(valid) => valid,
            None => {
                let made = clone_index(s, table, part, index, constraint, how)?;
                get_index_isvalid(s, made)?
            }
        };
    }
    if !valid {
        let mut form: PgIndex =
            cached(s, CacheId::Indexrelid, &[index.into()], &format!("index {index}"))?;
        form.indisvalid = false;
        save(s, &form)?;
        increment(s)?;
    }
    Ok(())
}

/// Makes an index of a partition that is like another of its table a part of it, and says whether it can be read.
fn adopt(
    s: &mut Session,
    table: Oid,
    part: Oid,
    index: Oid,
    constraint: Oid,
) -> SqlResult<Option<bool>> {
    let (whole, of_table, of_part) = (s.relation(index)?, s.relation(table)?, s.relation(part)?);
    let map = map_by_name(s, &of_part.desc, &of_table.desc, false)?;
    for own in &of_part.indexes {
        if has_superclass(s, *own)? {
            continue;
        }
        s.txn().lock_table(s, *own, lock::SHARE, WaitPolicy::Block)?;
        let relation = s.relation(*own)?;
        if !same_index(s, &relation, &whole, &map)? {
            continue;
        }
        let mut of_index = Oid::INVALID;
        if constraint.is_valid() {
            of_index = index_constraint(s, part, *own)?;
            if !of_index.is_valid() {
                continue;
            }
        }
        set_index_parent(s, *own, Some(index))?;
        if constraint.is_valid() {
            set_constraint_parent(s, of_index, Some((constraint, part)))?;
            increment(s)?;
        }
        return get_index_isvalid(s, *own).map(Some);
    }
    Ok(None)
}

/// Makes in a partition an index like that of its table.
pub(super) fn clone_index(
    s: &mut Session,
    table: Oid,
    part: Oid,
    index: Oid,
    constraint: Oid,
    how: Defining,
) -> SqlResult<Oid> {
    let (of_table, of_part) = (s.relation(table)?, s.relation(part)?);
    let map = map_by_name(s, &of_part.desc, &of_table.desc, false)?;
    let clone = s.slot::<Definitions>().clone_index;
    let (stmt, _) = clone(s, &IndexClone { table: Oid::INVALID, source: index, columns: &map })?;
    let how = Defining { parent: index, parent_constraint: constraint, text: "", ..how };
    define_index(s, part, &stmt, how)
}
