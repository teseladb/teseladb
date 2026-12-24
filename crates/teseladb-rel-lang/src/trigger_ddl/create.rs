//! Translated from `CreateTriggerFiringOn` of commands/trigger.c of the reference (see NOTICE): `CREATE TRIGGER`, for a table
//! and for its partitions.

use teseladb_rel_catalog::acl::{AclResult, class_check, object_check, relation_kind, require};
use teseladb_rel_catalog::dependency::{
    DependencyType, delete_records, record, record_on_expression,
};
use teseladb_rel_catalog::forms::{Form, PgConstraint, PgTrigger, Vector};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lock::{ACCESS_SHARE, SHARE_ROW_EXCLUSIVE};
use teseladb_rel_catalog::lsyscache::{get_rel_name, get_rel_relkind};
use teseladb_rel_catalog::namespace::{Lookup, name_list_to_string, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_trigger::TRIGGER_TYPE_ROW;
use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_constraint as con, pg_proc, pg_type};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::{map_by_name, map_variables, partition_desc};
use teseladb_rel_nodes::{ACL_EXECUTE, ACL_TRIGGER, CreateTrigStmt, Node, ObjectType, to_text};
use teseladb_rel_parse::analyze::func::lookup_function;

use super::{FIRES_ON_ORIGIN, Kind, NEW, OLD, already, checks, named, when};
use crate::partition::check_usage_of_types;
use crate::tables::{address, open, open_oid, refuse_catalog};

/// The longest name the catalogs keep.
const LONGEST_NAME: usize = 63;

/// What a trigger is made with besides its statement. The commands of the tables make their own with it.
#[derive(Clone, Debug)]
pub struct Firing {
    /// The relation it is on, or 0 for the one the statement names.
    pub relation: Oid,
    /// The other relation of a constraint, or 0 for the one the statement names.
    pub other: Oid,
    /// The constraint it is for.
    pub constraint: Oid,
    /// The index of that constraint.
    pub index: Oid,
    /// The function, or 0 for the one the statement names.
    pub function: Oid,
    /// The trigger of the partitioned table it is a copy of.
    pub parent: Oid,
    /// The condition, resolved already.
    pub condition: Option<Node>,
    /// Whether a command makes it for itself.
    pub internal: bool,
    /// Whether it is on a partition because it is on its table.
    pub in_partition: bool,
    /// When it fires.
    pub enabled: u8,
}

impl Default for Firing {
    fn default() -> Firing {
        Firing {
            relation: Oid::INVALID,
            other: Oid::INVALID,
            constraint: Oid::INVALID,
            index: Oid::INVALID,
            function: Oid::INVALID,
            parent: Oid::INVALID,
            condition: None,
            internal: false,
            in_partition: false,
            enabled: FIRES_ON_ORIGIN,
        }
    }
}

