//! Translated from src/pl/plpgsql/src/pl_exec.c of the reference (see NOTICE): the expressions and the statements of SQL.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::services::{SpiPlan, SpiResult};
use teseladb_rel_core::sites::ResultSites;
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::Node;
use teseladb_rel_nodes::hooks::{RawParseMode, StatementContext, in_statement};
use teseladb_rel_nodes::pipeline::Pipeline;

use super::Exec;
use crate::cast::{self, Val};
use crate::context;
use crate::plpgsql::ast::{Dynamic, Expr, Slot};
use crate::plpgsql::expr::{self, Kind, Prepared, Simple};
use crate::types;

/// The tag of a query.
const SELECT: &str = "SELECT";

/// Whether a statement gave rows, even if there were none.
pub(super) fn has_rows(kind: Kind, result: &SpiResult) -> bool {
    !result.desc.is_empty() || is_select(kind, result)
}

/// Whether a statement was a `SELECT` that gives rows, and not one that leaves them in a table.
fn is_select(kind: Kind, result: &SpiResult) -> bool {
    result.tag == SELECT && !kind.makes_table && !kind.creates_table
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn of_query(error: SqlError, text: &str) -> SqlError {
    error.within(format!("query: {text}"))
}

/// What is about to run.
pub(super) struct Statement<'a> {
    pub plan: &'a SpiPlan,
    pub args: &'a [Option<Datum>],
    pub text: &'a str,
    pub mode: RawParseMode,
}

impl Exec {
    /// The plan of a text, made now if there is none.
    pub(super) fn plan(&mut self, s: &mut Session, expr: &Expr) -> SqlResult<Rc<Prepared>> {
        if let Some(plan) = expr::current(s, expr)? {
            return Ok(plan);
        }
        let types = self.slot_types(s);
        expr::prepare(s, &self.function, expr, types)
    }

    /// The plan of a text that runs as a statement.
    pub(super) fn spi_plan(
        &mut self,
        s: &mut Session,
        expr: &Expr,
        prepared: &Prepared,
    ) -> SqlResult<SpiPlan> {
        if let Some(plan) = prepared.plan() {
            return Ok(plan.clone());
        }
        let types = self.slot_types(s);
        prepared.make_plan(s, &self.function, expr, types)
    }

    /// The values of the variables of a plan, which must have the types it was made with.
    fn values_for(
        &mut self,
        s: &mut Session,
        variables: impl Iterator<Item = (usize, Oid)>,
    ) -> SqlResult<Vec<Option<Datum>>> {
        let mut values = Vec::new();
        for (slot, planned) in variables {
            let val = self.read(s, slot)?;
            if val.type_oid != planned {
                let now = types::format_type(s, val.type_oid)?;
                let planned = types::format_type(s, planned)?;
                let message = format!(
                    "type of parameter {} ({now}) does not match that when preparing the plan ({planned})",
                    slot + 1
                );
                return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
            }
            values.push(val.value);
        }
        Ok(values)
    }

    /// The same, each one at the place of its variable.
    pub(super) fn arguments(
        &mut self,
        s: &mut Session,
        plan: &Prepared,
    ) -> SqlResult<Vec<Option<Datum>>> {
        let mut arguments = vec![None; self.values.len()];
        let variables = plan.used.iter().copied().zip(plan.types.iter().copied());
        for (slot, value) in plan.used.iter().zip(self.values_for(s, variables)?) {
            arguments[*slot] = value;
        }
        Ok(arguments)
    }

    /// The value of a simple expression; `None` when it has to run as a statement.
    fn eval_simple(&mut self, s: &mut Session, simple: &Simple) -> SqlResult<Option<Val>> {
        simple.enter(s, |s| self.simple_value(s, simple))
    }

    fn simple_value(&mut self, s: &mut Session, simple: &Simple) -> SqlResult<Val> {
        let row = Row(self.values_for(s, simple.reads.iter().copied())?);
        let evaluate = s.slot::<Pipeline>().evaluate;
        let txn = s.txn();
        let changes = simple.mutable && !self.function.read_only;
        // It can be the first thing after a `COMMIT` or a `ROLLBACK`, and a function it calls can read.
        let value = if changes || (!simple.fixed && txn.active_snapshot(s).is_err()) {
            txn.command_counter_increment(s)?;
            let snapshot = txn.statement_snapshot(s)?;
            txn.push_snapshot(s, snapshot);
            let value = evaluate(s, &simple.node, &row);
            txn.pop_snapshot(s);
            value?
        } else {
            evaluate(s, &simple.node, &row)?
        };
        Ok(Val { value, type_oid: simple.type_oid, type_mod: simple.type_mod })
    }

