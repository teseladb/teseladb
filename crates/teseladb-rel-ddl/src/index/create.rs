//! Translated from `index_create` and `ConstructTupleDescriptor` of catalog/index.c of the reference (see NOTICE): the rows a
//! new index has in the catalogs.

use teseladb_rel_catalog::access_method::IndexMethod;
use teseladb_rel_catalog::bootstrap::GLOBAL_TABLESPACE;
use teseladb_rel_catalog::dependency::{
    DependencyType, record, record_on_single_relation, record_tablespace, record_unique,
};
use teseladb_rel_catalog::forms::{
    Form, PgAttribute, PgClass, PgCollation, PgIndex, PgOpclass, Vector,
};
use teseladb_rel_catalog::inherit::{set_has_subclass, store};
use teseladb_rel_catalog::lsyscache::{
    get_base_element_type, get_collation_isdeterministic, get_relname_relid, get_type,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::{increment, is_system_class, lock};
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::{pg_opclass as class_ids, pg_type};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{IndexStmt, Node, to_text};
use teseladb_rel_plan::util::make::ands_explicit;

use super::columns::Shape;
use super::constraint::{IndexConstraint, constrain};
use crate::rows::{add, cached, column, new_oid};
use crate::table::{
    ColumnUse, ConstraintOwner, NewRelation, check_column_type, class_row, constraint_name_is_used,
};

/// An index ready to be made.
pub(super) struct NewIndex<'a> {
    pub stmt: &'a IndexStmt,
    pub table: &'a PgClass,
    pub name: &'a str,
    /// The names of its columns.
    pub names: &'a [String],
    pub shape: &'a Shape,
    pub am: Oid,
    pub method: IndexMethod,
    pub tablespace: Oid,
    pub options: Vec<String>,
    /// The identifier it will have, or 0 for a new one.
    pub oid: Oid,
    /// The index of the partitioned table it is a part of, and its constraint.
    pub parent: Oid,
    pub parent_constraint: Oid,
    /// It can be read; false while others change the table, or when some partition lacks it.
    pub valid: bool,
    /// Those that change the table write in it.
    pub ready: bool,
}

/// Fails for what no index can be made of.
fn check(s: &mut Session, new: &NewIndex) -> SqlResult<()> {
    let (table, stmt, shape) = (new.table, new.stmt, new.shape);
    not_of_the_system(s, table)?;
    let patterns = [
        class_ids::TEXT_BTREE_PATTERN_OPS_OID,
        class_ids::VARCHAR_BTREE_PATTERN_OPS_OID,
        class_ids::BPCHAR_BTREE_PATTERN_OPS_OID,
    ];
    for (collation, class) in shape.collations.iter().zip(&shape.classes) {
        if collation.is_valid()
            && patterns.contains(class)
            && !get_collation_isdeterministic(s, *collation)?
        {
            let form = opclass(s, *class)?;
            let text = format!(
                "nondeterministic collations are not supported for operator class \"{}\"",
                form.opcname
            );
            return Err(SqlError::unsupported(text));
        }
    }
    if stmt.concurrent && is_system_class(table) {
        let text = "concurrent index creation on system catalog tables is not supported";
        return Err(SqlError::unsupported(text));
    }
    if stmt.concurrent && !shape.exclusions.is_empty() {
        let text = "concurrent index creation for exclusion constraints is not supported";
        return Err(SqlError::unsupported(text));
    }
    if table.relisshared {
        let text = "shared indexes cannot be created after initdb";
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text));
    }
    Ok(())
}

/// Fails for a table of the catalogs, unless they can be changed.
pub(super) fn not_of_the_system(s: &Session, table: &PgClass) -> SqlResult<()> {
    if is_system_class(table) && !s.guc.on("allow_system_table_mods", false) {
        let text = "user-defined indexes on system catalog tables are not supported";
        return Err(SqlError::unsupported(text));
    }
    Ok(())
}

fn opclass(s: &mut Session, class: Oid) -> SqlResult<PgOpclass> {
    cached(s, CacheId::Claoid, &[class.into()], &format!("operator class {class}"))
}

/// A column with what a type gives it.
fn set_type(s: &mut Session, form: &mut PgAttribute, type_oid: Oid, typmod: i32) -> SqlResult<()> {
    let of = get_type(s, type_oid)?;
    form.atttypid = type_oid;
    form.atttypmod = typmod;
    form.attlen = of.typlen;
    form.attbyval = of.typbyval;
    form.attalign = of.typalign;
    form.attstorage = of.typstorage;
    form.attcompression = 0;
    Ok(())
}

