//! Translated from utils/cache/plancache.c of the reference (see NOTICE): a statement kept with its queries and its plans.
//! What it kept is made again when the catalogs, the path of the schemas or the role changed.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::pipeline::{ParamTypes, Params, Pipeline};
use teseladb_rel_nodes::typing;
use teseladb_rel_nodes::{CmdType, Node, PlannedStmt, PlannedStmtOrigin, Query, RawStmt};
use teseladb_rel_plan::cache::{Choice, Stamp, is_for_role, is_transient, locks};

use crate::dispatch::{tag, utility};
use crate::node::activity;
use crate::portal::{Shape, Strategy, at_some_snapshot, strategy, with_snapshot};

/// The plans of a statement.
pub type Plans = Vec<Rc<PlannedStmt>>;

/// A statement with what was worked out from it.
pub struct Source {
    /// Its tree; `None` for an empty text.
    pub raw: Option<RawStmt>,
    /// The text.
    pub text: Rc<str>,
    /// The tag of its command.
    pub tag: &'static str,
    /// The types of its parameters.
    pub param_types: Vec<Oid>,
    options: i32,
    /// Whether it is analyzed. One that is not, as `COMMIT`, reads nothing of the catalogs and is always good.
    analyzed: bool,
    /// The columns it gives, which cannot change.
    desc: Option<Rc<TupleDesc>>,
    /// What the queries were made with; `None` to make them again.
    made: RefCell<Option<Rc<Stamp>>>,
    queries: RefCell<Rc<[Query]>>,
    /// The plans for any value, with the role they were made for.
    generic: RefCell<Option<(Plans, Oid)>>,
    choice: Choice,
}

/// Whether two descriptions have columns of the same names and types.
fn same_columns(a: Option<&TupleDesc>, b: Option<&TupleDesc>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            let key = |d: &TupleDesc| {
                let of = |c: &teseladb_rel_core::Attribute| {
                    (c.name.clone(), c.type_oid, c.type_mod, c.collation)
                };
                d.attributes.iter().map(of).collect::<Vec<_>>()
            };
            key(a) == key(b)
        }
        _ => false,
    }
}

impl Source {
    /// A statement, with the types its client gave for its parameters.
    pub fn new(
        s: &mut Session,
        raw: Option<RawStmt>,
        text: &str,
        types: ParamTypes,
        options: i32,
    ) -> SqlResult<Source> {
        let command = raw.as_ref().and_then(|r| r.stmt.as_ref());
        let tag = command.map_or("", tag::of);
        let analyzed = raw.as_ref().is_some_and(utility::is_analyzed);
        let made = if analyzed { Some(Rc::new(Stamp::now(s)?)) } else { None };
        let (queries, param_types) = match &raw {
            None => (Vec::new(), types.types),
            Some(raw) if analyzed => with_snapshot(s, |s| super::analyze(s, raw, text, types))?,
            Some(raw) => super::analyze(s, raw, text, types)?,
        };
        let desc = result_desc(s, &queries)?;
        Ok(Source {
            raw,
            text: Rc::from(text),
            tag,
            param_types,
            options,
            analyzed,
            desc,
            made: RefCell::new(made),
            queries: RefCell::new(queries.into()),
            generic: RefCell::default(),
            choice: Choice::new(options),
        })
    }

    /// The columns it gives, or `None` when it gives no rows.
    pub fn desc(&self) -> Option<Rc<TupleDesc>> {
        self.desc.clone()
    }

    /// How many times it ran with a plan for any value and with one for its values.
    pub fn uses(&self) -> (u64, u64) {
        self.choice.uses()
    }

    /// Whether what was made with the queries is good once it has some locks. If it is not, it has let go of them.
    fn holds(&self, s: &mut Session, locks: &[(Oid, i32)]) -> SqlResult<bool> {
        let by_role = self.queries.borrow().iter().any(|q| q.has_row_security);
        let made = self.made.borrow().clone();
        made.map_or(Ok(false), |made| locks::hold(s, locks, &made, by_role))
    }

    /// Its queries, with their tables locked, made again if something they depend on changed.
    pub fn queries(&self, s: &mut Session) -> SqlResult<Rc<[Query]>> {
        let Some(raw) = self.raw.as_ref().filter(|_| self.analyzed) else {
            return Ok(self.queries.borrow().clone());
        };
        let by_role = self.queries.borrow().iter().any(|q| q.has_row_security);
        let made = self.made.borrow().clone();
        if made.map_or(Ok(false), |made| made.is_current(s, by_role))? {
            let kept = self.queries.borrow().clone();
            if self.holds(s, &locks::of_queries(&kept))? {
                return Ok(kept);
            }
        }
        let made = Rc::new(Stamp::now(s)?);
        self.generic.take();
        let types = ParamTypes { types: self.param_types.clone(), fixed: true };
        let (queries, _) = at_some_snapshot(s, |s| super::analyze(s, raw, &self.text, types))?;
        let desc = result_desc(s, &queries)?;
        if !same_columns(desc.as_deref(), self.desc.as_deref()) {
            let message = "cached plan must not change result type";
            return Err(SqlError::unsupported(message));
        }
        let queries: Rc<[Query]> = queries.into();
        self.queries.replace(queries.clone());
        self.made.replace(Some(made));
        Ok(queries)
    }