    /// The value of an expression.
    pub(super) fn eval(&mut self, s: &mut Session, expr: &Expr) -> SqlResult<Val> {
        let plan = self.plan(s, expr)?;
        if let Some(simple) = &plan.simple
            && let Some(val) = self.eval_simple(s, simple)?
        {
            return Ok(val);
        }
        let result = self.run_select(s, expr)?;
        let [column] = &result.desc.attributes[..] else {
            let n = result.desc.len();
            let message = format!("query returned {n} column{}", if n == 1 { "" } else { "s" });
            return Err(of_query(SqlError::new(states::SYNTAX_ERROR, message), &expr.text));
        };
        let mut rows = result.rows.into_iter();
        let value = rows.next().and_then(|row| row.0.into_iter().next().flatten());
        if rows.next().is_some() {
            let message = "query returned more than one row";
            let error = SqlError::new(states::CARDINALITY_VIOLATION, message);
            return Err(of_query(error, &expr.text));
        }
        Ok(Val { value, type_oid: column.type_oid, type_mod: column.type_mod })
    }

    /// Whether a condition is true; a null is not.
    pub(super) fn is_true(&mut self, s: &mut Session, expr: &Expr) -> SqlResult<bool> {
        let val = self.eval(s, expr)?;
        cast::cast(s, val, pg_type::BOOLOID, -1)?.map_or(Ok(false), |v| v.as_bool())
    }

    pub(super) fn assign_expr(
        &mut self,
        s: &mut Session,
        slot: usize,
        expr: &Expr,
    ) -> SqlResult<()> {
        let plan = self.plan(s, expr)?;
        // The value of a record is the record itself, with its columns and the place of its row.
        let from =
            plan.simple.as_ref().and_then(|simple| match (&simple.node, &simple.reads[..]) {
                (Node::Var(_), [(from, _)]) => Some(*from),
                _ => None,
            });
        if let Some(from) = from
            && self.copy_record(s, from, slot)?
        {
            return Ok(());
        }
        let val = self.eval(s, expr)?;
        let from = from.and_then(|from| self.site(from));
        self.assign(s, slot, val)?;
        self.copy_site(from, slot);
        Ok(())
    }

    /// Runs a statement. Only `CALL` and `DO` in a procedure can end the transaction.
    pub(super) fn run_plan(
        &mut self,
        s: &mut Session,
        statement: &Statement<'_>,
        limit: u64,
        nonatomic: bool,
    ) -> SqlResult<SpiResult> {
        let read_only = self.function.read_only;
        let place = s.slot::<StatementContext>();
        let before = std::mem::replace(&mut place.nonatomic, nonatomic);
        let entry = context::statement(statement.text, statement.mode);
        let result = context::within(s, entry, |s| {
            s.spi().execute(s, statement.plan, statement.args, read_only, limit)
        });
        s.slot::<StatementContext>().nonatomic = before;
        self.site = std::mem::take(s.slot::<ResultSites>()).first();
        result
    }

    /// Runs a query and keeps how many rows it gave.
    pub(super) fn run_select(&mut self, s: &mut Session, expr: &Expr) -> SqlResult<SpiResult> {
        let prepared = self.plan(s, expr)?;
        let plan = self.spi_plan(s, expr, &prepared)?;
        let args = self.arguments(s, &prepared)?;
        let statement = Statement { plan: &plan, args: &args, text: &expr.text, mode: expr.mode };
        let result = self.run_plan(s, &statement, 0, false)?;
        if prepared.kind.makes_table {
            let message = "query is SELECT INTO, but it should be plain SELECT";
            return Err(of_query(SqlError::new(states::SYNTAX_ERROR, message), &expr.text));
        }
        if !is_select(prepared.kind, &result) {
            let message = "query is not a SELECT";
            return Err(of_query(SqlError::new(states::SYNTAX_ERROR, message), &expr.text));
        }
        self.processed = result.processed;
        Ok(result)
    }

