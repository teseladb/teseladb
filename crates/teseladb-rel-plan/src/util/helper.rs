//! Translated from nodes/supportnodes.h of the reference (see NOTICE) and from the calls to `prosupport` of its planner: what
//! is asked of the function that helps to plan another, and how it answers.
//!
//! The helpers of the catalogs are known by their identifier and the planner answers for them where it asks, with no call.
//! One that a user attached to a function with `SUPPORT` is called, with an [`Asked`] as its context.

use teseladb_rel_core::ids::{CacheId, pg_language, pg_proc};
use teseladb_rel_core::index_support::{self, PLACEHOLDER};
use teseladb_rel_core::{Datum, FnCall, Oid, Row, Session, SqlResult};
use teseladb_rel_nodes::{
    Aggref, FuncExpr, Node, Query, RangeTblFunction, WindowClause, WindowFunc,
};

use super::catalog::function_row;
use super::cost::QualCost;
use super::support::{Monotonic, best_frame, monotonic};
use crate::info::rel::IndexOptInfo;
use crate::info::{Planner, RootId, State};
use crate::selfuncs::EstimateArgs;

/// The function that helps to plan another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Helper {
    /// One of the catalogs, by its identifier there.
    Ours(Oid),
    /// One of a library, which is called.
    Called(Oid),
}

impl Helper {
    /// The helper of a function, if it has one.
    pub fn of(s: &mut Session, function: Oid) -> SqlResult<Option<Helper>> {
        let row = function_row(s, function)?;
        Helper::of_row(s, &row)
    }

    /// The same from the row of the function.
    pub fn of_row(s: &mut Session, row: &Row) -> SqlResult<Option<Helper>> {
        let helper = row.oid(pg_proc::PROSUPPORT)?;
        if !helper.is_valid() {
            return Ok(None);
        }
        if helper < Oid::FIRST_NORMAL {
            return Ok(Some(Helper::Ours(helper)));
        }
        let row = function_row(s, helper)?;
        if row.oid(pg_proc::PROLANG)? != pg_language::INTERNALLANGUAGE_ID {
            return Ok(Some(Helper::Called(helper)));
        }
        // Another name for one of the catalogs.
        let source = row.str(pg_proc::PROSRC)?;
        for known in s.catalog().list(s, CacheId::Procnameargsnsp, &[source.into()])? {
            let oid = known.oid(pg_proc::OID)?;
            if oid < Oid::FIRST_NORMAL && known.str(pg_proc::PROSRC)? == source {
                return Ok(Some(Helper::Ours(oid)));
            }
        }
        Ok(Some(Helper::Called(helper)))
    }
}

/// `SupportRequestWFuncMonotonic`: whether what a function of a window gives goes only one way.
pub fn goes(
    p: &mut Planner<'_>,
    function: &WindowFunc,
    window: &WindowClause,
) -> SqlResult<Monotonic> {
    Ok(match Helper::of(p.s, function.winfnoid)? {
        Some(Helper::Ours(helper)) => monotonic(helper, function, window),
        Some(Helper::Called(helper)) => {
            let request = Request::Monotonic(function.clone().into(), window.clone().into());
            match ask(p.s, Some(p.st), helper, request)? {
                Some(Answer::Monotonic(goes)) => goes,
                _ => Monotonic::default(),
            }
        }
        None => Monotonic::default(),
    })
}

/// `SupportRequestOptimizeWindowClause`: the cheapest frame with which a function gives the same.
pub fn frame(
    p: &mut Planner<'_>,
    function: &WindowFunc,
    window: &WindowClause,
) -> SqlResult<Option<i32>> {
    Ok(match Helper::of(p.s, function.winfnoid)? {
        Some(Helper::Ours(helper)) => best_frame(helper),
        Some(Helper::Called(helper)) => {
            let request = Request::Frame(function.clone().into(), window.clone().into());
            match ask(p.s, Some(p.st), helper, request)? {
                Some(Answer::Frame(frame)) => Some(frame),
                _ => None,
            }
        }
        None => None,
    })
}