    /// Whether to plan with the values of the parameters.
    fn is_custom(&self, s: &Session, params: &Params) -> bool {
        self.choice.is_custom(s, !params.is_empty(), self.analyzed)
    }

    /// The plans to run it with these values.
    pub fn plans(&self, s: &mut Session, params: &Params) -> SqlResult<Plans> {
        activity::with_text(s, &self.text, |s| self.choose(s, params))
    }

    fn choose(&self, s: &mut Session, params: &Params) -> SqlResult<Plans> {
        let mut queries = self.queries(s)?;
        if !self.is_custom(s, params) {
            let user = s.user;
            // One made for a role is of that role only.
            let fits = |(plans, role): &(Plans, Oid)| is_for_role(plans, *role, user);
            let mut kept = self.generic.borrow().clone().filter(fits).map(|kept| kept.0);
            if let Some(plans) = &kept
                && self.analyzed
                && !self.holds(s, &locks::of_plans(plans))?
            {
                queries = self.queries(s)?;
                kept = None;
            }
            let plans = match kept {
                Some(plans) => plans,
                None => {
                    let origin = PlannedStmtOrigin::PlanStmtCacheGeneric;
                    let plans = plan(s, queries.to_vec(), self.options, None, origin)?;
                    self.choice.made_generic(&plans);
                    // One that is good only in this transaction is not kept.
                    if !is_transient(&plans) {
                        self.generic.replace(Some((plans.clone(), user)));
                    }
                    plans
                }
            };
            // Now that its cost is known, it may be worse than one for the values.
            if !self.is_custom(s, params) {
                self.choice.used_generic();
                return Ok(plans);
            }
        }
        let origin = PlannedStmtOrigin::PlanStmtCacheCustom;
        let plans = plan(s, queries.to_vec(), self.options, Some(params.clone()), origin)?;
        self.choice.used_custom(s, &plans);
        Ok(plans)
    }
}

/// The plans of some queries. A command that is not a query is its own plan.
pub(crate) fn plan(
    s: &mut Session,
    queries: Vec<Query>,
    options: i32,
    params: Option<Params>,
    plan_origin: PlannedStmtOrigin,
) -> SqlResult<Plans> {
    let make = s.slot::<Pipeline>().plan;
    let mut plans = Vec::with_capacity(queries.len());
    for q in queries {
        let plan = if q.command_type == CmdType::CmdUtility {
            PlannedStmt {
                command_type: CmdType::CmdUtility,
                query_id: q.query_id,
                can_set_tag: q.can_set_tag,
                utility_stmt: q.utility_stmt,
                stmt_location: q.stmt_location,
                stmt_len: q.stmt_len,
                ..PlannedStmt::default()
            }
        } else {
            let params = params.clone();
            // Which partitions a table has depends on it, and the check of a key asks for the latest one.
            at_some_snapshot(s, |s| make(s, q, options, params))?
        };
        plans.push(Rc::new(PlannedStmt { plan_origin, ..plan }));
    }
    Ok(plans)
}

/// The columns some queries give.
fn result_desc(s: &mut Session, queries: &[Query]) -> SqlResult<Option<Rc<TupleDesc>>> {
    let shapes: Vec<Shape<'_>> = queries
        .iter()
        .map(|q| Shape {
            command: q.command_type,
            sets_tag: q.can_set_tag,
            returning: !q.returning_list.is_empty(),
            modifies: q.has_modifying_cte,
            utility: q.utility_stmt.as_ref(),
        })
        .collect();
    let of = |s: &mut Session, list: &[Node]| typing::target_desc(s, list, true);
    let Some(primary) = queries.iter().find(|q| q.can_set_tag) else { return Ok(None) };
    Ok(match strategy(s, &shapes) {
        Strategy::OneSelect | Strategy::OneModWith => Some(Rc::new(of(s, &primary.target_list)?)),
        Strategy::OneReturning => Some(Rc::new(of(s, &primary.returning_list)?)),
        Strategy::UtilitySelect => match &primary.utility_stmt {
            Some(command) => utility::rows_desc(s, command)?,
            None => None,
        },
        Strategy::Multi => None,
    })
}

/// The list of targets of the rows of a statement, for the table each column comes from.
pub(crate) fn targets(queries: &[Query]) -> &[Node] {
    match queries.iter().find(|q| q.can_set_tag) {
        Some(q) if q.command_type == CmdType::CmdSelect => &q.target_list,
        Some(q) => &q.returning_list,
        None => &[],
    }
}

/// The error of a statement that has none of its own.
pub(crate) fn failed_block() -> SqlError {
    let message = "current transaction is aborted, commands ignored until end of transaction block";
    SqlError::new(states::IN_FAILED_SQL_TRANSACTION, message)
}
