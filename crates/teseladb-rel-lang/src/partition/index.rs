//! Translated from `IndexSetParentIndex` of commands/indexcmds.c, `CompareIndexInfo` of catalog/index.c,
//! `ConstraintSetParentConstraint` and `get_relation_idx_constraint_oid` of catalog/pg_constraint.c and, of
//! commands/tablecmds.c of the reference (see NOTICE), `AttachPartitionEnsureIndexes`, `ATExecAttachPartitionIdx` and what it
//! calls: the index of a partition as a piece of the index of its table.

use teseladb_rel_catalog::dependency::{DependencyType, delete_records_of_class, record};
use teseladb_rel_catalog::forms::{Form, PgConstraint, PgIndex, PgInherits};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::{
    index_partition, parents, partition_parent, set_has_subclass, store,
};
use teseladb_rel_catalog::lock::{ACCESS_EXCLUSIVE, ACCESS_SHARE, SHARE_UPDATE_EXCLUSIVE};
use teseladb_rel_catalog::lsyscache::{get_constraint_type, get_opclass_family, get_rel_name};
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::relcache::{
    constraints, exclusion_info, index_expressions, index_predicate,
};
use teseladb_rel_core::ids::{pg_class, pg_constraint as con, pg_index, pg_inherits as inh};
use teseladb_rel_core::relation::{IndexInfo, Relation};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::RangeVar;
use teseladb_rel_nodes::partition::{AttributeMap, map_by_name, map_variables, partition_desc};

use crate::links::Links;

/// What an index has as one.
fn info(relation: &Relation) -> SqlResult<&IndexInfo> {
    let info = relation.index.as_deref();
    info.ok_or_else(|| SqlError::internal(format!("\"{}\" is not an index", relation.name)))
}

fn missing_constraint(constraint: Oid) -> SqlError {
    SqlError::internal(format!("cache lookup failed for constraint {constraint}"))
}

/// Says in `pg_class` whether a relation is a partition.
fn set_is_partition(s: &mut Session, relation: Oid, is: bool) -> SqlResult<()> {
    let row = s.need(CacheId::Reloid, &[relation.into()])?;
    let row = row.with(pg_class::RELISPARTITION, Some(is.into()));
    s.catalog().update(s, pg_class::RELATION_RELATION_ID, row)
}

/// Makes an index a partition of another, or of none.
pub fn set_index_parent(s: &mut Session, index: Oid, parent: Option<Oid>) -> SqlResult<()> {
    let relations = pg_class::RELATION_RELATION_ID;
    let before = parents(s, index)?.into_iter().find(|r| r.inhseqno == 1);
    let changed = match (before, parent) {
        (None, None) => false,
        (None, Some(parent)) => {
            store(s, index, parent, 1)?;
            true
        }
        (Some(row), None) => {
            s.catalog().delete(s, inh::INHERITS_RELATION_ID, &row.row())?;
            true
        }
        (Some(row), Some(parent)) if row.inhparent == parent => false,
        (Some(PgInherits { inhrelid, inhparent, .. }), _) => {
            return Err(SqlError::internal(format!(
                "bogus pg_inherit row: inhrelid {inhrelid} inhparent {inhparent}"
            )));
        }
    };
    if let Some(parent) = parent {
        s.txn().lock_table(s, parent, SHARE_UPDATE_EXCLUSIVE, WaitPolicy::Block)?;
        set_has_subclass(s, parent, true)?;
    }
    set_is_partition(s, index, parent.is_some())?;
    if !changed {
        return Ok(());
    }
    let itself = ObjectAddress::new(relations, index);
    if let Some(parent) = parent {
        let table = s.relation(index)?.table;
        let on = ObjectAddress::new(relations, parent);
        record(s, itself, on, DependencyType::PartitionPrimary)?;
        let on = ObjectAddress::new(relations, table);
        record(s, itself, on, DependencyType::PartitionSecondary)?;
    } else {
        for how in [DependencyType::PartitionPrimary, DependencyType::PartitionSecondary] {
            delete_records_of_class(s, relations, index, relations, how)?;
        }
    }
    increment(s)
}

