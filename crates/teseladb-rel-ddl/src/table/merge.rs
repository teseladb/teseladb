//! Translated from `MergeAttributes` and what it calls of commands/tablecmds.c of the reference (see NOTICE): the columns and
//! the constraints a new table takes from those it is made from.

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check, relation_kind};
use teseladb_rel_catalog::forms::{Form, PgAttrdef, PgAttribute, PgClass};
use teseladb_rel_catalog::namespace::is_other_temp_namespace;
use teseladb_rel_core::ids::pg_attribute::ATTRELID;
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::ids::{pg_attrdef, pg_constraint};
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::map_variables;
use teseladb_rel_nodes::{ColumnDef, Node};

use super::columns::{compression_name, known_type, name_of};
use super::constraint_change::too_many_parents;
use super::merge_column::{check_generation, invalid_column, join_inherited, join_own};
use super::{Rule, RuleKind, not_nulls, relation_constraints};
use crate::rows::{class, forms, stored};

/// The most columns a table has.
pub(crate) const MAX_COLUMNS: usize = 1600;

/// What a new table is made from.
#[derive(Clone, Copy, Debug)]
pub struct Parents<'a> {
    /// The tables, in their order.
    pub tables: &'a [Oid],
    /// The persistence of the new one.
    pub persistence: u8,
    /// Whether it is a partition of the only one.
    pub is_partition: bool,
}

/// What a new table has once it is known where it comes from.
#[derive(Clone, Debug, Default)]
pub struct Merged {
    /// Its columns.
    pub columns: Vec<ColumnDef>,
    /// The constraints `CHECK` of its parents.
    pub checks: Vec<Rule>,
    /// Their constraints `NOT NULL`, with the numbers the columns have in it.
    pub not_nulls: Vec<Rule>,
}

pub(crate) fn check_count(columns: usize) -> SqlResult<()> {
    if columns > MAX_COLUMNS {
        let text = format!("tables can have at most {MAX_COLUMNS} columns");
        return Err(SqlError::new(states::TOO_MANY_COLUMNS, text));
    }
    Ok(())
}

fn missing(name: &str) -> SqlError {
    SqlError::new(states::UNDEFINED_COLUMN, format!("column \"{name}\" does not exist"))
}

/// Looks for columns that come twice. Those of a typed table can: once from the type and once with their options.
fn without_repeated(columns: Vec<ColumnDef>, is_partition: bool) -> SqlResult<Vec<ColumnDef>> {
    let mut out: Vec<ColumnDef> = Vec::with_capacity(columns.len());
    for column in columns {
        let Some(known) = out.iter_mut().find(|c| c.colname == column.colname) else {
            out.push(column);
            continue;
        };
        if !known.is_from_type {
            let text = format!("column \"{}\" specified more than once", name_of(&column));
            return Err(SqlError::new(states::DUPLICATE_COLUMN, text));
        }
        known.is_not_null = column.is_not_null;
        known.raw_default = column.raw_default;
        known.cooked_default = column.cooked_default;
        known.constraints = column.constraints;
        known.is_from_type = false;
    }
    // One with options and no type is of a typed table or of a partition, and has to be in it.
    match out.iter().find(|c| !is_partition && c.type_name.is_none()) {
        Some(column) => Err(missing(name_of(column))),
        None => Ok(out),
    }
}

/// Joins the columns of a command with those of the tables it names.
pub fn merge_columns(
    s: &mut Session,
    columns: Vec<ColumnDef>,
    parents: Parents<'_>,
) -> SqlResult<Merged> {
    check_count(columns.len())?;
    let own = without_repeated(columns, parents.is_partition)?;
    let mut state = State::default();
    for parent in parents.tables {
        state.add_parent(s, *parent, parents)?;
    }
    if parents.is_partition {
        state.add_options(&own)?;
    } else if state.columns.is_empty() {
        state.columns = own;
    } else {
        for (column, number) in own.into_iter().zip(1usize..) {
            state.add_own(s, column, number)?;
        }
        check_count(state.columns.len())?;
    }
    state.check_defaults()?;
    let State { columns, checks, not_nulls, .. } = state;
    Ok(Merged { columns, checks, not_nulls })
}

#[derive(Default)]
struct State {
    columns: Vec<ColumnDef>,
    checks: Vec<Rule>,
    not_nulls: Vec<Rule>,
    /// The columns whose parents have different defaults, and which have none of their own yet.
    unclear: Vec<String>,
}

