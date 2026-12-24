//! Functions over the rows around each one. Translated from executor/nodeWindowAgg.c of the reference (see NOTICE).

mod aggregate;
mod object;
mod partition;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::window::{Window, WindowCall};
use teseladb_rel_core::{Datum, FnInfo, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::instrument::{Detail, Facts};
use teseladb_rel_nodes::{
    Bitmapset, FRAMEOPTION_END_OFFSET, FRAMEOPTION_GROUPS, FRAMEOPTION_ROWS,
    FRAMEOPTION_START_OFFSET, Node, PARSER_IGNORE_NULLS, WindowAgg, WindowFunc,
};

use self::aggregate::Aggregates;
use self::object::Object;
use self::partition::{End, Partition, Status};
use super::build::over;
use super::{ExecNode, PlanNode, build};
use crate::expr::{Context, Env, Parent, Program, Projection, passes};
use crate::lookup::{Site, check_execute_as};
use crate::state::{EState, Slot};
use crate::typing::{expr_type, need, target_desc};
use crate::volatile::{is_volatile, is_volatile_or_has_subplans};

/// The most arguments a function can have.
const MAX_ARGS: usize = 100;

/// A function that asks for the rows it needs.
struct Function {
    at: usize,
    site: Site,
    object: Rc<Object>,
    /// Nulls: it reads its arguments through the window.
    args: Vec<Option<Datum>>,
}

pub(super) struct WindowNode {
    partition: Rc<RefCell<Partition>>,
    functions: Vec<Function>,
    aggregates: Aggregates,
    /// What each function of the expressions gives, in the order they are in them.
    results: Vec<Option<Datum>>,
    /// The functions equal to another one, with the place of that one.
    copies: Vec<(usize, usize)>,
    start: Option<Program>,
    end: Option<Program>,
    has_offsets: bool,
    run_condition: Option<Program>,
    qual: Option<Program>,
    /// How many rows did not meet it.
    filtered: u64,
    projection: Projection,
    /// Whether the rows after the run condition is not met are given with nulls.
    passes_through: bool,
    top: bool,
}

impl WindowNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &WindowAgg) -> SqlResult<WindowNode> {
        let child = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        let mut env = over(es, Some(&child));
        env.parent = Parent::Window;
        env.scan = Some(Rc::new(target_desc(s, &n.plan.targetlist, false)?));
        let qual = Program::qual(s, &env, &n.plan.qual)?;
        let run_condition = Program::qual(s, &env, &n.run_condition)?;
        let projection = Projection::node(s, &env, &n.plan.targetlist)?;
        let start = Program::option(s, &env, n.start_offset.as_ref())?;
        let end = Program::option(s, &env, n.end_offset.as_ref())?;
        let calls = env.windows.borrow().clone();
        let mut node = WindowNode {
            partition: Rc::new(RefCell::new(Partition::new(s, child, n)?)),
            functions: Vec::new(),
            aggregates: Aggregates::default(),
            results: vec![None; calls.len()],
            copies: Vec::new(),
            start,
            end,
            has_offsets: false,
            run_condition,
            qual,
            filtered: 0,
            projection,
            passes_through: !n.top_window || !n.part_col_idx.is_empty(),
            top: n.top_window,
        };
        for (at, call) in calls.iter().enumerate() {
            node.add(s, &env, n, &calls[..at], call)?;
        }
        if env.windows.borrow().len() != calls.len() {
            return Err(SqlError::new(
                states::WINDOWING_ERROR,
                "window function calls cannot be nested",
            ));
        }
        Ok(node)
    }

    /// Adds the function of a call, or the place of an equal one among those `before` it.
    fn add(
        &mut self,
        s: &mut Session,
        env: &Env<'_>,
        n: &WindowAgg,
        before: &[WindowFunc],
        call: &WindowFunc,
    ) -> SqlResult<()> {
        if call.winref != n.winref {
            return Err(SqlError::internal(format!(
                "WindowFunc with winref {} assigned to WindowAgg with winref {}",
                call.winref, n.winref
            )));
        }
        let at = before.len();
        if let Some(same) = before.iter().position(|b| b == call)
            && !is_volatile(s, &Node::from(call.clone()))?
        {
            self.copies.push((same, at));
            return Ok(());
        }
        let user = s.user;
        check_execute_as(s, user, call.winfnoid, "function")?;
        if call.winagg {
            return self.aggregates.push(s, env, call, n.frame_options, at);
        }
        let count = call.args.len();
        if count > MAX_ARGS {
            return Err(SqlError::new(
                states::TOO_MANY_ARGUMENTS,
                format!("cannot pass more than {MAX_ARGS} arguments to a function"),
            ));
        }
        let mut types = Vec::with_capacity(count);
        let mut args = Vec::with_capacity(count);
        let mut stable = Vec::new();
        for arg in &call.args {
            types.push(expr_type(s, arg)?);
            args.push(Program::new(s, env, arg)?);
            if call.ignore_nulls == PARSER_IGNORE_NULLS {
                stable.push(!is_volatile_or_has_subplans(s, arg)?);
            }
        }
        let object =
            Rc::new(Object::new(self.partition.clone(), env.es, args, call.ignore_nulls, stable));
        let mut site =
            Site::new(s, call.winfnoid, call.inputcollid)?.typed(types, call.wintype, false);
        // The nulls it is called with do not say anything of its arguments.
        site.info = Rc::new(FnInfo { strict: false, ..(*site.info).clone() });
        site.state.context = Some(Rc::new(WindowCall(object.clone() as Rc<dyn Window>)));
        self.functions.push(Function { at, site, object, args: vec![None; count] });
        Ok(())
    }

    /// Works out how far the frame goes, once for all the rows.
    fn read_offsets(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let ends = [
            (End::Head, FRAMEOPTION_START_OFFSET, &mut self.start, "starting"),
            (End::Tail, FRAMEOPTION_END_OFFSET, &mut self.end, "ending"),
        ];
        for (end, option, program, name) in ends {
            if !self.partition.borrow().has(option) {
                continue;
            }
            let program = program
                .as_mut()
                .ok_or_else(|| SqlError::internal("the frame of a window has no offset"))?;
            let Some(value) = program.eval(s, &Context::new(es))? else {
                return Err(SqlError::new(
                    states::NULL_VALUE_NOT_ALLOWED,
                    format!("frame {name} offset must not be null"),
                ));
            };
            let mut partition = self.partition.borrow_mut();
            if partition.has(FRAMEOPTION_ROWS | FRAMEOPTION_GROUPS) && value.as_i64()? < 0 {
                return Err(SqlError::new(
                    states::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
                    format!("frame {name} offset must not be negative"),
                ));
            }
            partition.set_offset(end, value);
        }
        self.has_offsets = true;
        Ok(())
    }

    fn begin(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        self.aggregates.begin();
        for function in &self.functions {
            function.object.restart();
        }
        self.partition.borrow_mut().begin(s, es)
    }

    fn release(&mut self) {
        for function in &mut self.functions {
            function.site.state.extra = None;
        }
        self.aggregates.release();
        self.partition.borrow_mut().release();
    }

    /// Goes to the next row; `false` when there is none.
    fn go_on(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<bool> {
        if self.partition.borrow().next_partition {
            self.begin(s, es)?;
        } else {
            self.partition.borrow_mut().step();
        }
        let more = {
            let p = &mut *self.partition.borrow_mut();
            p.spool(s, es, Some(p.position))?;
            if p.whole && p.position >= p.len() { Some(p.more) } else { None }
        };
        if let Some(more) = more {
            self.release();
            if !more {
                self.partition.borrow_mut().status = Status::Done;
                return Ok(false);
            }
            self.begin(s, es)?;
            self.partition.borrow_mut().status = Status::Run;
        }
        self.partition.borrow_mut().load(s, es)?;
        Ok(true)
    }

    fn call_functions(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        for function in &mut self.functions {
            self.results[function.at] = function.site.call(s, &function.args)?;
        }
        self.aggregates.evaluate(s, es, &self.partition, &mut self.results)?;
        for (from, to) in &self.copies {
            self.results[*to] = self.results[*from].clone();
        }
        Ok(())
    }

    fn status(&self) -> Status {
        self.partition.borrow().status
    }
}

