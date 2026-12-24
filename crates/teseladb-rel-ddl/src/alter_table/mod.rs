//! Translated from commands/tablecmds.c of the reference (see NOTICE): `ALTER TABLE`.
//!
//! A command is looked at first, which says the tables it reaches and in which pass each step goes; then the catalogs
//! change, pass by pass; and at the end the rows of each table are read, or written again, once.

mod add_column;
mod alter_type;
mod column_settings;
mod constraints;
mod defaults;
mod drop_column;
mod drop_constraint;
mod execute;
mod expressions;
mod foreign_keys;
mod generated;
mod identity;
mod indexes;
mod lock_level;
mod names;
mod not_null;
mod options;
mod owner;
mod prepare;
mod rebuild;
mod rewrite;
mod settings;
#[cfg(test)]
mod tests;
mod typed;
mod validate;

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgAttribute};
use teseladb_rel_catalog::lsyscache::get_attribute_by_name;
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::{pg_attribute, pg_class::*};
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::event_trigger::{alter_table_end, alter_table_relation, alter_table_start};
use teseladb_rel_lang::partition::Validation;
use teseladb_rel_lang::tables::require_owner;
use teseladb_rel_nodes::hooks::OutsideBlocks;
use teseladb_rel_nodes::{
    AlterTableCmd, AlterTableStmt, AlterTableType, Node, ObjectType, RangeVar,
};

use crate::rows::{class, forms};
use crate::table::owns_relation;
pub(crate) use add_column::name_is_free;
pub(crate) use column_settings::target as statistics_target;
pub(crate) use expressions::{ready, value_of, var_of};
use foreign_keys::KeyCheck;
pub(crate) use foreign_keys::{clone_keys, detach_keys, queue_clones};
pub(crate) use generated::clear_missing;
pub(crate) use identity::remove_from_part;
use lock_level::lock_level;
pub(crate) use options::generic as generic_options;
pub(crate) use owner::{give_relation, give_type};
use rebuild::Remembered;
pub(crate) use rewrite::each_row;
pub(crate) use typed::{Origin, check_uses, typed_tables};

/// What a command is called when something cannot be done while it runs.
const COMMAND: &str = "ALTER TABLE";

/// Why the rows of a table are written again, as the event triggers are told.
mod reason {
    pub const PERSISTENCE: i32 = 1;
    pub const DEFAULT_VALUE: i32 = 2;
    pub const COLUMN: i32 = 4;
    pub const ACCESS_METHOD: i32 = 8;
}

/// The passes over the catalogs, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Pass {
    Drop,
    AlterType,
    AddColumn,
    SetExpression,
    OldIndex,
    OldConstraint,
    AddConstraint,
    ColumnAttributes,
    AddIndexConstraint,
    AddIndex,
    AddOtherConstraint,
    Other,
}

impl Pass {
    const ALL: [Pass; 12] = [
        Pass::Drop,
        Pass::AlterType,
        Pass::AddColumn,
        Pass::SetExpression,
        Pass::OldIndex,
        Pass::OldConstraint,
        Pass::AddConstraint,
        Pass::ColumnAttributes,
        Pass::AddIndexConstraint,
        Pass::AddIndex,
        Pass::AddOtherConstraint,
        Pass::Other,
    ];
}

/// A condition the rows there are have to meet.
#[derive(Clone, Debug)]
struct Checked {
    name: String,
    condition: Node,
}

/// The value a column gets in every row.
#[derive(Clone, Debug)]
struct NewValue {
    column: i16,
    expr: Node,
    /// Whether it is worked out from the new row, and not from the old one.
    generated: bool,
}

/// What is done to a table: `AlteredTableInfo`.
#[derive(Debug)]
struct Altered {
    table: Oid,
    kind: u8,
    /// Its columns as they were.
    old_columns: Vec<PgAttribute>,
    passes: [Vec<AlterTableCmd>; 12],
    checks: Vec<Checked>,
    values: Vec<NewValue>,
    after: Vec<Node>,
    keys: Vec<KeyCheck>,
    remembered: Remembered,
    verify_not_null: bool,
    /// Why its rows are written again; 0 if they are not.
    rewrite: i32,
    access_method: Option<Oid>,
    tablespace: Option<Oid>,
    persistence: Option<u8>,
}

/// A command in course.
struct Work<'a> {
    tables: Vec<Altered>,
    /// The partitions whose rows have to be looked at.
    partitions: Vec<Validation>,
    mode: i32,
    /// The text of the command, which errors give positions of.
    text: &'a str,
}

