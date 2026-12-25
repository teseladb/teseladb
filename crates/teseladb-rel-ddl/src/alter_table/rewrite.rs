//! Translated from `ATRewriteTables` and `ATRewriteTable` of commands/tablecmds.c of the reference (see NOTICE): the rows of
//! each table are read once, or written again.
//!
//! The rows are written again in the same relation, which gets a new space. The old ones are read through a passing row of
//! `pg_class` with the columns there were and the old space, which nobody else can see.

use std::rc::Rc;

use teseladb_rel_catalog::dependency::owned_sequences;
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgIndex};
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_catalog::{increment, is_system_class};
use teseladb_rel_core::ids::pg_attribute::{self, ATTRIBUTE_GENERATED_VIRTUAL};
use teseladb_rel_core::ids::pg_class::{self, RELKIND_RELATION, RELKIND_SEQUENCE};
use teseladb_rel_core::services::{Direction, ScanSpec, WriteOutcome};
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::event_trigger;
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{AlterTableStmt, Node};

use super::expressions::{column_default, expand, ready, value_of};
use super::settings::{note_method, set_tablespace};
use super::typed::{Origin, check_uses};
use super::{Altered, Work, debug, foreign_keys, reason};
use crate::index::build;
use crate::reloptions;
use crate::rows::{add, class, erase, forms, new_oid, save};
use crate::table::has_storage;
use crate::utility::run_inner;

/// Reads or writes the rows of the tables of the queue, and ends the command.
pub(super) fn finish(
    s: &mut Session,
    work: Work<'_>,
    stmt: Option<&AlterTableStmt>,
) -> SqlResult<()> {
    for table in work.tables.iter().filter(|t| has_storage(t.kind)) {
        let values = reason::DEFAULT_VALUE | reason::COLUMN;
        if !table.values.is_empty() || table.rewrite & values != 0 && table.kind != RELKIND_SEQUENCE
        {
            let relation = s.relation(table.table)?;
            let row_type = relation.row.oid(pg_class::RELTYPE)?;
            check_uses(s, row_type, Origin::Relation(&relation))?;
        }
        if table.kind == RELKIND_SEQUENCE {
            if let Some(persistence) = table.persistence {
                set_persistence(s, table.table, persistence)?;
            }
        } else if table.rewrite != 0 {
            write_again(s, table, stmt)?;
        } else {
            if !table.checks.is_empty() || table.verify_not_null {
                verify(s, table)?;
            }
            if let Some(to) = table.tablespace {
                set_tablespace(s, table.table, to)?;
            }
        }
        if let Some(persistence) = table.persistence {
            for sequence in owned_sequences(s, table.table, None, None)? {
                set_persistence(s, sequence, persistence)?;
            }
        }
    }
    for check in &work.partitions {
        check.check(s)?;
    }
    foreign_keys::check_rows(s, &work)?;
    for step in work.tables.iter().flat_map(|t| &t.after) {
        run_inner(s, step.clone(), work.text)?;
    }
    Ok(())
}

/// Notes how a relation lasts, with its indexes. A sequence keeps its numbers.
fn set_persistence(s: &mut Session, relation: Oid, persistence: u8) -> SqlResult<()> {
    let indexes = s.relation(relation)?.indexes.clone();
    for oid in std::iter::once(relation).chain(indexes) {
        let form = PgClass { relpersistence: persistence, ..class(s, oid)? };
        save(s, &form)?;
    }
    increment(s)
}

/// What the rows of a table have to meet.
struct Rules {
    relation: Rc<Relation>,
    schema: Option<String>,
    /// The columns that take no nulls, with their expression if they are worked out when they are read.
    not_null: Vec<(i16, Option<Node>)>,
    checks: Vec<(String, Node)>,
}

impl Rules {
    fn of(s: &mut Session, table: &Altered, all: bool) -> SqlResult<Rules> {
        let relation = s.relation(table.table)?;
        let mut checks = Vec::with_capacity(table.checks.len());
        for check in &table.checks {
            let condition = expand(s, &relation, check.condition.clone())?;
            checks.push((check.name.clone(), ready(s, condition, relation.oid)?));
        }
        let mut not_null = Vec::new();
        if all || table.verify_not_null {
            let filter = [(pg_attribute::ATTRELID, relation.oid.into())];
            for column in forms::<PgAttribute>(s, &filter)? {
                if column.attnum <= 0 || column.attisdropped || !column.attnotnull {
                    continue;
                }
                let valid = crate::table::not_null_of(s, relation.oid, column.attnum)?;
                if valid.is_some_and(|c| !c.convalidated) {
                    continue;
                }
                let expr = if column.attgenerated == ATTRIBUTE_GENERATED_VIRTUAL {
                    let expr = column_default(s, relation.oid, column.attnum)?;
                    let expr = expr.ok_or_else(|| {
                        SqlError::internal("a generated column has no expression")
                    })?;
                    let expr = expand(s, &relation, expr)?;
                    Some(ready(s, expr, relation.oid)?)
                } else {
                    None
                };
                not_null.push((column.attnum, expr));
            }
        }
        let schema = get_namespace_name(s, relation.namespace)?;
        Ok(Rules { relation, schema, not_null, checks })
    }