/// Makes a trigger, and those of the partitions of its table. `text` is the one of the statement.
pub fn create(
    s: &mut Session,
    stmt: &CreateTrigStmt,
    text: &str,
    with: &Firing,
) -> SqlResult<ObjectAddress> {
    s.check_stack()?;
    let on = match &stmt.relation {
        _ if with.relation.is_valid() => open_oid(s, with.relation, SHARE_ROW_EXCLUSIVE)?,
        Some(name) => open(s, name, SHARE_ROW_EXCLUSIVE)?,
        None => return Err(SqlError::internal("a trigger has no relation")),
    };
    checks::relation(&on, stmt)?;
    refuse_catalog(s, &on)?;
    let other = other_relation(s, stmt, with)?;
    if !with.internal {
        check_privileges(s, &on, other)?;
    }
    let recurse = !with.internal && stmt.row && on.kind == pg_class::RELKIND_PARTITIONED_TABLE;
    if recurse {
        all_inheritors(s, on.oid, SHARE_ROW_EXCLUSIVE)?;
    }
    let row = if stmt.row { TRIGGER_TYPE_ROW } else { 0 };
    let kind = Kind(row | i32::from(stmt.timing) | i32::from(stmt.events));
    checks::kind(kind, stmt)?;
    let transitions = checks::transitions(s, &on, kind, stmt)?;
    let (condition, tables) = match (&with.condition, &stmt.when_clause) {
        (Some(condition), _) => (Some(condition.clone()), Vec::new()),
        (None, Some(clause)) => {
            let found = when::analyze(s, &on, kind, clause, text)?;
            (Some(found.expr), found.rtable)
        }
        (None, None) => (None, Vec::new()),
    };
    let function = function(s, stmt, with)?;
    let name = stmt.trigname.as_deref().unwrap_or_default();
    let existing = if with.internal { None } else { named(s, on.oid, name)? };
    if let Some(existing) = &existing {
        check_replace(existing, stmt, with, name, &on.name)?;
    }
    let oid = match &existing {
        Some(existing) => existing.oid,
        None => s.catalog().new_oid(s, PgTrigger::CATALOG)?,
    };
    let mut constraint = with.constraint;
    if stmt.isconstraint && !constraint.is_valid() {
        constraint = create_constraint(s, stmt, name, &on)?;
    }
    let args = arguments(stmt)?;
    let columns = columns(s, stmt, &on)?;
    let row = PgTrigger {
        oid,
        tgrelid: on.oid,
        tgparentid: with.parent,
        tgname: if with.internal { internal_name(name, oid) } else { name.to_owned() },
        tgfoid: function,
        tgtype: kind.0 as i16,
        tgenabled: with.enabled,
        tgisinternal: with.internal,
        tgconstrrelid: other,
        tgconstrindid: with.index,
        tgconstraint: constraint,
        tgdeferrable: stmt.deferrable,
        tginitdeferred: stmt.initdeferred,
        tgnargs: stmt.args.len() as i16,
        tgattr: Vector(columns),
        tgargs: Some(Datum::Bytes(args.into())),
        tgqual: condition.as_ref().map(to_text),
        tgoldtable: transitions.old,
        tgnewtable: transitions.new,
    };
    store(s, &row, existing.is_some())?;
    let itself = depend(s, &row, with)?;
    if let Some(condition) = condition.as_ref().filter(|_| !tables.is_empty()) {
        if !with.internal {
            check_usage_of_types(s, condition, &tables)?;
        }
        record_on_expression(s, itself, condition, &tables, DependencyType::Normal)?;
    }
    if recurse {
        create_in_partitions(s, stmt, text, &row, &on, (with.other, condition.as_ref()))?;
    }
    Ok(itself)
}

/// Writes the row of a trigger, and in that of its relation that it has some.
fn store(s: &mut Session, row: &PgTrigger, exists: bool) -> SqlResult<()> {
    let catalog = s.catalog();
    if exists {
        catalog.update(s, PgTrigger::CATALOG, row.row())?;
    } else {
        catalog.insert(s, PgTrigger::CATALOG, row.row())?;
    }
    let class = s.need(CacheId::Reloid, &[row.tgrelid.into()])?;
    if !class.bool(pg_class::RELHASTRIGGERS)? {
        let class = class.with(pg_class::RELHASTRIGGERS, Some(true.into()));
        catalog.update(s, pg_class::RELATION_RELATION_ID, class)?;
        increment(s)?;
    }
    if exists {
        delete_records(s, PgTrigger::CATALOG, row.oid, true)?;
    }
    Ok(())
}

/// The relation at the other end of a constraint, or 0.
fn other_relation(s: &mut Session, stmt: &CreateTrigStmt, with: &Firing) -> SqlResult<Oid> {
    if !stmt.isconstraint {
        return Ok(Oid::INVALID);
    }
    if with.other.is_valid() {
        s.txn().lock_table(s, with.other, ACCESS_SHARE, WaitPolicy::Block)?;
        return Ok(with.other);
    }
    let Some(name) = &stmt.constrrel else { return Ok(Oid::INVALID) };
    range_var_relid(s, name, Lookup { lock: ACCESS_SHARE, ..Lookup::default() }, None)
}