fn check_parent(s: &mut Session, form: &PgClass, new: Parents<'_>) -> SqlResult<()> {
    let name = &form.relname;
    let wrong = |text: String| Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    let partition = new.is_partition;
    if partition {
        check_not_in_use(s, form.oid, name, "CREATE TABLE .. PARTITION OF")?;
    }
    if form.relkind == RELKIND_PARTITIONED_TABLE && !partition {
        return wrong(format!("cannot inherit from partitioned table \"{name}\""));
    }
    if form.relispartition && !partition {
        return wrong(format!("cannot inherit from partition \"{name}\""));
    }
    let tables = [RELKIND_RELATION, RELKIND_FOREIGN_TABLE, RELKIND_PARTITIONED_TABLE];
    if !tables.contains(&form.relkind) {
        return wrong(format!("inherited relation \"{name}\" is not a table or foreign table"));
    }
    let temp = form.relpersistence == RELPERSISTENCE_TEMP;
    let new_temp = new.persistence == RELPERSISTENCE_TEMP;
    if partition && !temp && new_temp {
        return wrong(format!(
            "cannot create a temporary relation as partition of permanent relation \"{name}\""
        ));
    }
    if temp && !new_temp {
        return wrong(if partition {
            format!(
                "cannot create a permanent relation as partition of temporary relation \"{name}\""
            )
        } else {
            format!("cannot inherit from temporary relation \"{name}\"")
        });
    }
    if temp && is_other_temp_namespace(s, form.relnamespace)? {
        let what = if partition { "create as partition of" } else { "inherit from" };
        return wrong(format!("cannot {what} temporary relation of another session"));
    }
    let user = s.user;
    if !owner_check(s, PgClass::CATALOG, form.oid, user)? {
        return Err(denied(AclResult::NotOwner, relation_kind(form.relkind), name));
    }
    Ok(())
}

fn whole_row(what: String, table: &str) -> SqlError {
    SqlError::unsupported("cannot convert whole-row table reference")
        .detail(format!("{what} contains a whole-row reference to table \"{table}\"."))
}

/// What a column of a parent says to a table made from it.
fn definition(column: &PgAttribute, is_partition: bool) -> ColumnDef {
    ColumnDef {
        colname: Some(column.attname.clone()),
        type_name: Some(Box::new(known_type(column.atttypid, column.atttypmod))),
        inhcount: 1,
        storage: column.attstorage,
        generated: column.attgenerated,
        compression: compression_name(column.attcompression).map(str::to_owned),
        identity: if is_partition { column.attidentity } else { 0 },
        coll_oid: column.attcollation,
        location: -1,
        ..ColumnDef::default()
    }
}