    fn told(&self, error: SqlError) -> SqlError {
        let error = error.table(&*self.relation.name);
        match &self.schema {
            Some(schema) => error.schema(&**schema),
            None => error,
        }
    }

    fn check(&self, s: &mut Session, row: &Row) -> SqlResult<()> {
        let of = &self.relation.name;
        for (number, expr) in &self.not_null {
            let null = match expr {
                Some(expr) => value_of(s, expr, row)?.is_none(),
                None => row.get(*number).is_none(),
            };
            if null {
                let name = &self.relation.desc.attributes[*number as usize - 1].name;
                let text = format!("column \"{name}\" of relation \"{of}\" contains null values");
                let error = SqlError::new(states::NOT_NULL_VIOLATION, text);
                return Err(self.told(error).column(&**name));
            }
        }
        for (name, condition) in &self.checks {
            // A null is met.
            if let Some(met) = value_of(s, condition, row)?
                && !met.as_bool()?
            {
                let text = format!(
                    "check constraint \"{name}\" of relation \"{of}\" is violated by some row"
                );
                let error = SqlError::new(states::CHECK_VIOLATION, text);
                return Err(self.told(error).constraint(&**name));
            }
        }
        Ok(())
    }
}

/// Gives each row of a relation to a piece of work, as they are now for a new statement.
pub(crate) fn each_row(
    s: &mut Session,
    from: &Rc<Relation>,
    mut each: impl FnMut(&mut Session, Row) -> SqlResult<()>,
) -> SqlResult<()> {
    let snapshot = s.txn().statement_snapshot(s)?;
    s.txn().push_snapshot(s, snapshot);
    let mut walk = |s: &mut Session| {
        let mut scan = s.store().scan(s, from, ScanSpec::default())?;
        while let Some(stored) = scan.next(s, Direction::Forward)? {
            each(s, stored.row)?;
            s.check()?;
        }
        Ok(())
    };
    let result = walk(s);
    s.txn().pop_snapshot(s);
    result
}

fn verify(s: &mut Session, table: &Altered) -> SqlResult<()> {
    let rules = Rules::of(s, table, false)?;
    if rules.not_null.is_empty() && rules.checks.is_empty() {
        return Ok(());
    }
    debug(s, format!("verifying table \"{}\"", rules.relation.name));
    each_row(s, &rules.relation, |s, row| rules.check(s, &row))
}

fn check_can_write(s: &mut Session, form: &PgClass) -> SqlResult<()> {
    let name = &form.relname;
    if is_system_class(form) {
        return Err(SqlError::unsupported(format!("cannot rewrite system relation \"{name}\"")));
    }
    let options = form.reloptions.as_deref().unwrap_or_default();
    if reloptions::is_on(options, "user_catalog_table") {
        let text = format!("cannot rewrite table \"{name}\" used as a catalog table");
        return Err(SqlError::unsupported(text));
    }
    let relation = s.relation(form.oid)?;
    if teseladb_rel_lang::tables::is_other_temp(s, &relation)? {
        return Err(SqlError::unsupported("cannot rewrite temporary tables of other sessions"));
    }
    Ok(())
}

/// The passing relation the old rows are read through.
fn old_rows(s: &mut Session, table: &Altered, now: &PgClass) -> SqlResult<Oid> {
    let oid = new_oid::<PgClass>(s)?;
    let form = PgClass {
        oid,
        relname: format!("pg_temp_{}", now.oid),
        relnamespace: now.relnamespace,
        relowner: now.relowner,
        relam: now.relam,
        relfilenode: now.relfilenode,
        relkind: RELKIND_RELATION,
        relpersistence: now.relpersistence,
        relnatts: table.old_columns.len() as i16,
        relreplident: pg_class::REPLICA_IDENTITY_NOTHING,
        relispopulated: true,
        reltuples: -1.0,
        relrewrite: now.oid,
        relfrozenxid: now.relfrozenxid,
        relminmxid: now.relminmxid,
        ..PgClass::default()
    };
    add(s, &form)?;
    for column in &table.old_columns {
        // Its values are read as they are: nothing is asked of them here.
        let column =
            PgAttribute { attrelid: oid, attnotnull: false, atthasdef: false, ..column.clone() };
        add(s, &column)?;
    }
    increment(s)?;
    Ok(oid)
}

