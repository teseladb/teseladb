//! Translated from src/pl/plpgsql/src/pl_gram.y of the reference (see NOTICE): the loops.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::RawParseMode;

use super::query::Piece;
use super::statement::{COMMA, SEMICOLON};
use super::{Parser, is_word, mismatch, syntax};
use crate::plpgsql::ast::{Dynamic, RowSource, Several, Slot, Stmt, StmtKind};
use crate::plpgsql::compile::build::var_type;
use crate::plpgsql::lexer::{Named, Tok, VarRef};

/// The variable of a loop.
enum LoopVar {
    /// A name that is not a variable yet.
    New,
    /// One scalar variable.
    Scalar(VarRef),
    /// A record.
    Record(usize),
    /// Several scalar variables.
    Several(usize),
}

impl Parser<'_, '_> {
    /// A loop, whose label was read.
    pub(super) fn a_loop(&mut self, label: Option<String>) -> SqlResult<Stmt> {
        self.lexer.names.push(label.as_deref(), Named::Loop);
        let tok = self.next()?;
        let at = self.lexer.span.start;
        let end = Tok::Kw("loop");
        let kind = match tok {
            Tok::Kw("loop") => StmtKind::Loop { body: self.loop_body(label.as_deref())?, label },
            Tok::Kw("while") => {
                let condition = self.expression_until(&end, "LOOP")?;
                StmtKind::While { condition, body: self.loop_body(label.as_deref())?, label }
            }
            Tok::Kw("foreach") => self.for_each(label)?,
            _ => self.a_for(label)?,
        };
        self.lexer.names.pop();
        let line = self.lexer.line_of(at);
        Ok(Stmt { line, kind })
    }

    fn loop_body(&mut self, label: Option<&str>) -> SqlResult<Vec<Stmt>> {
        let (body, end) = self.loop_end()?;
        self.compare_labels(label, end)?;
        Ok(body)
    }

    /// The statements of a loop, and the label after its end.
    fn loop_end(&mut self) -> SqlResult<(Vec<Stmt>, Option<(String, usize)>)> {
        let body = self.statements()?;
        self.expect_kw("end")?;
        self.expect_kw("loop")?;
        let end = self.end_label()?;
        self.expect(&SEMICOLON)?;
        Ok((body, end))
    }

    /// The variable of a loop, its name, its line and its place.
    fn loop_variable(&mut self) -> SqlResult<(LoopVar, String, u32, usize)> {
        let tok = self.next()?;
        let at = self.lexer.span.start;
        match tok {
            Tok::Var(var) => {
                let (name, line) = (var.full(), self.line());
                if self.builder.is_row(var.number) {
                    return Ok((LoopVar::Record(var.number), name, line, at));
                }
                let found = if self.peek()? == COMMA {
                    LoopVar::Several(self.scalars(var, at)?)
                } else {
                    LoopVar::Scalar(var)
                };
                Ok((found, name, line, at))
            }
            Tok::Word { name, .. } => {
                let line = self.line();
                if self.peek()? == COMMA {
                    return Err(self.unknown_variable(&name, at));
                }
                Ok((LoopVar::New, name, line, at))
            }
            other => Err(self.not_a_variable(&other)),
        }
    }

    fn for_each(&mut self, label: Option<String>) -> SqlResult<StmtKind> {
        let (var, _, _, at) = self.loop_variable()?;
        let mut slice = 0;
        if self.take(&Tok::Kw("slice"))? {
            let Tok::Int(n) = self.next()? else { return self.fail("syntax error") };
            slice = n;
        }
        self.expect_kw("in")?;
        self.expect_kw("array")?;
        let array = self.expression_until(&Tok::Kw("loop"), "LOOP")?;
        let (body, end) = self.loop_end()?;
        let target = match var {
            LoopVar::Record(number) | LoopVar::Several(number) => number,
            LoopVar::Scalar(var) => var.number,
            LoopVar::New => {
                let e = "loop variable of FOREACH must be a known variable or list of variables";
                return Err(self.lexer.at(at, syntax(e)));
            }
        };
        self.check_assignable(target, at)?;
        self.compare_labels(label.as_deref(), end)?;
        Ok(StmtKind::ForEach { label, target, slice, array, body })
    }