    /// Runs a statement of SQL of the function, and leaves its first row in some variables if it has `INTO`.
    pub(super) fn run_sql(
        &mut self,
        s: &mut Session,
        query: &Expr,
        into: Option<usize>,
        strict: bool,
    ) -> SqlResult<()> {
        let prepared = self.plan(s, query)?;
        let kind = prepared.kind;
        if kind.copies {
            return Err(SqlError::unsupported("cannot COPY to/from client in PL/pgSQL"));
        }
        if kind.transaction {
            return Err(SqlError::unsupported("unsupported transaction command in PL/pgSQL"));
        }
        let function = self.function.clone();
        let one = into.and_then(|slot| match &function.slots[slot] {
            Slot::Several(row) if row.vars.len() == 1 => Some(row.vars[0]),
            _ => None,
        });
        if let (Some(simple), Some(var)) = (&prepared.simple, one) {
            let entry = context::statement(&query.text, RawParseMode::Default);
            let val = context::within(s, entry, |s| self.eval_simple(s, simple));
            let val = val.map_err(|e| in_statement(e, &query.text, RawParseMode::Default))?;
            if let Some(val) = val {
                self.assign(s, var, val)?;
                self.set_found(true);
                self.processed = 1;
                return Ok(());
            }
        }
        let (warnings, errors) = self.checks(s);
        let only_one = strict || kind.changes;
        let watched = only_one || warnings.too_many_rows || errors.too_many_rows;
        let limit = if into.is_none() { 0 } else { 1 + u64::from(watched) };
        let plan = self.spi_plan(s, query, &prepared)?;
        let args = self.arguments(s, &prepared)?;
        let statement = Statement { plan: &plan, args: &args, text: &query.text, mode: query.mode };
        let result = self.run_plan(s, &statement, limit, false)?;
        if kind.changes || is_select(kind, &result) {
            self.set_found(result.processed != 0);
        }
        self.processed = result.processed;
        let Some(target) = into else {
            if !has_rows(kind, &result) {
                return Ok(());
            }
            let error =
                SqlError::new(states::SYNTAX_ERROR, "query has no destination for result data");
            let hint = "If you want to discard the results of a SELECT, use PERFORM instead.";
            return Err(if result.tag == SELECT { error.hint(hint) } else { error });
        };
        if result.processed > 1 && watched && has_rows(kind, &result) {
            let error = self.parameters_of(s, &prepared, too_many_rows())?;
            let error = error.hint("Make sure the query returns a single row, or use LIMIT 1.");
            Exec::complain(s, only_one || errors.too_many_rows, error)?;
        }
        if result.processed == 0 && strict && has_rows(kind, &result) {
            return Err(self.parameters_of(s, &prepared, no_rows())?);
        }
        self.into(s, target, kind, result)
    }

    /// Leaves the first row of a result in some variables.
    fn into(
        &mut self,
        s: &mut Session,
        target: usize,
        kind: Kind,
        result: SpiResult,
    ) -> SqlResult<()> {
        if !has_rows(kind, &result) {
            let message = "INTO used with a command that cannot return data";
            return Err(SqlError::new(states::SYNTAX_ERROR, message));
        }
        let row = result.rows.into_iter().next();
        let site = self.site;
        self.move_row(s, target, row, Some(&result.desc), site)
    }

    /// Adds to an error of `STRICT` the values of the variables of the query, if the function asks for them.
    fn parameters_of(
        &mut self,
        s: &mut Session,
        plan: &Prepared,
        error: SqlError,
    ) -> SqlResult<SqlError> {
        let function = self.function.clone();
        if !function.print_strict_params || plan.used.is_empty() {
            return Ok(error);
        }
        let mut parts = Vec::new();
        for slot in &plan.used {
            let name = match &function.slots[*slot] {
                Slot::Scalar(v) => &v.name,
                Slot::Record(r) => &r.name,
                Slot::Field(f) => &f.name,
                Slot::Several(_) => continue,
            };
            let val = self.read(s, *slot)?;
            parts.push(format!("{name} = {}", written(s, &val)?));
        }
        Ok(error.detail(format!("parameters: {}", parts.join(", "))))
    }

