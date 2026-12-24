//! Checks all the rows of a table at once: those that have to have their key when a foreign key is made, and those that are
//! left without one when a partition goes. Translated from `RI_Initial_Check` and `RI_PartitionRemove_Check` of
//! utils/adt/ri_triggers.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::acl::{has_bypassrls_privilege, owner_check};
use teseladb_rel_catalog::forms::{Form, PgClass, PgConstraint};
use teseladb_rel_catalog::lock::SHARE;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_class, pg_constraint, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::{CheckMoment, CheckRun, SpiResult};
use teseladb_rel_core::trigger::Trigger;
use teseladb_rel_core::{Datum, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::ACL_SELECT;
use teseladb_rel_nodes::hooks::Settings;

use super::info::{Info, info_of};
use super::query::{What, collate, column, only, table_name};
use super::run::{Tables, can_see, described, written_key};
use super::{Nulls, can_read, mixed, nulls, of_constraint};
use crate::links::Links;
use crate::operator_text::operator_clause;
use crate::tables::open_oid;

/// The columns of the key of the referencing table, that two rows have the same key, and that the key of the first one is not
/// null.
fn parts(s: &mut Session, info: &Info, tables: Tables<'_>) -> SqlResult<[String; 3]> {
    let (mut names, mut equal, mut whole) = (Vec::new(), Vec::new(), Vec::new());
    for (at, number) in info.fk_columns.iter().enumerate() {
        let (fk, fk_type, fk_collation) = column(tables.fk, *number)?;
        let (pk, pk_type, pk_collation) = column(tables.pk, info.pk_columns[at])?;
        let (fk, pk) = (format!("fk.{fk}"), format!("pk.{pk}"));
        let operator = info.pf_operators[at];
        let mut clause = operator_clause(s, (&pk, pk_type), operator, (&fk, fk_type))?;
        if pk_collation != fk_collation {
            clause += &collate(s, pk_collation)?;
        }
        equal.push(clause);
        whole.push(format!("{fk} IS NOT NULL"));
        names.push(fk);
    }
    let and = if info.full { " OR " } else { " AND " };
    Ok([names.join(", "), equal.join(" AND "), whole.join(and)])
}

/// Runs a query over all the rows, at what is committed now, with the memory of a maintenance command.
fn run(s: &mut Session, text: &str) -> SqlResult<SpiResult> {
    let settings = *s.slot::<Settings>();
    let memory = s.guc.get("maintenance_work_mem").unwrap_or("64MB").to_owned();
    let variables = [format!("work_mem={memory}"), "hash_mem_multiplier=1".to_owned()];
    let variables = variables.iter().map(|v| Some(Datum::text(v))).collect();
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("a text has no layout"))?;
    let variables = Array::vector(pg_type::TEXTOID, variables).to_datum(layout)?;
    let level = (settings.enter)(s, &variables)?;
    let spi = s.spi();
    let plan = spi.prepare(s, text, &[])?;
    let how = CheckRun { moment: CheckMoment::Latest, read_only: true, limit: 1 };
    let found = spi.execute_check(s, &plan, &[], how)?;
    (settings.leave)(s, level)?;
    Ok(found)
}

/// Whether the user would see only the rows that the policies of a table let through.
fn is_hidden(s: &mut Session, table: &Relation) -> SqlResult<bool> {
    let user = s.user;
    Ok(table.row.bool(pg_class::RELROWSECURITY)?
        && !owner_check(s, PgClass::CATALOG, table.oid, user)?)
}