/// Makes a constraint of a partition a piece of one of its table, or of none. `table` is the partition.
pub fn set_constraint_parent(
    s: &mut Session,
    constraint: Oid,
    parent: Option<(Oid, Oid)>,
) -> SqlResult<()> {
    let (catalog, relations) = (con::CONSTRAINT_RELATION_ID, pg_class::RELATION_RELATION_ID);
    let row = s.lookup(CacheId::Constroid, &[constraint.into()])?;
    let mut form = PgConstraint::of(&*row.ok_or_else(|| missing_constraint(constraint))?)?;
    let itself = ObjectAddress::new(catalog, constraint);
    if let Some((parent, table)) = parent {
        if form.conparentid.is_valid() {
            return Err(SqlError::internal(format!(
                "constraint {constraint} already has a parent constraint"
            )));
        }
        form.conislocal = false;
        form.coninhcount =
            form.coninhcount.checked_add(1).ok_or_else(crate::inheritance::too_many_parents)?;
        form.conparentid = parent;
        s.catalog().update(s, catalog, form.row())?;
        let on = ObjectAddress::new(catalog, parent);
        record(s, itself, on, DependencyType::PartitionPrimary)?;
        let on = ObjectAddress::new(relations, table);
        record(s, itself, on, DependencyType::PartitionSecondary)?;
        return Ok(());
    }
    form.coninhcount -= 1;
    form.conislocal = true;
    form.conparentid = Oid::INVALID;
    s.catalog().update(s, catalog, form.row())?;
    let how = DependencyType::PartitionPrimary;
    delete_records_of_class(s, catalog, constraint, catalog, how)?;
    let how = DependencyType::PartitionSecondary;
    delete_records_of_class(s, catalog, constraint, relations, how)?;
    Ok(())
}

/// The constraint of a table an index is for, or 0.
pub fn index_constraint(s: &mut Session, table: Oid, index: Oid) -> SqlResult<Oid> {
    let kinds = [con::CONSTRAINT_PRIMARY, con::CONSTRAINT_UNIQUE, con::CONSTRAINT_EXCLUSION];
    let found = constraints(s, table)?;
    let found = found.iter().find(|c| kinds.contains(&c.contype) && c.conindid == index);
    Ok(found.map_or(Oid::INVALID, |c| c.oid))
}

/// Whether two indexes are alike. The map gives for each column of the table of the second that of the first.
pub fn same_index(
    s: &mut Session,
    first: &Relation,
    second: &Relation,
    map: &AttributeMap,
) -> SqlResult<bool> {
    let (a, b) = (info(first)?, info(second)?);
    let (row_a, row_b) = (PgIndex::of(&a.row)?, PgIndex::of(&b.row)?);
    if row_a.indisunique != row_b.indisunique
        || row_a.indnullsnotdistinct != row_b.indnullsnotdistinct
        || a.method != b.method
        || a.columns.len() != b.columns.len()
        || a.key_columns != b.key_columns
    {
        return Ok(false);
    }
    for (i, (of_a, of_b)) in a.columns.iter().zip(&b.columns).enumerate() {
        if (*of_a == 0) != (*of_b == 0) {
            return Ok(false);
        }
        if *of_b != 0 {
            let mapped = map.get(*of_b as usize - 1);
            let mapped = mapped.ok_or_else(|| SqlError::internal("incorrect attribute map"))?;
            if mapped != of_a {
                return Ok(false);
            }
        }
        if i < a.key_columns
            && (a.collations[i] != b.collations[i]
                || get_opclass_family(s, a.classes[i])? != get_opclass_family(s, b.classes[i])?)
        {
            return Ok(false);
        }
    }
    let trees = [
        (index_expressions(a)?, index_expressions(b)?),
        (index_predicate(a)?, index_predicate(b)?),
    ];
    for (of_a, mut of_b) in trees {
        if of_a.is_empty() != of_b.is_empty() {
            return Ok(false);
        }
        // The whole row of two tables is not the same.
        if map_variables(&mut of_b, 1, map, Oid::INVALID)? || of_a != of_b {
            return Ok(false);
        }
    }
    if row_a.indisexclusion != row_b.indisexclusion {
        return Ok(false);
    }
    Ok(!row_a.indisexclusion || exclusion_info(s, first)? == exclusion_info(s, second)?)
}