    /// The text of a query worked out and its parameters.
    pub(super) fn dynamic(
        &mut self,
        s: &mut Session,
        query: &Dynamic,
    ) -> SqlResult<(String, Vec<Val>)> {
        let val = self.eval(s, &query.query)?;
        let Some(value) = &val.value else {
            let message = "query string argument of EXECUTE is null";
            return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message));
        };
        let text = cast::text_of(s, value, val.type_oid)?;
        let mut params = Vec::with_capacity(query.params.len());
        for param in &query.params {
            let mut val = self.eval(s, param)?;
            if val.type_oid == pg_type::UNKNOWNOID {
                val.type_oid = pg_type::TEXTOID;
            }
            params.push(val);
        }
        Ok((text, params))
    }

    /// Runs a query worked out.
    pub(super) fn run_dynamic(
        &mut self,
        s: &mut Session,
        text: &str,
        params: &[Val],
    ) -> SqlResult<(Kind, SpiResult)> {
        let types: Vec<Oid> = params.iter().map(|p| p.type_oid).collect();
        let (kind, plan) = expr::prepare_dynamic(s, text, &types)?;
        if kind.empty {
            return Ok((kind, SpiResult::default()));
        }
        Exec::refuse(kind)?;
        self.run_prepared(s, text, kind, &plan, params)
    }

    /// Fails with what `EXECUTE` does not run.
    fn refuse(kind: Kind) -> SqlResult<()> {
        if kind.makes_table {
            return Err(SqlError::unsupported("EXECUTE of SELECT ... INTO is not implemented")
                .hint("You might want to use EXECUTE ... INTO or EXECUTE CREATE TABLE ... AS instead."));
        }
        if kind.copies {
            return Err(SqlError::unsupported("cannot COPY to/from client in PL/pgSQL"));
        }
        if kind.transaction {
            let message = "EXECUTE of transaction commands is not implemented";
            return Err(SqlError::unsupported(message));
        }
        Ok(())
    }

    /// Runs the plan of a query worked out.
    pub(super) fn run_prepared(
        &mut self,
        s: &mut Session,
        text: &str,
        kind: Kind,
        plan: &SpiPlan,
        params: &[Val],
    ) -> SqlResult<(Kind, SpiResult)> {
        let args: Vec<_> = params.iter().map(|p| p.value.clone()).collect();
        let statement = Statement { plan, args: &args, text, mode: RawParseMode::Default };
        Ok((kind, self.run_plan(s, &statement, 0, false)?))
    }

    /// `EXECUTE`
    pub(super) fn execute(
        &mut self,
        s: &mut Session,
        query: &Dynamic,
        into: Option<usize>,
        strict: bool,
    ) -> SqlResult<()> {
        let (text, params) = self.dynamic(s, query)?;
        let (kind, result) = self.run_dynamic(s, &text, &params)?;
        self.processed = result.processed;
        let Some(target) = into else { return Ok(()) };
        if strict && result.processed != 1 && has_rows(kind, &result) {
            let mut error = if result.processed == 0 { no_rows() } else { too_many_rows() };
            if self.function.print_strict_params && !params.is_empty() {
                let mut parts = Vec::new();
                for (i, val) in params.iter().enumerate() {
                    parts.push(format!("${} = {}", i + 1, written(s, val)?));
                }
                error = error.detail(format!("parameters: {}", parts.join(", ")));
            }
            return Err(error);
        }
        self.into(s, target, kind, result)
    }

    /// `CALL` or `DO`
    pub(super) fn call(&mut self, s: &mut Session, query: &Expr, is_call: bool) -> SqlResult<()> {
        let prepared = self.plan(s, query)?;
        let outputs = prepared.outputs.clone().unwrap_or_default();
        for slot in &outputs {
            self.function.check_assignable(*slot)?;
        }
        let args = self.arguments(s, &prepared)?;
        let plan = self.spi_plan(s, query, &prepared)?;
        let statement = Statement { plan: &plan, args: &args, text: &query.text, mode: query.mode };
        let nonatomic = !self.atomic;
        let mut result = self.run_plan(s, &statement, 0, nonatomic)?;
        if result.rows.len() > 1 {
            return Err(SqlError::internal("procedure call returned more than one row"));
        }
        let Some(row) = result.rows.pop() else { return Ok(()) };
        if !is_call {
            return Err(SqlError::internal("DO statement returned a row"));
        }
        for ((slot, value), column) in outputs.iter().zip(row.0).zip(&result.desc.attributes) {
            let val = Val { value, type_oid: column.type_oid, type_mod: column.type_mod };
            self.assign(s, *slot, val)?;
        }
        Ok(())
    }
}

fn no_rows() -> SqlError {
    SqlError::new(states::NO_DATA_FOUND, "query returned no rows")
}

fn too_many_rows() -> SqlError {
    SqlError::new(states::TOO_MANY_ROWS, "query returned more than one row")
}

/// A value between quotes, or `NULL`.
fn written(s: &mut Session, val: &Val) -> SqlResult<String> {
    match &val.value {
        Some(value) => Ok(quoted(&cast::text_of(s, value, val.type_oid)?)),
        None => Ok("NULL".to_owned()),
    }
}