impl State {
    fn position(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.colname.as_deref() == Some(name))
    }

    fn add_parent(&mut self, s: &mut Session, parent: Oid, new: Parents<'_>) -> SqlResult<()> {
        let form = class(s, parent)?;
        check_parent(s, &form, new)?;
        let mut attributes = forms::<PgAttribute>(s, &[(ATTRELID, parent.into())])?;
        attributes.retain(|a| a.attnum > 0);
        attributes.sort_by_key(|a| a.attnum);
        let not_null = not_nulls(s, parent, false)?;
        // The numbers its columns have in the new table, by the ones they have in this.
        let mut map = vec![0i16; attributes.len()];
        for a in attributes.iter().filter(|a| !a.attisdropped) {
            let definition = definition(a, new.is_partition);
            let at = match self.position(&a.attname) {
                Some(at) => {
                    join_inherited(s, &mut self.columns[at], &definition)?;
                    at
                }
                None => {
                    self.columns.push(definition);
                    self.columns.len() - 1
                }
            };
            map[a.attnum as usize - 1] = at as i16 + 1;
            if not_null.iter().any(|rule| rule.column == a.attnum) {
                self.columns[at].is_not_null = true;
            }
        }
        // The expressions can name columns that come after, so they wait until all of them have their numbers.
        for a in attributes.iter().filter(|a| a.atthasdef && !a.attisdropped) {
            self.add_default(s, &form, a, &map)?;
        }
        self.add_checks(s, &form, &map)?;
        for mut rule in not_null {
            rule.column = map[rule.column as usize - 1];
            self.not_nulls.push(rule);
        }
        Ok(())
    }

    fn add_default(
        &mut self,
        s: &mut Session,
        table: &PgClass,
        column: &PgAttribute,
        map: &[i16],
    ) -> SqlResult<()> {
        let key =
            [(pg_attrdef::ADRELID, table.oid.into()), (pg_attrdef::ADNUM, column.attnum.into())];
        let Some(found) = forms::<PgAttrdef>(s, &key)?.into_iter().next() else {
            return Err(SqlError::internal(format!(
                "default expression not found for attribute {} of relation \"{}\"",
                column.attnum, table.relname
            )));
        };
        let mut expr = stored(&found.adbin)?;
        let name = &column.attname;
        if map_variables(&mut expr, 1, map, Oid::INVALID)? {
            let what = format!("Generation expression for column \"{name}\"");
            return Err(whole_row(what, &table.relname));
        }
        let at = map[column.attnum as usize - 1] as usize - 1;
        let known = &mut self.columns[at].cooked_default;
        match known {
            None => *known = Some(expr),
            Some(known) if *known == expr => {}
            Some(_) => self.unclear.push(name.clone()),
        }
        Ok(())
    }

    fn add_checks(&mut self, s: &mut Session, table: &PgClass, map: &[i16]) -> SqlResult<()> {
        let mut found = relation_constraints(s, table.oid)?;
        found.retain(|c| c.contype == pg_constraint::CONSTRAINT_CHECK && !c.connoinherit);
        found.sort_by(|a, b| a.conname.cmp(&b.conname));
        for form in found {
            let text = form.conbin.as_deref().unwrap_or_default();
            let mut expr = stored(text)?;
            if map_variables(&mut expr, 1, map, Oid::INVALID)? {
                let what = format!("Constraint \"{}\"", form.conname);
                return Err(whole_row(what, &table.relname));
            }
            self.add_check(form.conname, expr, form.conenforced)?;
        }
        Ok(())
    }

    fn add_check(&mut self, name: String, expr: Node, enforced: bool) -> SqlResult<()> {
        let known = self.checks.iter_mut().find(|r| r.name.as_deref() == Some(name.as_str()));
        let Some(known) = known else {
            self.checks.push(Rule {
                kind: RuleKind::Check,
                name: Some(name),
                expr: Some(expr),
                inherited: 1,
                enforced,
                skip_validation: !enforced,
                ..Rule::default()
            });
            return Ok(());
        };
        if known.expr.as_ref() != Some(&expr) {
            let text = format!(
                "check constraint name \"{name}\" appears multiple times but with different expressions"
            );
            return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
        }
        known.inherited = known.inherited.checked_add(1).ok_or_else(too_many_parents)?;
        if !known.enforced && enforced {
            known.enforced = true;
            known.skip_validation = false;
        }
        Ok(())
    }

    /// Adds a column of the command, which can be one of the parents.
    fn add_own(&mut self, s: &mut Session, new: ColumnDef, number: usize) -> SqlResult<()> {
        let Some(at) = self.position(name_of(&new)) else {
            self.columns.push(new);
            return Ok(());
        };
        join_own(s, &mut self.columns[at], &new, at + 1 == number)?;
        if new.raw_default.is_some() {
            self.unclear.retain(|name| name != name_of(&new));
        }
        Ok(())
    }

    /// Adds the options a command gives to the columns of a partition, which are all of its table.
    fn add_options(&mut self, options: &[ColumnDef]) -> SqlResult<()> {
        for option in options {
            let name = name_of(option);
            let at = self.position(name).ok_or_else(|| missing(name))?;
            let column = &mut self.columns[at];
            check_generation(column, option)?;
            if let Some(raw) = &option.raw_default {
                column.raw_default = Some(raw.clone());
                column.cooked_default = None;
                self.unclear.retain(|unclear| unclear != name);
            }
        }
        Ok(())
    }

    fn check_defaults(&self) -> SqlResult<()> {
        let is_unclear = |c: &&ColumnDef| self.unclear.iter().any(|name| name == name_of(c));
        let Some(column) = self.columns.iter().find(is_unclear) else { return Ok(()) };
        let name = name_of(column);
        Err(if column.generated != 0 {
            invalid_column(format!("column \"{name}\" inherits conflicting generation expressions"))
                .hint("To resolve the conflict, specify a generation expression explicitly.")
        } else {
            invalid_column(format!("column \"{name}\" inherits conflicting default values"))
                .hint("To resolve the conflict, specify a default explicitly.")
        })
    }
}