impl Work<'_> {
    /// The place of a table in the queue: `ATGetQueueEntry`.
    fn entry(&mut self, s: &mut Session, relation: &Rc<Relation>) -> SqlResult<usize> {
        if let Some(at) = self.tables.iter().position(|t| t.table == relation.oid) {
            return Ok(at);
        }
        let filter = [(pg_attribute::ATTRELID, relation.oid.into())];
        let mut old_columns = forms::<PgAttribute>(s, &filter)?;
        old_columns.retain(|c| c.attnum > 0);
        self.tables.push(Altered {
            table: relation.oid,
            kind: relation.kind,
            old_columns,
            passes: Default::default(),
            checks: Vec::new(),
            values: Vec::new(),
            after: Vec::new(),
            keys: Vec::new(),
            remembered: Remembered::default(),
            verify_not_null: false,
            rewrite: 0,
            access_method: None,
            tablespace: None,
            persistence: None,
        });
        Ok(self.tables.len() - 1)
    }
}

fn wrong_kind(text: impl Into<String>) -> SqlError {
    SqlError::new(states::WRONG_OBJECT_TYPE, text)
}

fn invalid_table(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_TABLE_DEFINITION, text)
}

fn not_now(text: impl Into<String>) -> SqlError {
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text)
}

fn without_only(error: SqlError) -> SqlError {
    error.hint("Do not specify the ONLY keyword.")
}

fn notice(s: &mut Session, text: String) {
    s.notice(SqlError::message(Severity::Notice, states::SUCCESSFUL_COMPLETION, text));
}

fn debug(s: &mut Session, text: String) {
    s.notice(SqlError::message(Severity::Debug(1), states::SUCCESSFUL_COMPLETION, text));
}

fn no_column(name: &str, of: &Relation) -> SqlError {
    let text = format!("column \"{name}\" of relation \"{}\" does not exist", of.name);
    SqlError::new(states::UNDEFINED_COLUMN, text)
}

fn system_column(name: &str) -> SqlError {
    SqlError::unsupported(format!("cannot alter system column \"{name}\""))
}

/// The column with a name, if there is one, of the user or of the system.
pub(crate) fn column_named(s: &mut Session, of: Oid, name: &str) -> SqlResult<Option<PgAttribute>> {
    get_attribute_by_name(s, of, name)?.map(|row| PgAttribute::of(&row)).transpose()
}

/// The column of the user with a name.
fn user_column(s: &mut Session, of: &Relation, name: &str) -> SqlResult<PgAttribute> {
    let found = column_named(s, of.oid, name)?.ok_or_else(|| no_column(name, of))?;
    if found.attnum <= 0 {
        return Err(system_column(name));
    }
    Ok(found)
}

/// The name a step has to have.
fn named(command: &AlterTableCmd) -> SqlResult<&str> {
    command.name.as_deref().ok_or_else(|| malformed(command.subtype))
}

fn malformed(kind: AlterTableType) -> SqlError {
    SqlError::internal(format!("a step of ALTER TABLE lacks something: {kind:?}"))
}

/// A child, or another relation, the command goes on with: nothing else of the session can be using it.
fn open_free(s: &mut Session, relation: Oid) -> SqlResult<Rc<Relation>> {
    let relation = s.relation(relation)?;
    check_free(s, &relation)?;
    Ok(relation)
}

/// `CheckAlterTableIsSafe`.
fn check_free(s: &mut Session, relation: &Relation) -> SqlResult<()> {
    if teseladb_rel_lang::tables::is_other_temp(s, relation)? {
        return Err(SqlError::unsupported("cannot alter temporary tables of other sessions"));
    }
    check_not_in_use(s, relation.oid, &relation.name, COMMAND)
}

/// Fails if a step is not for a relation of this kind or the user cannot do it: `ATSimplePermissions`.
fn permit(
    s: &mut Session,
    step: AlterTableType,
    relation: &Relation,
    kinds: &[u8],
) -> SqlResult<()> {
    match names::action(step) {
        Some(action) => teseladb_rel_lang::tables::permit(s, action, relation, kinds),
        None if kinds.contains(&relation.kind) => {
            require_owner(s, relation)?;
            teseladb_rel_lang::tables::refuse_catalog(s, relation)
        }
        None => {
            let text = format!("invalid ALTER action attempted on relation \"{}\"", relation.name);
            Err(SqlError::internal(text))
        }
    }
}

/// What a command that names a relation expects of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Intent {
    /// `ALTER`.
    Alter,
    /// `RENAME`.
    Rename,
    /// `SET SCHEMA`.
    Move,
}

