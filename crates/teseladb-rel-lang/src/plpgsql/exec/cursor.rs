//! Translated from src/pl/plpgsql/src/pl_exec.c of the reference (see NOTICE): the cursors and the loops over rows.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::services::{FetchDirection, SpiResult};
use teseladb_rel_core::sites::{ResultSites, RowSite};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::RawParseMode;

use super::sql::Statement;
use super::{Exec, Flow};
use crate::cast;
use crate::context;
use crate::plpgsql::ast::{CursorSource, Dynamic, Expr, Fetch, RowSource, Slot, Stmt};
use crate::plpgsql::expr;

/// How many rows a loop reads the first time, and after.
const FIRST_ROWS: i64 = 10;
const MORE_ROWS: i64 = 50;

fn syntax(message: &str) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, message)
}

impl Exec {
    /// The name in the variable of a cursor, if it has one.
    fn cursor_name(&mut self, s: &mut Session, cursor: usize) -> SqlResult<Option<String>> {
        let val = self.read(s, cursor)?;
        val.value.map(|v| v.as_str().map(str::to_owned)).transpose()
    }

    /// The name of a cursor that has to be open.
    pub(super) fn open_cursor(&mut self, s: &mut Session, cursor: usize) -> SqlResult<String> {
        let Some(name) = self.cursor_name(s, cursor)? else {
            let function = self.function.clone();
            let variable = match &function.slots[cursor] {
                Slot::Scalar(v) => &v.name,
                _ => "",
            };
            let message = format!("cursor variable \"{variable}\" is null");
            return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message));
        };
        if !s.spi().is_open(s, &name)? {
            let message = format!("cursor \"{name}\" does not exist");
            return Err(SqlError::new(states::UNDEFINED_CURSOR, message));
        }
        Ok(name)
    }

    /// The name a cursor will be opened with, which cannot be of one already open.
    fn free_name(&mut self, s: &mut Session, cursor: usize) -> SqlResult<Option<String>> {
        let name = self.cursor_name(s, cursor)?;
        if let Some(name) = &name
            && s.spi().is_open(s, name)?
        {
            let message = format!("cursor \"{name}\" already in use");
            return Err(SqlError::new(states::DUPLICATE_CURSOR, message));
        }
        Ok(name)
    }

    fn open_plan(
        &mut self,
        s: &mut Session,
        name: Option<&str>,
        statement: &Statement<'_>,
        scroll: Option<bool>,
    ) -> SqlResult<String> {
        let read_only = self.function.read_only;
        let entry = context::statement(statement.text, statement.mode);
        context::within(s, entry, |s| {
            s.spi().open_scroll(s, name, statement.plan, statement.args, read_only, scroll)
        })
    }

    /// Opens a cursor over a query of the function.
    fn open_query(
        &mut self,
        s: &mut Session,
        name: Option<&str>,
        query: &Expr,
        scroll: Option<bool>,
    ) -> SqlResult<String> {
        let prepared = self.plan(s, query)?;
        let args = self.arguments(s, &prepared)?;
        let plan = self.spi_plan(s, query, &prepared)?;
        let statement = Statement { plan: &plan, args: &args, text: &query.text, mode: query.mode };
        self.open_plan(s, name, &statement, scroll)
    }

    fn open_dynamic(
        &mut self,
        s: &mut Session,
        name: Option<&str>,
        query: &Dynamic,
        scroll: Option<bool>,
    ) -> SqlResult<String> {
        let (text, params) = self.dynamic(s, query)?;
        let types: Vec<Oid> = params.iter().map(|p| p.type_oid).collect();
        let (_, plan) = expr::prepare_dynamic(s, &text, &types)?;
        let args: Vec<_> = params.into_iter().map(|p| p.value).collect();
        let mode = RawParseMode::Default;
        let statement = Statement { plan: &plan, args: &args, text: &text, mode };
        self.open_plan(s, name, &statement, scroll)
    }

    /// Opens the query a cursor was declared with, once its arguments are in their variables.
    fn open_bound(
        &mut self,
        s: &mut Session,
        name: Option<&str>,
        cursor: usize,
        given: Option<&Expr>,
    ) -> SqlResult<String> {
        let function = self.function.clone();
        let bound = match &function.slots[cursor] {
            Slot::Scalar(v) => v.cursor.as_ref(),
            _ => None,
        };
        let bound = bound.ok_or_else(|| SqlError::internal("a cursor has no query"))?;
        match (given, bound.arguments) {
            (Some(given), Some(target)) => self.run_sql(s, given, Some(target), false)?,
            (Some(_), None) => return Err(syntax("arguments given for cursor without arguments")),
            (None, Some(_)) => return Err(syntax("arguments required for cursor")),
            (None, None) => {}
        }
        self.open_query(s, name, &bound.query, bound.scroll)
    }

    /// Leaves in the variable of a cursor the name the session gave it.
    fn keep_name(&mut self, cursor: usize, given: Option<&str>, name: &str) -> SqlResult<()> {
        if given.is_none() {
            self.function.check_assignable(cursor)?;
            self.set(cursor, Some(Datum::text(name)));
        }
        Ok(())
    }

    /// `OPEN`
    pub(super) fn open(
        &mut self,
        s: &mut Session,
        cursor: usize,
        source: &CursorSource,
        scroll: Option<bool>,
    ) -> SqlResult<()> {
        let given = self.free_name(s, cursor)?;
        let name = match source {
            CursorSource::Query(query) => self.open_query(s, given.as_deref(), query, scroll)?,
            CursorSource::Dynamic(query) => {
                self.open_dynamic(s, given.as_deref(), query, scroll)?
            }
            CursorSource::Bound(arguments) => {
                self.open_bound(s, given.as_deref(), cursor, arguments.as_ref())?
            }
        };
        self.keep_name(cursor, given.as_deref(), &name)
    }

    /// `FETCH` and `MOVE`
    pub(super) fn fetch(&mut self, s: &mut Session, fetch: &Fetch) -> SqlResult<()> {
        let name = self.open_cursor(s, fetch.cursor)?;
        let mut count = fetch.count;
        if let Some(expr) = &fetch.count_expr {
            let val = self.eval(s, expr)?;
            let value = cast::cast(s, val, pg_type::INT4OID, -1)?.ok_or_else(|| {
                let message = "relative or absolute cursor position is null";
                SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message)
            })?;
            count = value.as_i32()?.into();
        }
        let only_move = fetch.target.is_none();
        let result = s.spi().scroll(s, &name, fetch.direction, count, only_move)?;
        let site = std::mem::take(s.slot::<ResultSites>()).first();
        if let Some(target) = fetch.target {
            let row = result.rows.into_iter().next();
            self.move_row(s, target, row, Some(&result.desc), site)?;
        }
        self.processed = result.processed;
        self.set_found(result.processed != 0);
        Ok(())
    }

    /// A loop over the rows of a query or of a cursor.
    pub(super) fn for_rows(
        &mut self,
        s: &mut Session,
        label: Option<&str>,
        target: usize,
        source: &RowSource,
        body: &[Stmt],
    ) -> SqlResult<Flow> {
        let (name, unnamed) = match source {
            RowSource::Query(query) => (self.open_query(s, None, query, Some(false))?, None),
            RowSource::Dynamic(query) => (self.open_dynamic(s, None, query, Some(false))?, None),
            RowSource::Cursor { cursor, arguments } => {
                let given = self.free_name(s, *cursor)?;
                let name = self.open_bound(s, given.as_deref(), *cursor, arguments.as_ref())?;
                self.keep_name(*cursor, given.as_deref(), &name)?;
                (name, given.is_none().then_some(*cursor))
            }
        };
        // The rows ahead of the loop cannot be read before their turn when its statements see the cursor, or when they
        // can end the transaction.
        let ahead = self.atomic && !matches!(source, RowSource::Cursor { .. });
        let flow = self.over_cursor(s, label, target, &name, ahead, body)?;
        s.spi().close(s, &name)?;
        if let Some(cursor) = unnamed {
            self.set(cursor, None);
        }
        Ok(flow)
    }

    fn over_cursor(
        &mut self,
        s: &mut Session,
        label: Option<&str>,
        target: usize,
        name: &str,
        ahead: bool,
        body: &[Stmt],
    ) -> SqlResult<Flow> {
        let read = |s: &mut Session, count| -> SqlResult<(SpiResult, Vec<RowSite>)> {
            let count = if ahead { count } else { 1 };
            let batch = s.spi().scroll(s, name, FetchDirection::Forward, count, false)?;
            Ok((batch, std::mem::take(s.slot::<ResultSites>()).0))
        };
        // Nothing in the loop closes the cursor, and the end of the transaction keeps it.
        s.spi().pin(s, name, true)?;
        let (mut batch, mut sites) = read(s, FIRST_ROWS)?;
        let found = !batch.rows.is_empty();
        if !found {
            self.move_row(s, target, None, Some(&batch.desc), RowSite::Loose)?;
        }
        let mut result = Flow::Go;
        'rows: while !batch.rows.is_empty() {
            let mut places = sites.into_iter();
            for row in std::mem::take(&mut batch.rows) {
                let site = places.next().unwrap_or_default();
                self.move_row(s, target, Some(row), Some(&batch.desc), site)?;
                let flow = self.statements(s, body)?;
                if let Some(end) = self.after_body(label, flow) {
                    result = end;
                    break 'rows;
                }
            }
            (batch, sites) = read(s, MORE_ROWS)?;
        }
        s.spi().pin(s, name, false)?;
        self.set_found(found);
        Ok(result)
    }
}