/// What is asked.
#[derive(Clone, Debug)]
pub enum Request {
    /// Another expression that gives the same as a call whose arguments are ready.
    Simplify(Box<FuncExpr>),
    /// Another expression that gives the same as an aggregate.
    SimplifyAggref(Box<Aggref>),
    /// The query that takes the place of a call in the `FROM`. Its parameters are the arguments of the call.
    InlineInFrom(Box<RangeTblFunction>),
    /// What part of the rows a call that gives a boolean keeps.
    Selectivity {
        /// The function.
        function: Oid,
        /// Its arguments, without an operator.
        args: EstimateArgs,
        /// Whether it is a condition of a join.
        is_join: bool,
    },
    /// What a call costs.
    Cost {
        /// The function.
        function: Oid,
        /// The expression that calls it, if there is one.
        node: Option<Node>,
    },
    /// How many rows a call gives.
    Rows {
        /// The level of the query.
        root: RootId,
        /// The function.
        function: Oid,
        /// The expression that calls it.
        node: Node,
    },
    /// The conditions of an index that a call gives.
    IndexCondition {
        /// The level of the query.
        root: RootId,
        /// The function.
        function: Oid,
        /// The arguments of the call.
        args: Vec<Node>,
        /// The place of the one that is the column of the index.
        place: usize,
        /// The index.
        index: Box<IndexOptInfo>,
        /// The place of the column.
        column: usize,
    },
    /// Whether what a function of a window gives goes only one way.
    Monotonic(Box<WindowFunc>, Box<WindowClause>),
    /// The cheapest frame that gives the same.
    Frame(Box<WindowFunc>, Box<WindowClause>),
}

/// What is answered. One of another request than the one made counts as no answer.
#[derive(Clone, Debug)]
pub enum Answer {
    /// To `Simplify` and `SimplifyAggref`.
    Expression(Node),
    /// To `InlineInFrom`.
    Query(Box<Query>),
    /// To `Selectivity`.
    Selectivity(f64),
    /// To `Cost`.
    Cost(QualCost),
    /// To `Rows`.
    Rows(f64),
    /// To `IndexCondition`.
    Conditions {
        /// The conditions.
        quals: Vec<Node>,
        /// Whether they let through rows that the call does not, so that it has to be tried too.
        lossy: bool,
    },
    /// To `Monotonic`.
    Monotonic(Monotonic),
    /// To `Frame`.
    Frame(i32),
}

/// What travels to the function.
struct Asked {
    /// What the planner knows, lent for the call. Empty when the request is made of an expression alone.
    state: State,
    request: Request,
    answer: Option<Answer>,
}

/// Asks a helper that is called. `state` is lent to it.
pub fn ask(
    s: &mut Session,
    state: Option<&mut State>,
    helper: Oid,
    request: Request,
) -> SqlResult<Option<Answer>> {
    let mut own = State::default();
    let state = state.unwrap_or(&mut own);
    let asked = Asked { state: std::mem::take(state), request, answer: None };
    let args = [Some(PLACEHOLDER)];
    let (_, asked) = index_support::call(s, helper, Oid::INVALID, &args, &None, asked)?;
    *state = asked.state;
    Ok(asked.answer)
}

/// For a function that helps: works out its answer. A call from anywhere but the planner gets a null.
pub fn answer(
    s: &mut Session,
    call: &FnCall<'_>,
    run: impl FnOnce(&mut Session, &mut State, &Request) -> SqlResult<Option<Answer>>,
) -> SqlResult<Option<Datum>> {
    if let Ok(support) = index_support::context::<Asked>(call) {
        let mut asked = support.set();
        let Asked { state, request, answer } = &mut *asked;
        *answer = run(s, state, request)?;
    }
    Ok(None)
}
