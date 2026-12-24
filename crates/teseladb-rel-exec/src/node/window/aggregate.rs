//! The aggregates over the frame of a window. Translated from executor/nodeWindowAgg.c of the reference (see NOTICE).

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_aggregate as a;
use teseladb_rel_core::result_type::{arguments, is_polymorphic, resolve_argument_types};
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::{
    FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_UNBOUNDED_FOLLOWING,
    FRAMEOPTION_START_UNBOUNDED_PRECEDING, Node, WindowFunc,
};

use super::super::agg::value::{Seen, Value, initial, owner};
use super::MAX_ARGS;
use super::partition::{EXCLUSION, InFrame, Partition};
use crate::expr::{Context, Env, Program, passes};
use crate::lookup::Site;
use crate::sets::is_binary_coercible;
use crate::state::{EState, Slot};
use crate::typing::expr_type;
use crate::volatile::is_volatile_or_has_subplans;

/// An aggregate with its state for the frame.
struct Moving {
    /// Where its result goes.
    at: usize,
    transition: Site,
    /// What takes a row out of the state, when it has it.
    inverse: Option<Site>,
    last: Option<Site>,
    last_args: usize,
    filter: Option<Program>,
    values: Vec<Program>,
    /// The state and the arguments of a call.
    args: Vec<Option<Datum>>,
    initial: Option<Datum>,
    state: Value,
    /// How many rows are in the state.
    count: i64,
    restart: bool,
    result: Option<Datum>,
}

/// The mode of the arguments a call gives, and of those its result has.
const INPUT: u8 = b'i';
const OUTPUT: u8 = b'o';

/// The type of the state of an aggregate in a call.
fn state_type(s: &mut Session, function: Oid, declared: Oid, types: &[Oid]) -> SqlResult<Oid> {
    if !is_polymorphic(declared) {
        return Ok(declared);
    }
    let row = s.need(CacheId::Procoid, &[function.into()])?;
    let mut all = arguments(&row)?.types;
    let mut modes = vec![INPUT; all.len()];
    all.push(declared);
    modes.push(OUTPUT);
    if !resolve_argument_types(s, &mut all, Some(&modes), types)? {
        return Err(SqlError::internal("could not determine polymorphic type"));
    }
    all.pop().ok_or_else(|| SqlError::internal("could not determine polymorphic type"))
}

/// The name of a function with the types of its arguments.
fn signature(s: &mut Session, function: Oid) -> SqlResult<String> {
    let args = [Some(function.into())];
    let name = s.call(functions::F_REGPROCEDUREOUT, Oid::INVALID, &args)?;
    name.map_or_else(|| Ok(function.to_string()), |n| n.as_str().map(str::to_owned))
}

fn invalid(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_FUNCTION_DEFINITION, message)
}

