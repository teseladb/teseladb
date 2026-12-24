//! Translated from catalog/pg_depend.c of the reference (see NOTICE): what the dependencies tell of a sequence, of an index
//! and of a constraint.

use teseladb_rel_core::ids::pg_class::{self, RELATION_RELATION_ID as RELATIONS};
use teseladb_rel_core::ids::pg_constraint::CONSTRAINT_RELATION_ID as CONSTRAINTS;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};

use super::{DependencyType, rows_of, rows_on};
use crate::inherit::partition_ancestors;
use crate::lsyscache::{get_attname, get_attnum, get_rel_relkind};
use crate::object::ObjectAddress;

/// The column a sequence belongs to: `Auto` for `OWNED BY` and `Internal` for an identity column.
pub fn sequence_owner(
    s: &mut Session,
    sequence: Oid,
    how: DependencyType,
) -> SqlResult<Option<(Oid, i32)>> {
    let found = rows_of(s, ObjectAddress::new(RELATIONS, sequence))?;
    let own = found.iter().find(|r| r.refclassid == RELATIONS && r.deptype == how.letter());
    Ok(own.map(|r| (r.refobjid, r.refobjsubid)))
}

/// The sequences that belong to a column, or to any column of the relation with `None`, of a kind or of both.
pub fn owned_sequences(
    s: &mut Session,
    relation: Oid,
    column: Option<i16>,
    how: Option<DependencyType>,
) -> SqlResult<Vec<Oid>> {
    let of =
        ObjectAddress { catalog: RELATIONS, object: relation, sub: column.unwrap_or(0).into() };
    let kinds = [DependencyType::Auto, DependencyType::Internal].map(DependencyType::letter);
    let mut out = Vec::new();
    for row in rows_on(s, of)? {
        // The kind of the other is asked because an index depends on its column too.
        if row.classid == RELATIONS
            && row.objsubid == 0
            && row.refobjsubid != 0
            && kinds.contains(&row.deptype)
            && how.is_none_or(|h| h.letter() == row.deptype)
            && get_rel_relkind(s, row.objid)? == pg_class::RELKIND_SEQUENCE
        {
            out.push(row.objid);
        }
    }
    Ok(out)
}

/// The sequence of an identity column. That of a partition is that of the partitioned table it is of.
pub fn identity_sequence(
    s: &mut Session,
    relation: Oid,
    column: i16,
    missing_ok: bool,
) -> SqlResult<Oid> {
    let (mut relation, mut column) = (relation, column);
    if let Some(root) = partition_ancestors(s, relation)?.last().copied() {
        let name = get_attname(s, relation, column, false)?.unwrap_or_default();
        relation = root;
        column = get_attnum(s, relation, &name)?;
        if column == 0 {
            return Err(SqlError::internal(format!(
                "cache lookup failed for attribute \"{name}\" of relation {relation}"
            )));
        }
    }
    let found = owned_sequences(s, relation, Some(column), Some(DependencyType::Internal))?;
    match found[..] {
        [one] => Ok(one),
        [] if missing_ok => Ok(Oid::INVALID),
        [] => Err(SqlError::internal("no owned sequence found")),
        _ => Err(SqlError::internal("more than one owned sequence found")),
    }
}

/// The constraint an index was made for, or 0.
pub fn index_constraint(s: &mut Session, index: Oid) -> SqlResult<Oid> {
    let found = rows_of(s, ObjectAddress::new(RELATIONS, index))?;
    let own = found.iter().find(|r| {
        r.objsubid == 0
            && r.refclassid == CONSTRAINTS
            && r.refobjsubid == 0
            && r.deptype == DependencyType::Internal.letter()
    });
    Ok(own.map(|r| r.refobjid).unwrap_or_default())
}

/// The foreign keys that need an index.
pub fn index_references(s: &mut Session, index: Oid) -> SqlResult<Vec<Oid>> {
    let found = rows_on(s, ObjectAddress::new(RELATIONS, index))?;
    let needs = found.iter().filter(|r| {
        r.refobjsubid == 0
            && r.classid == CONSTRAINTS
            && r.objsubid == 0
            && r.deptype == DependencyType::Normal.letter()
    });
    Ok(needs.map(|r| r.objid).collect())
}
