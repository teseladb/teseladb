//! Translated from src/pl/plpgsql/src/pl_exec.c of the reference (see NOTICE): the blocks, the conditions and the loops.

use std::rc::Rc;

use teseladb_rel_core::array::{Array, count};
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::sites::RowSite;
use teseladb_rel_core::{Datum, Oid, Session, Severity, SqlError, SqlResult, SqlState, states};

use super::{Caught, Exec, Flow};
use crate::cast::{self, Val};
use crate::context;
use crate::plpgsql::ast::{Block, Condition, Expr, Handlers, Slot, Stmt, StmtKind, When};
use crate::plpgsql::compile::build::var_type;
use crate::types;

fn catches(error: SqlState, condition: &Condition) -> bool {
    match condition {
        Condition::Others => !matches!(error, states::QUERY_CANCELED | states::ASSERT_FAILURE),
        Condition::State(state) => error.matches(*state),
    }
}

fn no_null(what: &str) -> SqlError {
    SqlError::new(states::NULL_VALUE_NOT_ALLOWED, format!("{what} of FOR loop cannot be null"))
}

impl Exec {
    /// Runs a block.
    pub(super) fn block(&mut self, s: &mut Session, block: &Block) -> SqlResult<Flow> {
        self.start_variables(s, &block.variables)?;
        let flow = match &block.handlers {
            Some(handlers) => self.guarded(s, &block.body, handlers)?,
            None => {
                self.frame.doing.set(None);
                self.statements(s, &block.body)?
            }
        };
        self.frame.doing.set(None);
        let mine =
            flow == Flow::Exit && self.exit_label.is_some() && self.exit_label == block.label;
        if mine {
            self.exit_label = None;
            return Ok(Flow::Go);
        }
        Ok(flow)
    }

    fn start_variables(&mut self, s: &mut Session, variables: &[usize]) -> SqlResult<()> {
        self.doing("during statement block local variable initialization");
        let function = self.function.clone();
        for slot in variables {
            let (line, default) = match &function.slots[*slot] {
                Slot::Scalar(v) => (v.line, &v.default),
                Slot::Record(r) => (r.line, &r.default),
                _ => return Err(SqlError::internal("a block starts something without a value")),
            };
            self.frame.variable.set(Some(line));
            match (&function.slots[*slot], default) {
                (Slot::Scalar(v), None) => {
                    self.set(*slot, None);
                    // A domain can refuse a null.
                    if v.var_type.kind == pg_type::TYPTYPE_DOMAIN {
                        self.assign(s, *slot, Val::null())?;
                    }
                }
                (_, None) => self.move_row(s, *slot, None, None, RowSite::Loose)?,
                (Slot::Scalar(_), Some(default)) => {
                    self.set(*slot, None);
                    self.assign_expr(s, *slot, default)?;
                }
                (_, Some(default)) => self.assign_expr(s, *slot, default)?,
            }
        }
        self.frame.variable.set(None);
        Ok(())
    }

    /// Runs the statements of a block in a transaction of their own, and its handlers if they fail.
    fn guarded(&mut self, s: &mut Session, body: &[Stmt], handlers: &Handlers) -> SqlResult<Flow> {
        self.doing("during statement block entry");
        s.txn().sub_begin(s)?;
        self.frame.doing.set(None);
        let result = self.statements(s, body).and_then(|flow| {
            self.doing("during statement block exit");
            s.txn().sub_commit(s)?;
            Ok(flow)
        });
        let mut error = match result {
            Ok(flow) => return Ok(flow),
            Err(error) => self.with_line(error),
        };
        // The error ends the session as soon as it is raised, before a handler sees it.
        if s.guc.on("exit_on_error", false) {
            error.severity = error.severity.max(Severity::Fatal);
        }
        if error.severity >= Severity::Fatal {
            self.rethrown = true;
            return Err(error);
        }
        self.doing("during exception cleanup");
        s.txn().sub_abort(s)?;
        let caught = |h: &&_| {
            let h: &crate::plpgsql::ast::Handler = h;
            h.conditions.iter().any(|c| catches(error.code, c))
        };
        let Some(handler) = handlers.list.iter().find(caught) else {
            self.rethrown = true;
            return Err(error);
        };
        self.set(handlers.sqlstate, Some(Datum::text(error.code.as_str())));
        self.set(handlers.sqlerrm, Some(Datum::text(&error.message)));
        // The first line of the stack is of this function, and the error has it.
        let below = context::lines(s).into_iter().skip(1);
        let lines: Vec<_> = error.fields.context.iter().cloned().chain(below).collect();
        let caught = Rc::new(Caught { context: lines.join("\n"), error });
        let before = self.caught.replace(caught);
        self.frame.doing.set(None);
        let result = self.statements(s, &handler.action);
        self.caught = before;
        result
    }