/// Gives to a new partition the indexes of its table: those it has already and are alike, and new ones for the others.
pub fn ensure_indexes(s: &mut Session, parent: Oid, partition: Oid) -> SqlResult<()> {
    let (of_parent, of_partition) = (s.relation(parent)?, s.relation(partition)?);
    let mut own = Vec::with_capacity(of_partition.indexes.len());
    for index in &of_partition.indexes {
        s.txn().lock_table(s, *index, ACCESS_SHARE, WaitPolicy::Block)?;
        own.push(*index);
    }
    if of_partition.kind == pg_class::RELKIND_FOREIGN_TABLE {
        for index in &of_parent.indexes {
            let row = PgIndex::of(&info(&*s.relation(*index)?)?.row)?;
            if row.indisunique || row.indisprimary {
                let (table, of) = (&of_partition.name, &of_parent.name);
                return Err(SqlError::new(
                    states::WRONG_OBJECT_TYPE,
                    format!(
                        "cannot attach foreign table \"{table}\" as partition of partitioned table \"{of}\""
                    ),
                )
                .detail(format!("Partitioned table \"{of}\" contains unique indexes.")));
            }
        }
        return Ok(());
    }
    for index in &of_parent.indexes {
        s.txn().lock_table(s, *index, ACCESS_SHARE, WaitPolicy::Block)?;
        let whole = s.relation(*index)?;
        // An index that is not one of partitions was made with ONLY and is not finished.
        if whole.kind != pg_class::RELKIND_PARTITIONED_INDEX {
            continue;
        }
        let map = map_by_name(s, &of_partition.desc, &of_parent.desc, false)?;
        let constraint = index_constraint(s, parent, *index)?;
        if !adopt_index(s, &whole, constraint, partition, &own, &map)? {
            let clone = s.slot::<Links>().clone_index;
            clone(s, *index, partition, constraint)?;
        }
    }
    Ok(())
}

/// Makes the first index of a partition like that of its table a piece of it, if there is one.
fn adopt_index(
    s: &mut Session,
    whole: &Relation,
    constraint: Oid,
    partition: Oid,
    own: &[Oid],
    map: &AttributeMap,
) -> SqlResult<bool> {
    for index in own {
        let relation = s.relation(*index)?;
        // One that is already of another index, or that is broken, does not do.
        if relation.row.bool(pg_class::RELISPARTITION)?
            || !info(&relation)?.row.bool(pg_index::INDISVALID)?
            || !same_index(s, &relation, whole, map)?
        {
            continue;
        }
        let mut of_index = Oid::INVALID;
        if constraint.is_valid() {
            of_index = index_constraint(s, partition, *index)?;
            if !of_index.is_valid()
                || get_constraint_type(s, constraint)? != get_constraint_type(s, of_index)?
            {
                continue;
            }
        }
        set_index_parent(s, *index, Some(whole.oid))?;
        if constraint.is_valid() {
            set_constraint_parent(s, of_index, Some((constraint, partition)))?;
        }
        increment(s)?;
        return Ok(true);
    }
    Ok(false)
}

/// `ALTER INDEX … ATTACH PARTITION`: makes an index of a partition a piece of an index of its table. Gives the index.
pub fn attach_index(s: &mut Session, whole: Oid, name: &RangeVar) -> SqlResult<ObjectAddress> {
    let table = s.relation(whole)?.table;
    let mut partition = Oid::INVALID;
    let mut locked = false;
    let mut check = |s: &mut Session, var: &RangeVar, found: Oid, old: Oid| {
        let txn = s.txn();
        // The table before its partition, as everyone who takes both.
        if !locked {
            txn.lock_table(s, table, ACCESS_SHARE, WaitPolicy::Block)?;
            locked = true;
        }
        if found != old && partition.is_valid() {
            txn.unlock_table(s, partition, ACCESS_SHARE);
            partition = Oid::INVALID;
        }
        if !found.is_valid() {
            return Ok(());
        }
        let Some(row) = s.lookup(CacheId::Reloid, &[found.into()])? else { return Ok(()) };
        let kind = row.char(pg_class::RELKIND)?;
        if kind != pg_class::RELKIND_INDEX && kind != pg_class::RELKIND_PARTITIONED_INDEX {
            let name = var.relname.as_deref().unwrap_or_default();
            let message = format!("\"{name}\" is not an index");
            return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message));
        }
        partition = s.relation(found)?.table;
        txn.lock_table(s, partition, ACCESS_SHARE, WaitPolicy::Block)?;
        Ok(())
    };
    let how = Lookup { lock: ACCESS_EXCLUSIVE, ..Lookup::default() };
    let index = range_var_relid(s, name, how, Some(&mut check))?;
    let relation = s.relation(index)?;
    let current = if relation.row.bool(pg_class::RELISPARTITION)? {
        partition_parent(s, index, false)?
    } else {
        Oid::INVALID
    };
    let (whole, table) = (s.relation(whole)?, s.relation(table)?);
    if current != whole.oid {
        attach_piece(s, &whole, &table, &relation, current)?;
        validate_whole(s, whole.oid, table.oid)?;
    } else if !info(&whole)?.row.bool(pg_index::INDISVALID)? {
        validate_whole(s, whole.oid, table.oid)?;
    }
    Ok(ObjectAddress::new(pg_class::RELATION_RELATION_ID, index))
}