    fn a_for(&mut self, label: Option<String>) -> SqlResult<StmtKind> {
        let (var, name, line, at) = self.loop_variable()?;
        self.expect_kw("in")?;
        let tok = self.next()?;
        let start = self.lexer.span.start;
        if is_word(&tok, "execute") {
            let ends = [Tok::Kw("loop"), Tok::Kw("using")];
            let (query, end) = self.expression(&ends, "LOOP or USING")?;
            let target = self.rows_target(var, name, line, at, mismatch)?;
            let mut params = Vec::new();
            if end == Tok::Kw("using") {
                params = self.expressions(&Tok::Kw("loop"), ", or LOOP")?;
            }
            let source = RowSource::Dynamic(Dynamic { query, params });
            let body = self.loop_body(label.as_deref())?;
            return Ok(StmtKind::ForRows { label, target, source, body });
        }
        if let Some(cursor) = self.as_cursor(&tok) {
            if matches!(var, LoopVar::Several(_)) {
                let e = "cursor FOR loop must have only one target variable";
                return Err(self.lexer.at(at, syntax(e)));
            }
            if !self.is_bound(cursor) {
                let e = "cursor FOR loop must use a bound cursor variable";
                return Err(self.lexer.at(start, syntax(e)));
            }
            let arguments = self.cursor_call(cursor, &Tok::Kw("loop"))?;
            let names = Some(&mut self.lexer.names);
            let target = self.builder.record(&name, line, None, names);
            let source = RowSource::Cursor { cursor, arguments };
            let body = self.loop_body(label.as_deref())?;
            return Ok(StmtKind::ForRows { label, target, source, body });
        }
        let reverse = is_word(&tok, "reverse");
        if !reverse {
            self.lexer.push(tok);
        }
        let ends = [Tok::DotDot, Tok::Kw("loop")];
        let mode = RawParseMode::Default;
        let until = &ends;
        let piece = Piece { until, expected: "LOOP", mode, is_expression: true, valid: false };
        let (mut first, end, first_at) = self.piece(&piece)?;
        if end == Tok::DotDot {
            first.mode = RawParseMode::PlpgsqlExpr;
            self.check_sql(&first, first_at)?;
            let ends = [Tok::Kw("loop"), Tok::Kw("by")];
            let (upper, end) = self.expression(&ends, "LOOP")?;
            let step = if end == Tok::Kw("by") {
                Some(self.expression_until(&Tok::Kw("loop"), "LOOP")?)
            } else {
                None
            };
            if matches!(var, LoopVar::Several(_)) {
                let e = "integer FOR loop must have only one target variable";
                return Err(self.lexer.at(at, syntax(e)));
            }
            let of = Rc::new(var_type(self.s, pg_type::INT4OID, -1, Oid::INVALID)?);
            let names = Some(&mut self.lexer.names);
            let var = self.builder.variable(self.s, &name, line, of, names)?;
            let body = self.loop_body(label.as_deref())?;
            let lower = first;
            return Ok(StmtKind::ForInteger { label, var, lower, upper, step, reverse, body });
        }
        if reverse {
            let e = "cannot specify REVERSE in query FOR loop";
            return Err(self.lexer.at(start, syntax(e)));
        }
        self.check_sql(&first, first_at)?;
        let target = self.rows_target(var, name, line, at, syntax)?;
        let body = self.loop_body(label.as_deref())?;
        Ok(StmtKind::ForRows { label, target, source: RowSource::Query(first), body })
    }

    /// Where the rows of a loop go.
    fn rows_target(
        &mut self,
        var: LoopVar,
        name: String,
        line: u32,
        at: usize,
        error: fn(&'static str) -> SqlError,
    ) -> SqlResult<usize> {
        match var {
            LoopVar::Record(number) | LoopVar::Several(number) => {
                self.check_assignable(number, at)?;
                Ok(number)
            }
            LoopVar::Scalar(var) => {
                self.check_assignable(var.number, at)?;
                let (names, vars) = (vec![name], vec![var.number]);
                Ok(self.builder.add(Slot::Several(Several { line, names, vars, desc: None })))
            }
            LoopVar::New => {
                let e = "loop variable of loop over rows must be a record variable or list of scalar variables";
                Err(self.lexer.at(at, error(e)))
            }
        }
    }
}