fn check_privileges(s: &mut Session, on: &Relation, other: Oid) -> SqlResult<()> {
    let user = s.user;
    let result = class_check(s, on.oid, user, ACL_TRIGGER)?;
    require(result, relation_kind(on.kind), &on.name)?;
    if other.is_valid() {
        let result = class_check(s, other, user, ACL_TRIGGER)?;
        if result != AclResult::Ok {
            let kind = get_rel_relkind(s, other)?;
            let name = get_rel_name(s, other)?.unwrap_or_default();
            require(result, relation_kind(kind), &name)?;
        }
    }
    Ok(())
}

fn function(s: &mut Session, stmt: &CreateTrigStmt, with: &Firing) -> SqlResult<Oid> {
    let mut oid = with.function;
    if !oid.is_valid() {
        oid = lookup_function(s, &stmt.funcname, Some(&[]), false)?;
    }
    let name = name_list_to_string(&stmt.funcname);
    if !with.internal {
        let user = s.user;
        let result = object_check(s, pg_proc::PROCEDURE_RELATION_ID, oid, user, ACL_EXECUTE)?;
        require(result, ObjectType::ObjectFunction, &name)?;
    }
    if s.function(oid)?.result_type != pg_type::TRIGGEROID {
        let message = format!("function {name} must return type trigger");
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message));
    }
    Ok(oid)
}

fn check_replace(
    existing: &PgTrigger,
    stmt: &CreateTrigStmt,
    with: &Firing,
    name: &str,
    relation: &str,
) -> SqlResult<()> {
    let what = if !stmt.replace {
        "already exists"
    } else if (existing.tgisinternal || existing.tgparentid.is_valid()) && !with.in_partition {
        "is an internal or a child trigger"
    } else if existing.tgconstraint.is_valid() {
        "is a constraint trigger"
    } else {
        return Ok(());
    };
    Err(already(name, relation, what))
}

/// The row of `pg_constraint` of a constraint trigger.
fn create_constraint(
    s: &mut Session,
    stmt: &CreateTrigStmt,
    name: &str,
    on: &Relation,
) -> SqlResult<Oid> {
    let oid = s.catalog().new_oid(s, PgConstraint::CATALOG)?;
    let row = PgConstraint {
        oid,
        conname: name.to_owned(),
        connamespace: on.namespace,
        contype: con::CONSTRAINT_TRIGGER,
        condeferrable: stmt.deferrable,
        condeferred: stmt.initdeferred,
        conenforced: true,
        convalidated: true,
        conrelid: on.oid,
        confupdtype: b' ',
        confdeltype: b' ',
        confmatchtype: b' ',
        conislocal: true,
        connoinherit: true,
        ..PgConstraint::default()
    };
    s.catalog().insert(s, PgConstraint::CATALOG, row.row())?;
    let itself = ObjectAddress::new(PgConstraint::CATALOG, oid);
    record(s, itself, address(on.oid), DependencyType::Auto)?;
    Ok(oid)
}

fn internal_name(name: &str, oid: Oid) -> String {
    let whole = format!("{name}_{oid}");
    let mut end = whole.len().min(LONGEST_NAME);
    while !whole.is_char_boundary(end) {
        end -= 1;
    }
    whole[..end].to_owned()
}

fn columns(s: &mut Session, stmt: &CreateTrigStmt, on: &Relation) -> SqlResult<Vec<i16>> {
    let mut found: Vec<i16> = Vec::with_capacity(stmt.columns.len());
    for node in &stmt.columns {
        let name = node.as_string().unwrap_or_default();
        let row = s.lookup(CacheId::Attname, &[on.oid.into(), name.into()])?;
        let number = row.map(|r| r.need(pg_attribute::ATTNUM)?.as_i16()).transpose()?;
        let Some(number) = number.filter(|n| *n > 0) else {
            let relation = &on.name;
            let message = format!("column \"{name}\" of relation \"{relation}\" does not exist");
            return Err(SqlError::new(states::UNDEFINED_COLUMN, message));
        };
        if found.contains(&number) {
            let message = format!("column \"{name}\" specified more than once");
            return Err(SqlError::new(states::DUPLICATE_COLUMN, message));
        }
        found.push(number);
    }
    Ok(found)
}