/// Looks at a relation before it is locked: `RangeVarCallbackForAlterRelation`.
pub(crate) fn can_alter(
    s: &mut Session,
    var: &RangeVar,
    relation: Oid,
    wanted: ObjectType,
    intent: Intent,
) -> SqlResult<()> {
    if !relation.is_valid() {
        return Ok(());
    }
    owns_relation(s, var, relation)?;
    let form = class(s, relation)?;
    if intent == Intent::Rename {
        crate::schema::can_create_in(s, form.relnamespace)?;
    }
    let (name, kind) = (var.relname.as_deref().unwrap_or_default(), form.relkind);
    let index = kind == RELKIND_INDEX || kind == RELKIND_PARTITIONED_INDEX;
    let what = match wanted {
        ObjectType::ObjectSequence if kind != RELKIND_SEQUENCE => "a sequence",
        ObjectType::ObjectView if kind != RELKIND_VIEW => "a view",
        ObjectType::ObjectMatview if kind != RELKIND_MATVIEW => "a materialized view",
        ObjectType::ObjectForeignTable if kind != RELKIND_FOREIGN_TABLE => "a foreign table",
        ObjectType::ObjectType if kind != RELKIND_COMPOSITE_TYPE => "a composite type",
        ObjectType::ObjectIndex if !index && intent != Intent::Rename => "an index",
        _ => "",
    };
    if !what.is_empty() {
        return Err(wrong_kind(format!("\"{name}\" is not {what}")));
    }
    const USE_TYPE: &str = "Use ALTER TYPE instead.";
    const MOVE_TABLE: &str = "Change the schema of the table instead.";
    if wanted != ObjectType::ObjectType && kind == RELKIND_COMPOSITE_TYPE {
        return Err(wrong_kind(format!("\"{name}\" is a composite type")).hint(USE_TYPE));
    }
    if intent != Intent::Move {
        return Ok(());
    }
    let (what, hint) = match kind {
        RELKIND_INDEX | RELKIND_PARTITIONED_INDEX => ("index", MOVE_TABLE),
        RELKIND_COMPOSITE_TYPE => ("composite type", USE_TYPE),
        RELKIND_TOASTVALUE => ("TOAST table", MOVE_TABLE),
        _ => return Ok(()),
    };
    Err(wrong_kind(format!("cannot change schema of {what} \"{name}\"")).hint(hint))
}

/// The steps of a command, which holds nothing else.
fn steps(stmt: &AlterTableStmt) -> SqlResult<Vec<AlterTableCmd>> {
    let mut out = Vec::with_capacity(stmt.cmds.len());
    for node in &stmt.cmds {
        let Node::AlterTableCmd(step) = node else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", node.tag())));
        };
        out.push((**step).clone());
    }
    Ok(out)
}

/// `ALTER TABLE`, and what other commands that change a relation are.
pub fn alter_table(s: &mut Session, stmt: &AlterTableStmt, text: &str, top: bool) -> SqlResult<()> {
    let steps = steps(stmt)?;
    for step in &steps {
        if let (AlterTableType::AtDetachPartition, Some(Node::PartitionCmd(detach))) =
            (step.subtype, &step.def)
            && detach.concurrent
        {
            let prevent = s.slot::<OutsideBlocks>().0;
            prevent(s, top, "ALTER TABLE ... DETACH CONCURRENTLY")?;
        }
    }
    let mode = lock_level(&steps)?;
    let var = stmt.relation.as_deref();
    let var = var.ok_or_else(|| SqlError::internal("a command to alter has no relation"))?;
    let how = Lookup { lock: mode, missing_ok: stmt.missing_ok, ..Lookup::default() };
    let wanted = stmt.objtype;
    let mut check = |s: &mut Session, var: &RangeVar, oid: Oid, _: Oid| {
        can_alter(s, var, oid, wanted, Intent::Alter)
    };
    let table = range_var_relid(s, var, how, Some(&mut check))?;
    if !table.is_valid() {
        let name = var.relname.as_deref().unwrap_or_default();
        notice(s, format!("relation \"{name}\" does not exist, skipping"));
        return Ok(());
    }
    let table = open_free(s, table)?;
    let work = Work { tables: Vec::new(), partitions: Vec::new(), mode, text };
    alter_table_start(s, &Node::from(stmt.clone()));
    alter_table_relation(s, table.oid);
    control(s, work, table, &steps, var.inh, Some(stmt))?;
    alter_table_end(s);
    Ok(())
}

/// `ATController`.
fn control(
    s: &mut Session,
    mut work: Work<'_>,
    table: Rc<Relation>,
    steps: &[AlterTableCmd],
    recurse: bool,
    stmt: Option<&AlterTableStmt>,
) -> SqlResult<()> {
    for step in steps {
        prepare::prepare(s, &mut work, &table, step, recurse, false)?;
    }
    execute::change_catalogs(s, &mut work)?;
    rewrite::finish(s, work, stmt)
}

/// Fails with what a relation of this kind cannot do.
fn unsupported_kind(text: String, kind: u8) -> SqlError {
    wrong_kind(text).detail(relkind_not_supported(kind))
}