    /// Runs some statements.
    pub(super) fn statements(&mut self, s: &mut Session, list: &[Stmt]) -> SqlResult<Flow> {
        s.check_stack()?;
        if list.is_empty() {
            s.check()?;
            return Ok(Flow::Go);
        }
        let before = (self.frame.line.get(), self.frame.statement.get());
        let mut flow = Flow::Go;
        for statement in list {
            self.frame.line.set(statement.line);
            self.frame.statement.set(Some(statement.name()));
            s.check()?;
            flow = self.statement(s, statement)?;
            if flow != Flow::Go {
                break;
            }
        }
        self.frame.line.set(before.0);
        self.frame.statement.set(before.1);
        Ok(flow)
    }

    fn statement(&mut self, s: &mut Session, statement: &Stmt) -> SqlResult<Flow> {
        match &statement.kind {
            StmtKind::Block(block) => return self.block(s, block),
            StmtKind::Assign { target, value } => self.assign_expr(s, *target, value)?,
            StmtKind::If { arms, otherwise } => {
                for (condition, body) in arms {
                    if self.is_true(s, condition)? {
                        return self.statements(s, body);
                    }
                }
                return self.statements(s, otherwise);
            }
            StmtKind::Case { subject, arms, otherwise } => {
                return self.case(s, subject.as_ref(), arms, otherwise.as_deref());
            }
            StmtKind::Loop { label, body } => {
                return self.repeat(s, label.as_deref(), body, |_, _| Ok(true));
            }
            StmtKind::While { label, condition, body } => {
                return self.repeat(s, label.as_deref(), body, |e, s| e.is_true(s, condition));
            }
            StmtKind::ForInteger { label, var, lower, upper, step, reverse, body } => {
                let bounds = (lower, upper, step.as_ref(), *reverse);
                return self.for_integer(s, label.as_deref(), *var, bounds, body);
            }
            StmtKind::ForRows { label, target, source, body } => {
                return self.for_rows(s, label.as_deref(), *target, source, body);
            }
            StmtKind::ForEach { label, target, slice, array, body } => {
                return self.for_each(s, label.as_deref(), (*target, *slice), array, body);
            }
            StmtKind::Exit { exit, label, condition } => {
                if let Some(condition) = condition
                    && !self.is_true(s, condition)?
                {
                    return Ok(Flow::Go);
                }
                self.exit_label.clone_from(label);
                return Ok(if *exit { Flow::Exit } else { Flow::Continue });
            }
            StmtKind::Return { value, var } => return self.do_return(s, value.as_ref(), *var),
            StmtKind::ReturnNext { value, var } => self.return_next(s, value.as_ref(), *var)?,
            StmtKind::ReturnQuery(query) => self.return_query(s, query)?,
            StmtKind::ReturnExecute(query) => self.return_execute(s, query)?,
            StmtKind::Raise(raise) => self.raise(s, raise)?,
            StmtKind::Assert { condition, message } => {
                self.assert(s, condition, message.as_ref())?;
            }
            StmtKind::Sql { query, into, strict } => self.run_sql(s, query, *into, *strict)?,
            StmtKind::Execute { query, into, strict } => self.execute(s, query, *into, *strict)?,
            StmtKind::GetDiagnostics { stacked, items } => {
                self.get_diagnostics(s, *stacked, items)?;
            }
            StmtKind::Open { cursor, source, scroll } => self.open(s, *cursor, source, *scroll)?,
            StmtKind::Fetch(fetch) => self.fetch(s, fetch)?,
            StmtKind::Close { cursor } => {
                let name = self.open_cursor(s, *cursor)?;
                s.spi().close(s, &name)?;
            }
            StmtKind::Perform(query) => {
                self.run_select(s, query)?;
                self.set_found(self.processed != 0);
            }
            StmtKind::Call { query, is_call } => self.call(s, query, *is_call)?,
            StmtKind::Commit { chain } => self.end_transaction(s, true, *chain)?,
            StmtKind::Rollback { chain } => self.end_transaction(s, false, *chain)?,
        }
        Ok(Flow::Go)
    }

    /// What a loop does after its body: `None` to go on, or how the loop ends.
    pub(super) fn after_body(&mut self, label: Option<&str>, flow: Flow) -> Option<Flow> {
        if matches!(flow, Flow::Go | Flow::Return) {
            return (flow == Flow::Return).then_some(flow);
        }
        if self.exit_label.is_some() && self.exit_label.as_deref() != label {
            return Some(flow);
        }
        self.exit_label = None;
        (flow == Flow::Exit).then_some(Flow::Go)
    }

    fn repeat(
        &mut self,
        s: &mut Session,
        label: Option<&str>,
        body: &[Stmt],
        mut goes_on: impl FnMut(&mut Exec, &mut Session) -> SqlResult<bool>,
    ) -> SqlResult<Flow> {
        while goes_on(self, s)? {
            let flow = self.statements(s, body)?;
            if let Some(end) = self.after_body(label, flow) {
                return Ok(end);
            }
        }
        Ok(Flow::Go)
    }