/// The arguments, each with a zero at its end.
fn arguments(stmt: &CreateTrigStmt) -> SqlResult<Vec<u8>> {
    if stmt.args.len() > i16::MAX as usize {
        let message = format!("triggers cannot have more than {} arguments", i16::MAX);
        return Err(SqlError::new(states::TOO_MANY_ARGUMENTS, message));
    }
    let mut out = Vec::new();
    for arg in &stmt.args {
        out.extend_from_slice(arg.as_string().unwrap_or_default().as_bytes());
        out.push(0);
    }
    Ok(out)
}

/// Notes what the trigger depends on. Gives its address.
fn depend(s: &mut Session, row: &PgTrigger, with: &Firing) -> SqlResult<ObjectAddress> {
    let itself = ObjectAddress::new(PgTrigger::CATALOG, row.oid);
    let function = ObjectAddress::new(pg_proc::PROCEDURE_RELATION_ID, row.tgfoid);
    record(s, itself, function, DependencyType::Normal)?;
    let constraint = ObjectAddress::new(PgConstraint::CATALOG, row.tgconstraint);
    if with.internal && row.tgconstraint.is_valid() {
        // It goes with the constraint, which goes with the table.
        record(s, itself, constraint, DependencyType::Internal)?;
    } else {
        record(s, itself, address(row.tgrelid), DependencyType::Auto)?;
        if row.tgconstrrelid.is_valid() {
            record(s, itself, address(row.tgconstrrelid), DependencyType::Auto)?;
        }
        if row.tgconstraint.is_valid() {
            // The constraint of a trigger goes with it.
            record(s, constraint, itself, DependencyType::Internal)?;
        }
        if with.parent.is_valid() {
            let parent = ObjectAddress::new(PgTrigger::CATALOG, with.parent);
            record(s, itself, parent, DependencyType::PartitionPrimary)?;
            record(s, itself, address(row.tgrelid), DependencyType::PartitionSecondary)?;
        }
    }
    for number in &row.tgattr.0 {
        let column = ObjectAddress::column(row.tgrelid, *number);
        record(s, itself, column, DependencyType::Normal)?;
    }
    Ok(itself)
}

/// The condition of a trigger of a table for one of its partitions.
pub(super) fn map_condition(
    s: &mut Session,
    condition: &mut Node,
    partition: &Relation,
    whole: &Relation,
) -> SqlResult<()> {
    let map = map_by_name(s, &partition.desc, &whole.desc, false)?;
    let row_type = partition.row.oid(pg_class::RELTYPE)?;
    for row in [OLD, NEW] {
        map_variables(condition, row, &map, row_type)?;
    }
    Ok(())
}

fn create_in_partitions(
    s: &mut Session,
    stmt: &CreateTrigStmt,
    text: &str,
    made: &PgTrigger,
    on: &Relation,
    (other, condition): (Oid, Option<&Node>),
) -> SqlResult<()> {
    let stmt = CreateTrigStmt { funcname: Vec::new(), when_clause: None, ..stmt.clone() };
    for partition in partition_desc(s, on.oid, true)?.oids.clone() {
        let table = open_oid(s, partition, SHARE_ROW_EXCLUSIVE)?;
        let mut condition = condition.cloned();
        if let Some(condition) = &mut condition {
            map_condition(s, condition, &table, on)?;
        }
        let own = Firing {
            relation: partition,
            other,
            function: made.tgfoid,
            parent: made.oid,
            condition,
            in_partition: true,
            enabled: made.tgenabled,
            ..Firing::default()
        };
        create(s, &stmt, text, &own)?;
    }
    Ok(())
}