/// Looks for the keys of all the rows of a table with one query, when a foreign key is made or validated. `false` when the
/// user cannot read both tables: then the trigger has to run for each row.
pub fn initial_check(
    s: &mut Session,
    trigger: &Trigger,
    fk: &Rc<Relation>,
    pk: &Rc<Relation>,
) -> SqlResult<bool> {
    let info = info_of(s, trigger, fk, false)?;
    if !can_read(s, pk.oid, &info.pk_columns, ACL_SELECT)?
        || !can_read(s, fk.oid, &info.fk_columns, ACL_SELECT)?
    {
        return Ok(false);
    }
    let user = s.user;
    if !has_bypassrls_privilege(s, user)? && (is_hidden(s, pk)? || is_hidden(s, fk)?) {
        return Ok(false);
    }
    let tables = Tables { fk, pk };
    let [names, equal, whole] = parts(s, &info, tables)?;
    let first = column(pk, info.pk_columns[0])?.0;
    let text = format!(
        "SELECT {names} FROM {} fk LEFT OUTER JOIN {} pk ON ( {equal}) WHERE pk.{first} IS NULL AND ({whole})",
        only(s, fk)?,
        only(s, pk)?
    );
    let found = run(s, &text)?;
    let Some(row) = found.rows.first() else { return Ok(true) };
    // The columns of the query are those of the key.
    let columns: Vec<i16> = (1..).take(info.fk_columns.len()).collect();
    if info.full && nulls(row, &columns) != Nulls::None {
        return Err(mixed(s, fk, &info)?);
    }
    let key = if can_see(s, fk.oid, &columns)? {
        format!(" {}", written_key(s, &found.desc, &columns, row)?)
    } else {
        String::new()
    };
    Err(described(s, &info, tables, What::Look, &key)?)
}

/// A partition that is about to stop being one of a table that others reference.
pub(crate) struct LeavingPartition {
    table: Rc<Relation>,
    /// The copies for the partition of the foreign keys to its table, each with the table that references.
    keys: Vec<PgConstraint>,
    /// What its rows meet, over the alias `pk`.
    condition: String,
}

impl LeavingPartition {
    /// `GetParentedForeignKeyRefs`
    pub fn new(s: &mut Session, table: &Rc<Relation>) -> SqlResult<LeavingPartition> {
        let wanted = [
            (pg_constraint::CONFRELID, table.oid.into()),
            (pg_constraint::CONTYPE, Datum::Char(pg_constraint::CONSTRAINT_FOREIGN)),
        ];
        let rows = s.catalog().scan(s, PgConstraint::CATALOG, &wanted)?;
        let all = rows.iter().map(|r| PgConstraint::of(r)).collect::<SqlResult<Vec<_>>>()?;
        let keys: Vec<_> = all.into_iter().filter(|k| k.conparentid.is_valid()).collect();
        let condition = if keys.is_empty() {
            String::new()
        } else {
            (s.slot::<Links>().partition_text)(s, table.oid, "pk")?
        };
        Ok(LeavingPartition { table: table.clone(), keys, condition })
    }

    /// Fails if some row references one of the partition: `ATDetachCheckNoForeignKeyRefs`.
    pub fn check(&self, s: &mut Session) -> SqlResult<()> {
        for key in &self.keys {
            let fk = open_oid(s, key.conrelid, SHARE)?;
            let trigger = Trigger {
                name: key.conname.clone(),
                enabled: b'O',
                internal: true,
                constraint_relation: self.table.oid,
                constraint_index: key.conindid,
                constraint: key.oid,
                ..Trigger::default()
            };
            check_removed(s, &trigger, &fk, &self.table, &self.condition)?;
        }
        Ok(())
    }
}

fn check_removed(
    s: &mut Session,
    trigger: &Trigger,
    fk: &Rc<Relation>,
    pk: &Rc<Relation>,
    condition: &str,
) -> SqlResult<()> {
    let info = info_of(s, trigger, fk, false)?;
    let tables = Tables { fk, pk };
    let [names, equal, whole] = parts(s, &info, tables)?;
    let and = if condition.is_empty() { "" } else { " AND " };
    let text = format!(
        "SELECT {names} FROM {} fk JOIN {} pk ON ( {equal}) WHERE {condition}{and}({whole})",
        only(s, fk)?,
        table_name(s, pk)?
    );
    let found = run(s, &text)?;
    let Some(row) = found.rows.first() else { return Ok(()) };
    let columns: Vec<i16> = (1..).take(info.fk_columns.len()).collect();
    let key = written_key(s, &found.desc, &columns, row)?;
    let message = format!(
        "removing partition \"{}\" violates foreign key constraint \"{}\"",
        pk.name, info.name
    );
    let detail = format!("Key {key} is still referenced from table \"{}\".", fk.name);
    let error = SqlError::new(states::FOREIGN_KEY_VIOLATION, message).detail(detail);
    Err(of_constraint(s, error, fk, &info.name)?)
}
