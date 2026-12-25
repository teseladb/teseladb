//! Translated from `index_constraint_create` and `index_check_primary_key` of catalog/index.c of the reference (see NOTICE).

use teseladb_rel_catalog::dependency::{DependencyType, delete_records_of_class, record};
use teseladb_rel_catalog::forms::{Form, PgClass, PgConstraint, PgIndex};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::functions::F_UNIQUE_KEY_RECHECK;
use teseladb_rel_core::ids::pg_constraint::{
    CONSTRAINT_EXCLUSION, CONSTRAINT_PRIMARY, CONSTRAINT_UNIQUE,
};
use teseladb_rel_core::ids::pg_trigger::{TRIGGER_TYPE_INSERT, TRIGGER_TYPE_UPDATE};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::trigger_ddl::{Firing, create as create_trigger};
use teseladb_rel_nodes::{CreateTrigStmt, IndexStmt, Node};

use super::columns::Shape;
use super::create::not_of_the_system;
use crate::rows::{column, save, stored};
use crate::table::{ConstraintOwner, NewConstraint, create_constraint};

/// A constraint an index enforces.
pub(super) struct IndexConstraint<'a> {
    pub table: &'a PgClass,
    pub index: Oid,
    /// That of the partitioned table, or 0.
    pub parent: Oid,
    pub name: &'a str,
    pub kind: u8,
    pub deferrable: bool,
    pub initially_deferred: bool,
    pub without_overlaps: bool,
}

/// The kind of the constraint of an index.
pub(super) fn kind_of(stmt: &IndexStmt) -> u8 {
    if stmt.primary {
        CONSTRAINT_PRIMARY
    } else if stmt.unique {
        CONSTRAINT_UNIQUE
    } else {
        CONSTRAINT_EXCLUSION
    }
}

/// Makes the constraint of an index and gives its identifier.
pub(super) fn constrain(s: &mut Session, of: &IndexConstraint, shape: &Shape) -> SqlResult<Oid> {
    not_of_the_system(s, of.table)?;
    if !shape.expressions.is_empty() && of.kind != CONSTRAINT_EXCLUSION {
        return Err(SqlError::internal("constraints cannot have index expressions"));
    }
    let table = of.table.oid;
    let own = of.parent.is_valid();
    let mut new = NewConstraint::new(
        of.name,
        of.table.relnamespace,
        of.kind,
        ConstraintOwner::Relation(table),
    );
    new.form = PgConstraint {
        condeferrable: of.deferrable,
        condeferred: of.initially_deferred,
        conparentid: of.parent,
        conindid: of.index,
        conkey: Some(shape.columns[..shape.key].to_vec()),
        conexclop: (!shape.exclusions.is_empty()).then(|| shape.exclusions.clone()),
        conislocal: !own,
        coninhcount: i16::from(own),
        connoinherit: !own,
        conperiod: of.without_overlaps,
        ..new.form
    };
    new.included = shape.columns[shape.key..].to_vec();
    let constraint = create_constraint(s, new)?;
    let itself = ObjectAddress::new(PgConstraint::CATALOG, constraint);
    let index = ObjectAddress::new(PgClass::CATALOG, of.index);
    record(s, index, itself, DependencyType::Internal)?;
    if of.parent.is_valid() {
        let parent = ObjectAddress::new(PgConstraint::CATALOG, of.parent);
        record(s, itself, parent, DependencyType::PartitionPrimary)?;
        let table = ObjectAddress::new(PgClass::CATALOG, table);
        record(s, itself, table, DependencyType::PartitionSecondary)?;
    }
    if of.deferrable {
        let name = match of.kind {
            CONSTRAINT_PRIMARY => "PK_ConstraintTrigger",
            _ => "Unique_ConstraintTrigger",
        };
        let trigger = CreateTrigStmt {
            isconstraint: true,
            trigname: Some(name.to_owned()),
            row: true,
            events: (TRIGGER_TYPE_INSERT | TRIGGER_TYPE_UPDATE) as i16,
            deferrable: true,
            initdeferred: of.initially_deferred,
            ..CreateTrigStmt::default()
        };
        let with = Firing {
            relation: table,
            constraint,
            index: of.index,
            function: F_UNIQUE_KEY_RECHECK,
            internal: true,
            ..Firing::default()
        };
        create_trigger(s, &trigger, "", &with)?;
    }
    Ok(constraint)
}

/// Whether a table has a primary key.
pub(crate) fn has_primary_key(s: &mut Session, table: Oid) -> SqlResult<bool> {
    let indexes = s.relation(table)?.indexes.clone();
    for index in indexes {
        if s.relation(index)?.index.as_ref().is_some_and(|i| i.primary) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Makes an index there was the one of a constraint, which takes the place of the columns the index depended on.
pub(crate) fn use_as_constraint(
    s: &mut Session,
    table: &PgClass,
    stmt: &IndexStmt,
    name: &str,
) -> SqlResult<Oid> {
    let index = stmt.index_oid;
    let found = s.lookup(CacheId::Indexrelid, &[index.into()])?;
    let found = found
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for index {index}")))?;
    let mut form = PgIndex::of(&found)?;
    let shape = Shape {
        columns: form.indkey.0.clone(),
        key: usize::try_from(form.indnkeyatts).unwrap_or_default(),
        expressions: match form.indexprs.as_deref().map(stored).transpose()? {
            Some(Node::List(all)) => all,
            other => other.into_iter().collect(),
        },
        ..Shape::default()
    };
    if stmt.primary {
        check_primary_key(s, table, &shape, form.indnullsnotdistinct, true)?;
    }
    let auto = DependencyType::Auto;
    delete_records_of_class(s, PgClass::CATALOG, index, PgClass::CATALOG, auto)?;
    let of = IndexConstraint {
        table,
        index,
        parent: Oid::INVALID,
        name,
        kind: if stmt.primary { CONSTRAINT_PRIMARY } else { CONSTRAINT_UNIQUE },
        deferrable: stmt.deferrable,
        initially_deferred: stmt.initdeferred,
        without_overlaps: false,
    };
    let constraint = constrain(s, &of, &shape)?;
    if stmt.primary || stmt.deferrable {
        form.indisprimary |= stmt.primary;
        form.indimmediate &= !stmt.deferrable;
        save(s, &form)?;
    }
    Ok(constraint)
}

/// Fails if an index cannot be the primary key of its table.
pub(super) fn check_primary_key(
    s: &mut Session,
    table: &PgClass,
    shape: &Shape,
    nulls_not_distinct: bool,
    is_alter_table: bool,
) -> SqlResult<()> {
    let invalid = |text: String| Err(SqlError::new(states::INVALID_TABLE_DEFINITION, text));
    if (is_alter_table || table.relispartition) && has_primary_key(s, table.oid)? {
        let name = &table.relname;
        return invalid(format!("multiple primary keys for table \"{name}\" are not allowed"));
    }
    if nulls_not_distinct {
        return invalid("primary keys cannot use NULLS NOT DISTINCT indexes".to_owned());
    }
    for number in &shape.columns[..shape.key] {
        if *number == 0 {
            return Err(SqlError::unsupported("primary keys cannot be expressions"));
        }
        if *number < 0 {
            continue;
        }
        let form = column(s, table.oid, *number)?;
        if !form.attnotnull {
            let name = &form.attname;
            return invalid(format!("primary key column \"{name}\" is not marked NOT NULL"));
        }
    }
    Ok(())
}