fn write_again(s: &mut Session, table: &Altered, stmt: Option<&AlterTableStmt>) -> SqlResult<()> {
    let mut form = class(s, table.table)?;
    check_can_write(s, &form)?;
    if let Some(stmt) = stmt {
        let command = Node::from(stmt.clone());
        event_trigger::rewrite(s, &command, table.table, table.rewrite)?;
        form = class(s, table.table)?;
    }
    let old = old_rows(s, table, &form)?;
    let relation = s.relation(table.table)?;
    s.store().truncate(s, &relation)?;
    increment(s)?;
    if let Some(persistence) = table.persistence {
        set_persistence(s, table.table, persistence)?;
    }
    if let Some(method) = table.access_method {
        let mut form = class(s, table.table)?;
        let before = std::mem::replace(&mut form.relam, method);
        save(s, &form)?;
        note_method(s, table.table, before, method)?;
        increment(s)?;
    }
    if let Some(to) = table.tablespace {
        set_tablespace(s, table.table, to)?;
    }
    fill(s, table, old)?;
    for (catalog, column) in
        [(PgAttribute::CATALOG, pg_attribute::ATTRELID), (PgClass::CATALOG, pg_class::OID)]
    {
        erase(s, catalog, &[(column, old.into())])?;
    }
    super::generated::clear_missing(s, table.table)
}

/// Writes the old rows of a table in its new space, with their new values.
fn fill(s: &mut Session, table: &Altered, old: Oid) -> SqlResult<()> {
    let rules = Rules::of(s, table, true)?;
    let relation = s.relation(table.table)?;
    debug(s, format!("rewriting table \"{}\"", relation.name));
    let (mut at_once, mut later) = (Vec::new(), Vec::new());
    for index in &relation.indexes {
        let of = s.relation(*index)?;
        let Some(info) = &of.index else { continue };
        let row = PgIndex::of(&info.row)?;
        if info.primary {
            // The rows are kept in its order, which has to be known before the first one.
            s.store().build_index(s, &relation, &of)?;
        }
        if row.indisexclusion || row.indisunique && !row.indimmediate {
            later.push(*index);
        } else if row.indisunique {
            at_once.push(*index);
        }
    }
    let columns = relation.desc.attributes.iter().zip(1i16..);
    let dropped: Vec<i16> = columns.filter_map(|(c, number)| c.dropped.then_some(number)).collect();
    let from = s.relation(old)?;
    let count = relation.desc.attributes.len();
    each_row(s, &from, |s, old| {
        let mut row = Row(old.0.clone());
        row.0.resize(count, None);
        for number in &dropped {
            row.0[*number as usize - 1] = None;
        }
        for new in table.values.iter().filter(|v| !v.generated) {
            row.0[new.column as usize - 1] = value_of(s, &new.expr, &old)?;
        }
        let written = row.clone();
        for new in table.values.iter().filter(|v| v.generated) {
            row.0[new.column as usize - 1] = value_of(s, &new.expr, &written)?;
        }
        rules.check(s, &row)?;
        match s.store().insert(s, &relation, &row, Some(&at_once))? {
            WriteOutcome::Done(_) => Ok(()),
            WriteOutcome::Duplicate { index, .. } => Err(duplicated(s, &rules, index, &row)?),
            other => {
                let text = format!("a row that is written again was not taken: {other:?}");
                Err(SqlError::internal(text))
            }
        }
    })?;
    let form = class(s, table.table)?;
    increment(s)?;
    for index in later {
        build(s, &form, index)?;
    }
    Ok(())
}

fn text_of(s: &mut Session, type_oid: Oid, value: Option<Datum>) -> SqlResult<String> {
    let Some(value) = value else { return Ok("null".to_owned()) };
    let output = s.type_info(type_oid)?.io[1];
    let text = s.call(output, Oid::INVALID, &[Some(value)])?;
    text.map_or(Ok(String::new()), |t| t.as_str().map(str::to_owned))
}

/// The error of two rows with the same key in an index that is made with them.
fn duplicated(s: &mut Session, rules: &Rules, index: Oid, row: &Row) -> SqlResult<SqlError> {
    let of = s.relation(index)?;
    let text = format!("could not create unique index \"{}\"", of.name);
    let error = rules.told(SqlError::new(states::UNIQUE_VIOLATION, text)).constraint(&*of.name);
    let Some(info) = &of.index else { return Ok(error) };
    let mut expressions = teseladb_rel_catalog::relcache::index_expressions(info)?.into_iter();
    let (mut names, mut values) = (Vec::new(), Vec::new());
    for (i, number) in info.columns.iter().enumerate().take(info.key_columns) {
        let (name, value) = if *number > 0 {
            let column = &rules.relation.desc.attributes[*number as usize - 1];
            (column.name.to_string(), row.get(*number).cloned())
        } else {
            let expr = expressions
                .next()
                .ok_or_else(|| SqlError::internal("too few entries in indexprs list"))?;
            let deparse = s.slot::<Pipeline>().deparse;
            (deparse(s, &expr, rules.relation.oid, false)?, value_of(s, &expr, row)?)
        };
        names.push(name);
        values.push(text_of(s, of.desc.attributes[i].type_oid, value)?);
    }
    let key = format!("({})=({})", names.join(", "), values.join(", "));
    Ok(error.detail(format!("Key {key} is duplicated.")))
}
