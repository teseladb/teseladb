//! Translated from src/pl/plpgsql/src/pl_exec.c of the reference (see NOTICE): `RETURN` and the results of a set.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::services::SpiResult;
use teseladb_rel_core::{Row, Session, SqlError, SqlResult, TupleDesc, record, states};
use teseladb_rel_nodes::hooks::{RawParseMode, in_statement};

use super::sql::{Statement, has_rows};
use super::vars::{Rec, Value};
use super::{Exec, Flow};
use crate::cast::{self, Val};
use crate::plpgsql::ast::{Dynamic, Expr, Slot};
use crate::plpgsql::expr::{self, Kind};
use crate::rows::ByPosition;

fn mismatch(message: &str) -> SqlError {
    SqlError::new(states::DATATYPE_MISMATCH, message)
}

fn no_tuples(of: &str) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, format!("{of} query does not return tuples"))
}

/// Fails before a statement runs, when it is one that gives no rows.
fn needs_rows(kind: Kind) -> SqlResult<()> {
    kind.no_rows.map_or(Ok(()), |tag| Err(no_tuples(tag)))
}

impl Exec {
    /// `RETURN`
    pub(super) fn do_return(
        &mut self,
        s: &mut Session,
        value: Option<&Expr>,
        var: Option<usize>,
    ) -> SqlResult<Flow> {
        let function = self.function.clone();
        // The result of a set is the rows it has given.
        if function.returns_set {
            return Ok(Flow::Return);
        }
        let is_scalar = var.is_some_and(|v| matches!(function.slots[v], Slot::Scalar(_)));
        if self.trigger.is_some()
            && let Some(var) = var
            && let Value::Record(rec) = &self.values[var]
        {
            // Whoever fired the trigger takes the row as the variable has it.
            self.returned = rec.clone().filter(|rec| rec.row.is_some());
            self.result = Val::null();
            return Ok(Flow::Return);
        }
        self.returned = None;
        self.result = match (var, value) {
            (Some(var), _) => self.read(s, var)?,
            (None, Some(value)) => self.eval(s, value)?,
            (None, None)
                if function.result_type == pg_type::VOIDOID
                    && function.kind != pg_proc::PROKIND_PROCEDURE =>
            {
                // A `void` that is not null: its value is an empty text.
                Val::new(Some(teseladb_rel_core::Datum::text("")), pg_type::VOIDOID)
            }
            (None, None) => Val::null(),
        };
        if function.returns_row && self.result.value.is_some() && (is_scalar || value.is_some()) {
            self.need_row_type(s, self.result.type_oid)?;
        }
        Ok(Flow::Return)
    }

    /// The columns of the rows of the set.
    fn set_columns(&self) -> SqlResult<Rc<TupleDesc>> {
        self.expected.clone().ok_or_else(|| {
            let message = "materialize mode required, but it is not allowed in this context";
            SqlError::unsupported(message)
        })
    }

    fn of_set(&self, statement: &str) -> SqlResult<()> {
        if self.function.returns_set {
            return Ok(());
        }
        let message = format!("cannot use {statement} in a non-SETOF function");
        Err(SqlError::new(states::SYNTAX_ERROR, message))
    }