    fn case(
        &mut self,
        s: &mut Session,
        subject: Option<&(Expr, usize)>,
        arms: &[When],
        otherwise: Option<&[Stmt]>,
    ) -> SqlResult<Flow> {
        let var = subject.map(|(_, var)| *var);
        if let Some((value, var)) = subject {
            let val = self.eval(s, value)?;
            let function = self.function.clone();
            if let Slot::Scalar(v) = &function.slots[*var] {
                let now = self.scalar_type(*var, v);
                if (now.oid, now.type_mod) != (val.type_oid, val.type_mod) {
                    let of = var_type(s, val.type_oid, val.type_mod, function.collation)?;
                    self.case_types.insert(*var, Rc::new(of));
                }
            }
            self.assign(s, *var, val)?;
        }
        let mut chosen = otherwise;
        for arm in arms {
            if self.is_true(s, &arm.condition)? {
                chosen = Some(&arm.body);
                break;
            }
        }
        if let Some(var) = var {
            self.set(var, None);
        }
        match chosen {
            Some(body) => self.statements(s, body),
            None => Err(SqlError::new(states::CASE_NOT_FOUND, "case not found")
                .hint("CASE statement is missing ELSE part.")),
        }
    }

    fn for_integer(
        &mut self,
        s: &mut Session,
        label: Option<&str>,
        var: usize,
        (lower, upper, step, reverse): (&Expr, &Expr, Option<&Expr>, bool),
        body: &[Stmt],
    ) -> SqlResult<Flow> {
        let mut bound = |expr: &Expr, what: &str| {
            let val = self.eval(s, expr)?;
            let value = cast::cast(s, val, pg_type::INT4OID, -1)?;
            value.ok_or_else(|| no_null(what))?.as_i32()
        };
        let mut value = bound(lower, "lower bound")?;
        let end = bound(upper, "upper bound")?;
        let step = step.map_or(Ok(1), |step| bound(step, "BY value"))?;
        if step <= 0 {
            let message = "BY value of FOR loop must be greater than zero";
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
        }
        let mut found = false;
        let mut result = Flow::Go;
        while if reverse { value >= end } else { value <= end } {
            found = true;
            self.set(var, Some(value.into()));
            let flow = self.statements(s, body)?;
            if let Some(end) = self.after_body(label, flow) {
                result = end;
                break;
            }
            let next = if reverse { value.checked_sub(step) } else { value.checked_add(step) };
            let Some(next) = next else { break };
            value = next;
        }
        self.set_found(found);
        Ok(result)
    }

    fn for_each(
        &mut self,
        s: &mut Session,
        label: Option<&str>,
        (target, slice): (usize, i32),
        array: &Expr,
        body: &[Stmt],
    ) -> SqlResult<Flow> {
        let val = self.eval(s, array)?;
        let Some(value) = &val.value else {
            let message = "FOREACH expression must not be null";
            return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message));
        };
        let mismatch = |message: String| Err(SqlError::new(states::DATATYPE_MISMATCH, message));
        let element = types::element_type(s, val.type_oid)?;
        if !element.is_valid() {
            let of = types::format_type(s, val.type_oid)?;
            return mismatch(format!("FOREACH expression must yield an array, not type {of}"));
        }
        let layout = s.type_info(element)?.layout;
        let array = Array::from_datum(value, layout)?;
        let dimensions = array.lengths.len();
        let Some(outer) = usize::try_from(slice).ok().and_then(|n| dimensions.checked_sub(n))
        else {
            let message =
                format!("slice dimension ({slice}) is out of the valid range 0..{dimensions}");
            return Err(SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, message));
        };
        let of_target = match &self.function.clone().slots[target] {
            Slot::Scalar(_) | Slot::Field(_) => {
                let (oid, ..) = self.slot_type(s, target)?;
                types::element_type(s, oid)?
            }
            _ => Oid::INVALID,
        };
        if slice > 0 && !of_target.is_valid() {
            return mismatch("FOREACH ... SLICE loop variable must be of an array type".into());
        }
        if slice == 0 && of_target.is_valid() {
            return mismatch("FOREACH loop variable must not be of an array type".into());
        }
        let size = if slice > 0 { count(&array.lengths[outer..])?.max(1) } else { 1 };
        let mut result = Flow::Go;
        for part in array.values.chunks(size) {
            let val = if slice > 0 {
                let part = Array {
                    element: array.element,
                    lengths: array.lengths[outer..].to_vec(),
                    lower: array.lower[outer..].to_vec(),
                    values: part.to_vec(),
                };
                Val { value: Some(part.to_datum(layout)?), ..val.clone() }
            } else {
                Val { value: part[0].clone(), type_oid: element, type_mod: val.type_mod }
            };
            self.assign(s, target, val)?;
            let flow = self.statements(s, body)?;
            if let Some(end) = self.after_body(label, flow) {
                result = end;
                break;
            }
        }
        self.set_found(!array.values.is_empty());
        Ok(result)
    }

    fn end_transaction(&mut self, s: &mut Session, commit: bool, chain: bool) -> SqlResult<()> {
        let code = states::INVALID_TRANSACTION_TERMINATION;
        if self.atomic {
            return Err(SqlError::new(code, "invalid transaction termination"));
        }
        if s.txn().depth(s) > 1 {
            let what = if commit { "commit" } else { "roll back" };
            let message = format!("cannot {what} while a subtransaction is active");
            return Err(SqlError::new(code, message));
        }
        s.spi().end_transaction(s, commit, chain)
    }
}