impl Moving {
    fn new(
        s: &mut Session,
        env: &Env<'_>,
        n: &WindowFunc,
        options: i32,
        at: usize,
    ) -> SqlResult<Moving> {
        let function = n.winfnoid;
        if n.args.len() > MAX_ARGS - 1 {
            return Err(SqlError::new(
                states::TOO_MANY_ARGUMENTS,
                format!("aggregates cannot have more than {} arguments", MAX_ARGS - 1),
            ));
        }
        let mut types = Vec::with_capacity(n.args.len());
        for arg in &n.args {
            types.push(expr_type(s, arg)?);
        }
        let row = s.lookup(CacheId::Aggfnoid, &[function.into()])?.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for aggregate {function}"))
        })?;
        let modify = row.char(a::AGGFINALMODIFY)?;
        let moving_modify = row.char(a::AGGMFINALMODIFY)?;
        let moving = if !row.oid(a::AGGMINVTRANSFN)?.is_valid() {
            false
        } else if moving_modify == a::AGGMODIFY_READ_ONLY && modify != a::AGGMODIFY_READ_ONLY {
            // The other form cannot be used here.
            true
        } else {
            options & FRAMEOPTION_START_UNBOUNDED_PRECEDING == 0
                && !is_volatile_or_has_subplans(s, &Node::from(n.clone()))?
        };
        let (forward, last, extra, modify, declared, text) = if moving {
            (
                row.oid(a::AGGMTRANSFN)?,
                row.oid(a::AGGMFINALFN)?,
                row.bool(a::AGGMFINALEXTRA)?,
                moving_modify,
                row.oid(a::AGGMTRANSTYPE)?,
                row.get(a::AGGMINITVAL),
            )
        } else {
            (
                row.oid(a::AGGTRANSFN)?,
                row.oid(a::AGGFINALFN)?,
                row.bool(a::AGGFINALEXTRA)?,
                modify,
                row.oid(a::AGGTRANSTYPE)?,
                row.get(a::AGGINITVAL),
            )
        };
        let state = state_type(s, function, declared, &types)?;
        let seen = Seen {
            input_types: types.clone(),
            direct_args: 0,
            window: true,
            collation: n.inputcollid,
            owner: owner(s, function)?,
        };
        let all: Vec<Oid> = std::iter::once(state).chain(types.iter().copied()).collect();
        let transition = seen.site(s, forward, all.clone(), state, false)?;
        let inverse = if moving {
            let inverse = row.oid(a::AGGMINVTRANSFN)?;
            Some(seen.site(s, inverse, all.clone(), state, false)?)
        } else {
            None
        };
        let last_args = if extra { types.len() + 1 } else { 1 };
        let last = if last.is_valid() {
            Some(seen.site(s, last, all[..last_args].to_vec(), n.wintype, false)?)
        } else {
            None
        };
        if modify != a::AGGMODIFY_READ_ONLY {
            let name = signature(s, function)?;
            return Err(SqlError::new(
                states::FEATURE_NOT_SUPPORTED,
                format!("aggregate function {name} does not support use as a window function"),
            ));
        }
        let initial = initial(s, text, state)?;
        if transition.info.strict && initial.is_none() {
            let fits = match types.first() {
                Some(first) => is_binary_coercible(s, *first, state)?,
                None => false,
            };
            if !fits {
                return Err(invalid(format!(
                    "aggregate {function} needs to have compatible input type and transition type"
                )));
            }
        }
        if inverse.as_ref().is_some_and(|i| i.info.strict != transition.info.strict) {
            return Err(invalid(
                "strictness of aggregate's forward and inverse transition functions must match",
            ));
        }
        let mut values = Vec::with_capacity(n.args.len());
        for arg in &n.args {
            values.push(Program::new(s, env, arg)?);
        }
        Ok(Moving {
            at,
            transition,
            inverse,
            last,
            last_args,
            filter: Program::option(s, env, n.aggfilter.as_ref())?,
            args: vec![None; values.len() + 1],
            values,
            initial,
            state: Value::default(),
            count: 0,
            restart: true,
            result: None,
        })
    }

    fn initialize(&mut self) {
        self.state = Value::new(self.initial.clone());
        (self.count, self.result) = (0, None);
    }

    /// Reads the arguments for a row; `false` when it is not of the state.
    fn read(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<bool> {
        if !passes(&mut self.filter, s, cx)? {
            return Ok(false);
        }
        for (value, arg) in self.values.iter_mut().zip(&mut self.args[1..]) {
            *arg = value.eval(s, cx)?;
        }
        Ok(!self.transition.info.strict || self.args[1..].iter().all(Option::is_some))
    }

    /// Adds a row.
    fn advance(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<()> {
        if !self.read(s, cx)?
            || (self.transition.info.strict && !self.state.fresh && self.state.is_null())
        {
            return Ok(());
        }
        self.state.advance(s, &mut self.transition, &mut self.args)?;
        if self.inverse.is_some() && self.state.is_null() {
            return Err(SqlError::new(
                states::NULL_VALUE_NOT_ALLOWED,
                "moving-aggregate transition function must not return null",
            ));
        }
        self.count += 1;
        Ok(())
    }

    /// Takes out a row; `false` when the state cannot be known without it but from the start.
    fn remove(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<bool> {
        if !self.read(s, cx)? {
            return Ok(true);
        }
        if self.state.is_null() {
            return Err(SqlError::internal(
                "aggregate transition value is NULL before inverse transition",
            ));
        }
        if self.count == 1 {
            self.initialize();
            return Ok(true);
        }
        let Some(inverse) = &mut self.inverse else { return Ok(false) };
        self.state.value = self.state.pass(s, inverse, &mut self.args)?;
        if self.state.is_null() {
            return Ok(false);
        }
        self.count -= 1;
        Ok(true)
    }

    fn end(&mut self, s: &mut Session) -> SqlResult<()> {
        self.result = match &mut self.last {
            // The arguments the function only wants for their types are null.
            Some(last) => self.state.pass(s, last, &mut vec![None; self.last_args])?,
            None => self.state.value.clone(),
        };
        Ok(())
    }
}

/// The aggregates of a node, which go over the frame together.
#[derive(Default)]
pub(super) struct Aggregates {
    list: Vec<Moving>,
    /// The rows from `base` to the one before `next` are in the states.
    base: i64,
    next: i64,
    /// The row at `next`, when it was read and is not in the frame yet.
    row: Option<Slot>,
}

impl Aggregates {
    /// Adds an aggregate whose result goes to the place `at`.
    pub fn push(
        &mut self,
        s: &mut Session,
        env: &Env<'_>,
        n: &WindowFunc,
        options: i32,
        at: usize,
    ) -> SqlResult<()> {
        self.list.push(Moving::new(s, env, n, options, at)?);
        Ok(())
    }

    /// Gets ready for another partition.
    pub fn begin(&mut self) {
        (self.base, self.next, self.row) = (0, 0, None);
    }

    /// Lets go of the states.
    pub fn release(&mut self) {
        for one in &mut self.list {
            one.state = Value::default();
        }
    }

    /// Whether the results of the row before are those of this one too.
    fn is_same_frame(&self, p: &Partition) -> bool {
        self.base == p.head()
            && p.has(FRAMEOPTION_END_UNBOUNDED_FOLLOWING | FRAMEOPTION_END_CURRENT_ROW)
            && !p.has(EXCLUSION)
            && self.base <= p.position
            && self.next > p.position
    }

    /// The results for the current row.
    pub fn evaluate(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        partition: &RefCell<Partition>,
        results: &mut [Option<Datum>],
    ) -> SqlResult<()> {
        if self.list.is_empty() {
            return Ok(());
        }
        let p = &mut *partition.borrow_mut();
        p.update_head(s, es)?;
        if p.head() < self.base {
            return Err(SqlError::internal("window frame head moved backward"));
        }
        if !self.is_same_frame(p) {
            self.move_to(s, es, p)?;
        }
        for one in &self.list {
            results[one.at].clone_from(&one.result);
        }
        Ok(())
    }

    fn move_to(&mut self, s: &mut Session, es: &Rc<EState>, p: &mut Partition) -> SqlResult<()> {
        let head = p.head();
        let all = p.position == 0 || p.has(EXCLUSION) || self.next <= head;
        for one in &mut self.list {
            one.restart = all || (self.base != head && one.inverse.is_none());
        }
        // The rows that are not in the frame any more.
        while self.base < head && self.list.iter().any(|one| !one.restart) {
            let row = p.row(s, es, self.base)?.ok_or_else(|| {
                SqlError::internal("could not re-fetch previously fetched frame row")
            })?;
            let cx = Context::new(es).joined(Some(&row), None);
            for one in self.list.iter_mut().filter(|one| !one.restart) {
                one.restart = !one.remove(s, &cx)?;
            }
            self.base += 1;
        }
        self.base = head;
        let mut restarted = false;
        for one in &mut self.list {
            if one.restart {
                one.initialize();
                restarted = true;
            }
            one.result = None;
        }
        let kept = self.next;
        if restarted && self.next != head {
            (self.next, self.row) = (head, None);
        }
        // The rows that are in it now.
        loop {
            let row = match self.row.take() {
                Some(row) => row,
                None => match p.row(s, es, self.next)? {
                    Some(row) => row,
                    None => break,
                },
            };
            match p.in_frame(s, es, self.next, Some(&row))? {
                InFrame::Past => {
                    self.row = Some(row);
                    break;
                }
                InFrame::No => {}
                InFrame::Yes => {
                    let cx = Context::new(es).joined(Some(&row), None);
                    let next = self.next;
                    for one in self.list.iter_mut().filter(|one| one.restart || next >= kept) {
                        one.advance(s, &cx)?;
                    }
                }
            }
            self.next += 1;
        }
        for one in &mut self.list {
            one.end(s)?;
        }
        Ok(())
    }
}