impl ExecNode for WindowNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        s.check()?;
        if self.status() == Status::Done {
            return Ok(None);
        }
        if !self.has_offsets {
            self.read_offsets(s, es)?;
        }
        while self.go_on(s, es)? {
            s.check()?;
            if self.status() == Status::Run {
                self.call_functions(s, es)?;
            }
            self.partition.borrow_mut().follow(s, es)?;
            let current = self.partition.borrow().current.clone();
            let cx = Context { results: &self.results, ..Context::new(es) };
            let cx = cx.joined(current.as_deref(), None);
            let slot = self.projection.slot(s, &cx, None)?;
            if self.status() != Status::Run {
                if self.top {
                    continue;
                }
                return Ok(Some(slot));
            }
            let cx = cx.scan(&slot);
            let met = passes(&mut self.run_condition, s, &cx)?;
            if !met && !self.passes_through {
                self.partition.borrow_mut().status = Status::Done;
                return Ok(None);
            }
            // A window above needs the row, and its conditions are of the node.
            let asked = met || !self.top;
            let given = asked && passes(&mut self.qual, s, &cx)?;
            self.filtered += u64::from(asked && !given);
            if !met {
                let status = if self.top { Status::PassThroughStrict } else { Status::PassThrough };
                self.partition.borrow_mut().status = status;
                self.results.fill(None);
            }
            if given {
                return Ok(Some(slot));
            }
        }
        Ok(None)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.has_offsets = false;
        self.release();
        self.results.fill(None);
        let mut partition = self.partition.borrow_mut();
        partition.restart();
        partition.child.rescan(s, es, changed)
    }

    fn facts(&self) -> Facts {
        let detail = Detail::Storage(self.partition.borrow().space());
        Facts { filtered: [self.filtered, 0], detail, ..Facts::default() }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.partition.borrow().child, Detail::None);
    }
}