fn attach_piece(
    s: &mut Session,
    whole: &Relation,
    table: &Relation,
    index: &Relation,
    current: Oid,
) -> SqlResult<()> {
    let partition = s.relation(index.table)?;
    let refused = |code, detail: String| {
        let message = format!(
            "cannot attach index \"{}\" as a partition of index \"{}\"",
            index.name, whole.name
        );
        Err(SqlError::new(code, message).detail(detail))
    };
    let state = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
    let other = index_partition(s, partition.oid, whole.oid)?;
    if other.is_valid() {
        let other = get_rel_name(s, other)?.unwrap_or_default();
        return refused(
            state,
            format!(
                "Another index \"{other}\" is already attached for partition \"{}\".",
                partition.name
            ),
        );
    }
    if current.is_valid() {
        let detail = format!("Index \"{}\" is already attached to another index.", index.name);
        return refused(state, detail);
    }
    if !partition_desc(s, table.oid, true)?.oids.contains(&partition.oid) {
        return refused(
            state,
            format!(
                "Index \"{}\" is not an index on any partition of table \"{}\".",
                index.name, table.name
            ),
        );
    }
    let map = map_by_name(s, &partition.desc, &table.desc, false)?;
    let state = states::INVALID_OBJECT_DEFINITION;
    if !same_index(s, index, whole, &map)? {
        return refused(state, "The index definitions do not match.".to_owned());
    }
    let constraint = index_constraint(s, table.oid, whole.oid)?;
    let mut own = Oid::INVALID;
    if constraint.is_valid() {
        own = index_constraint(s, partition.oid, index.oid)?;
        if !own.is_valid() {
            return refused(
                state,
                format!(
                    "The index \"{}\" belongs to a constraint in table \"{}\" but no constraint exists for index \"{}\".",
                    whole.name, table.name, index.name
                ),
            );
        }
    }
    if info(whole)?.row.bool(pg_index::INDISPRIMARY)? {
        check_not_null(info(index)?, &partition)?;
    }
    set_index_parent(s, index.oid, Some(whole.oid))?;
    if constraint.is_valid() {
        set_constraint_parent(s, own, Some((constraint, partition.oid)))?;
    }
    Ok(())
}

/// The columns of a primary key have to take no null in the partition either.
fn check_not_null(index: &IndexInfo, partition: &Relation) -> SqlResult<()> {
    for number in &index.columns[..index.key_columns] {
        let Some(column) = partition.desc.attribute(*number).filter(|c| !c.not_null) else {
            continue;
        };
        let message = "invalid primary key definition";
        return Err(SqlError::new(states::INVALID_TABLE_DEFINITION, message).detail(format!(
            "Column \"{}\" of relation \"{}\" is not marked NOT NULL.",
            column.name, partition.name
        )));
    }
    Ok(())
}

/// Marks an index as finished once every partition has its piece, and so the ones above it.
pub fn validate_whole(s: &mut Session, whole: Oid, table: Oid) -> SqlResult<()> {
    s.check_stack()?;
    let filter = [(inh::INHPARENT, whole.into())];
    let mut valid = 0;
    for piece in s.catalog().scan(s, inh::INHERITS_RELATION_ID, &filter)? {
        let piece = piece.oid(inh::INHRELID)?;
        let row = s.lookup(CacheId::Indexrelid, &[piece.into()])?;
        let row = row.ok_or_else(|| missing_index(piece))?;
        valid += usize::from(row.bool(pg_index::INDISVALID)?);
    }
    if valid != partition_desc(s, table, true)?.oids.len() {
        return Ok(());
    }
    let row =
        s.lookup(CacheId::Indexrelid, &[whole.into()])?.ok_or_else(|| missing_index(whole))?;
    let row = row.with(pg_index::INDISVALID, Some(true.into()));
    s.catalog().update(s, pg_index::INDEX_RELATION_ID, row)?;
    if s.need(CacheId::Reloid, &[whole.into()])?.bool(pg_class::RELISPARTITION)? {
        increment(s)?;
        let above = (partition_parent(s, whole, false)?, partition_parent(s, table, false)?);
        for relation in [above.0, above.1] {
            s.txn().lock_table(s, relation, ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
        }
        validate_whole(s, above.0, above.1)?;
    }
    Ok(())
}

fn missing_index(index: Oid) -> SqlError {
    SqlError::internal(format!("cache lookup failed for index {index}"))
}