/// The columns of the index: those of the table, with the type its method keeps.
fn columns(s: &mut Session, new: &NewIndex) -> SqlResult<Vec<PgAttribute>> {
    let shape = new.shape;
    let mut expressions = shape.expressions.iter();
    let mut out = Vec::with_capacity(shape.columns.len());
    for (i, (number, name)) in shape.columns.iter().zip(new.names).enumerate() {
        let of_key = i < shape.key;
        let mut form = PgAttribute { attname: name.clone(), ..PgAttribute::default() };
        form.attislocal = true;
        form.attcollation = if of_key { shape.collations[i] } else { Oid::INVALID };
        if *number != 0 {
            let from = column(s, new.table.oid, *number)?;
            form = PgAttribute {
                atttypid: from.atttypid,
                attlen: from.attlen,
                attndims: from.attndims,
                atttypmod: from.atttypmod,
                attbyval: from.attbyval,
                attalign: from.attalign,
                attstorage: from.attstorage,
                attcompression: from.attcompression,
                ..form
            };
        } else {
            let node = expressions
                .next()
                .ok_or_else(|| SqlError::internal("too few entries in indexprs list"))?;
            let typed = describe(s, node)?;
            set_type(s, &mut form, typed.oid, typed.modifier)?;
            check_column_type(s, Some(name), typed.oid, form.attcollation, ColumnUse::default())?;
        }
        let mut kept = new.method.key_type;
        if of_key {
            let class = opclass(s, shape.classes[i])?;
            if class.opckeytype.is_valid() {
                kept = class.opckeytype;
            }
            if kept == pg_type::ANYELEMENTOID && class.opcintype == pg_type::ANYARRAYOID {
                kept = get_base_element_type(s, form.atttypid)?;
                if !kept.is_valid() {
                    let of = form.atttypid;
                    let text = format!("could not get element type of array type {of}");
                    return Err(SqlError::internal(text));
                }
            }
        }
        if kept.is_valid() && kept != form.atttypid {
            set_type(s, &mut form, kept, -1)?;
        }
        out.push(form);
    }
    Ok(out)
}

fn add_rows(s: &mut Session, new: &NewIndex, oid: Oid) -> SqlResult<()> {
    let (stmt, table, shape) = (new.stmt, new.table, new.shape);
    let partitioned = table.relkind == RELKIND_PARTITIONED_TABLE;
    let kind = if partitioned { RELKIND_PARTITIONED_INDEX } else { RELKIND_INDEX };
    let columns = columns(s, new)?;
    let relation = NewRelation {
        oid,
        tablespace: new.tablespace,
        method: new.am,
        columns,
        persistence: table.relpersistence,
        options: (!new.options.is_empty()).then(|| new.options.clone()),
        ..NewRelation::new(new.name, table.relnamespace, table.relowner, kind)
    };
    let form = PgClass {
        reltuples: 0.0,
        relispartition: new.parent.is_valid(),
        ..class_row(&relation, None)?
    };
    add(s, &form)?;
    if partitioned && form.reltablespace.is_valid() {
        record_tablespace(s, PgClass::CATALOG, oid, form.reltablespace)?;
    }
    for (i, (form, number)) in relation.columns.into_iter().zip(1i16..).enumerate() {
        let options = shape.class_options.get(i).filter(|o| !o.is_empty()).cloned();
        let form = PgAttribute { attrelid: oid, attnum: number, attoptions: options, ..form };
        add(s, &form)?;
    }
    let predicate =
        (!shape.predicate.is_empty()).then(|| to_text(&ands_explicit(shape.predicate.clone())));
    let expressions =
        (!shape.expressions.is_empty()).then(|| to_text(&Node::List(shape.expressions.clone())));
    let form = PgIndex {
        indexrelid: oid,
        indrelid: table.oid,
        indnatts: shape.columns.len() as i16,
        indnkeyatts: shape.key as i16,
        indisunique: stmt.unique,
        indnullsnotdistinct: stmt.nulls_not_distinct,
        indisprimary: stmt.primary,
        indisexclusion: !shape.exclusions.is_empty(),
        indimmediate: !stmt.deferrable,
        indisclustered: false,
        indisvalid: new.valid,
        indcheckxmin: false,
        indisready: new.ready,
        indislive: true,
        indisreplident: false,
        indkey: Vector(shape.columns.clone()),
        indcollation: Vector(shape.collations.clone()),
        indclass: Vector(shape.classes.clone()),
        indoption: Vector(shape.order.clone()),
        indexprs: expressions,
        indpred: predicate,
    };
    add(s, &form)
}