    /// `RETURN NEXT`
    pub(super) fn return_next(
        &mut self,
        s: &mut Session,
        value: Option<&Expr>,
        var: Option<usize>,
    ) -> SqlResult<()> {
        self.of_set("RETURN NEXT")?;
        let columns = self.set_columns()?;
        let function = self.function.clone();
        let val = match (var, value) {
            (Some(var), _) => match &function.slots[var] {
                Slot::Several(several) => {
                    let row = self.row_of(s, &several.vars, &columns)?;
                    let message = "wrong record type supplied in RETURN NEXT";
                    self.rows.push(row.ok_or_else(|| mismatch(message))?);
                    return Ok(());
                }
                Slot::Record(_) => return self.next_record(s, var, &columns),
                _ => self.read(s, var)?,
            },
            (None, Some(value)) => self.eval(s, value)?,
            (None, None) => {
                let message = "RETURN NEXT must have a parameter";
                return Err(SqlError::new(states::SYNTAX_ERROR, message));
            }
        };
        if var.is_none() && function.returns_row {
            let Some(value) = &val.value else {
                self.rows.push(Row(vec![None; columns.len()]));
                return Ok(());
            };
            self.need_row_type(s, val.type_oid)?;
            let (given, row) = record::deform(s, value)?;
            let message = "returned record type does not match expected record type";
            let row = ByPosition::new(s, &given, &columns, message)?.convert(row);
            self.rows.push(row);
            return Ok(());
        }
        let [column] = &columns.attributes[..] else {
            return Err(mismatch("wrong result type supplied in RETURN NEXT"));
        };
        let value = cast::cast(s, val, column.type_oid, column.type_mod)?;
        self.rows.push(Row(vec![value]));
        Ok(())
    }

    fn next_record(&mut self, s: &mut Session, var: usize, columns: &TupleDesc) -> SqlResult<()> {
        let given = self.columns_of(s, var)?;
        let row = match &self.values[var] {
            Value::Record(Some(Rec { row: Some(row), .. })) => row.clone(),
            _ => Row(vec![None; given.len()]),
        };
        let message = "wrong record type supplied in RETURN NEXT";
        let row = ByPosition::new(s, &given, columns, message)?.convert(row);
        self.rows.push(row);
        Ok(())
    }

    /// `RETURN QUERY`
    pub(super) fn return_query(&mut self, s: &mut Session, query: &Expr) -> SqlResult<()> {
        self.of_set("RETURN QUERY")?;
        let columns = self.set_columns()?;
        let prepared = self.plan(s, query)?;
        needs_rows(prepared.kind).map_err(|e| in_statement(e, &query.text, query.mode))?;
        let plan = self.spi_plan(s, query, &prepared)?;
        let args = self.arguments(s, &prepared)?;
        let statement = Statement { plan: &plan, args: &args, text: &query.text, mode: query.mode };
        let result = self.run_plan(s, &statement, 0, false)?;
        let added = self.add_rows(s, prepared.kind, result, &columns);
        added.map_err(|e| in_statement(e, &query.text, query.mode))
    }

    /// `RETURN QUERY EXECUTE`
    pub(super) fn return_execute(&mut self, s: &mut Session, query: &Dynamic) -> SqlResult<()> {
        self.of_set("RETURN QUERY")?;
        let columns = self.set_columns()?;
        let (text, params) = self.dynamic(s, query)?;
        let types: Vec<_> = params.iter().map(|p| p.type_oid).collect();
        let (kind, plan) = expr::prepare_dynamic(s, &text, &types)?;
        if kind.empty {
            return Err(no_tuples("empty"));
        }
        needs_rows(kind).map_err(|e| in_statement(e, &text, RawParseMode::Default))?;
        let (kind, result) = self.run_prepared(s, &text, kind, &plan, &params)?;
        let added = self.add_rows(s, kind, result, &columns);
        added.map_err(|e| in_statement(e, &text, RawParseMode::Default))
    }

    fn add_rows(
        &mut self,
        s: &mut Session,
        kind: Kind,
        result: SpiResult,
        columns: &TupleDesc,
    ) -> SqlResult<()> {
        if !has_rows(kind, &result) {
            let tag = if kind.makes_table { "SELECT INTO" } else { &result.tag };
            return Err(no_tuples(tag));
        }
        let message = "structure of query does not match function result type";
        let map = ByPosition::new(s, &result.desc, columns, message)?;
        self.processed = result.rows.len() as u64;
        self.set_found(self.processed != 0);
        self.rows.extend(result.rows.into_iter().map(|row| map.convert(row)));
        Ok(())
    }
}