/// What the index depends on, besides its constraint if it has one.
fn record_needs(s: &mut Session, new: &NewIndex, oid: Oid) -> SqlResult<()> {
    let (table, shape) = (new.table.oid, new.shape);
    let own = ObjectAddress::new(PgClass::CATALOG, oid);
    if !new.stmt.isconstraint {
        let numbers = shape.columns.iter().filter(|n| **n != 0);
        let mut on: Vec<_> = numbers.map(|n| ObjectAddress::column(table, *n)).collect();
        if on.is_empty() {
            on.push(ObjectAddress::new(PgClass::CATALOG, table));
        }
        record_unique(s, own, on, DependencyType::Auto)?;
    }
    if new.parent.is_valid() {
        let parent = ObjectAddress::new(PgClass::CATALOG, new.parent);
        record(s, own, parent, DependencyType::PartitionPrimary)?;
        let table = ObjectAddress::new(PgClass::CATALOG, table);
        record(s, own, table, DependencyType::PartitionSecondary)?;
    }
    let collations =
        shape.collations.iter().filter(|c| c.is_valid() && **c != DEFAULT_COLLATION_OID);
    let mut on: Vec<_> = collations.map(|c| ObjectAddress::new(PgCollation::CATALOG, *c)).collect();
    on.extend(shape.classes.iter().map(|c| ObjectAddress::new(PgOpclass::CATALOG, *c)));
    record_unique(s, own, on, DependencyType::Normal)?;
    let (normal, auto) = (DependencyType::Normal, DependencyType::Auto);
    if !shape.expressions.is_empty() {
        let node = Node::List(shape.expressions.clone());
        record_on_single_relation(s, own, &node, table, normal, auto, false)?;
    }
    if !shape.predicate.is_empty() {
        let node = Node::List(shape.predicate.clone());
        record_on_single_relation(s, own, &node, table, normal, auto, false)?;
    }
    Ok(())
}

/// Writes the rows of an index, and gives its identifier and that of its constraint, 0 when it has none. The first one is 0
/// if the name is taken and the command does not mind.
pub(super) fn create(s: &mut Session, new: &NewIndex) -> SqlResult<(Oid, Oid)> {
    check(s, new)?;
    let (stmt, table, name) = (new.stmt, new.table, new.name);
    if get_relname_relid(s, name, table.relnamespace)?.is_valid() {
        let text = format!("relation \"{name}\" already exists");
        if stmt.if_not_exists {
            let text = format!("{text}, skipping");
            s.notice(SqlError { code: states::DUPLICATE_TABLE, ..SqlError::notice(text) });
            return Ok((Oid::INVALID, Oid::INVALID));
        }
        return Err(SqlError::new(states::DUPLICATE_TABLE, text));
    }
    if stmt.isconstraint && constraint_name_is_used(s, ConstraintOwner::Relation(table.oid), name)?
    {
        let text =
            format!("constraint \"{name}\" for relation \"{}\" already exists", table.relname);
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
    }
    if new.tablespace == GLOBAL_TABLESPACE {
        return Err(SqlError::internal("an index of its own in pg_global tablespace"));
    }
    let oid = if new.oid.is_valid() { new.oid } else { new_oid::<PgClass>(s)? };
    let txn = s.txn();
    txn.lock_table(s, oid, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    add_rows(s, new, oid)?;
    if new.parent.is_valid() {
        store(s, oid, new.parent, 1)?;
        txn.lock_table(s, new.parent, lock::SHARE_UPDATE_EXCLUSIVE, WaitPolicy::Block)?;
        set_has_subclass(s, new.parent, true)?;
    }
    let mut constraint = Oid::INVALID;
    if stmt.isconstraint {
        let of = IndexConstraint {
            table,
            index: oid,
            parent: new.parent_constraint,
            name,
            kind: super::constraint::kind_of(stmt),
            deferrable: stmt.deferrable,
            initially_deferred: stmt.initdeferred,
            without_overlaps: stmt.iswithoutoverlaps,
        };
        constraint = constrain(s, &of, new.shape)?;
    }
    record_needs(s, new, oid)?;
    increment(s)?;
    let relation = s.relation(oid)?;
    if table.relkind != RELKIND_PARTITIONED_TABLE {
        s.store().create(s, &relation)?;
    }
    Ok((oid, constraint))
}
