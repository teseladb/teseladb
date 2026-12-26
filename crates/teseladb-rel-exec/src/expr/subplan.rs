//! Subqueries inside an expression. Translated from executor/nodeSubplan.c of the reference (see NOTICE).

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Bitmapset, BoolExprType, Node, SubLinkType, SubPlan};

use super::compile::int_list;
use super::{Context, Env, Program, Projection};
use crate::hash::TupleTable;
use crate::lookup::{Site, hash_functions, operator_function, same_side_operators};
use crate::node::PlanNode;
use crate::rows::{bytes_of, hash_mem};
use crate::state::{EState, ParamExec, set_of};
use crate::typing::need;
use crate::volatile::plan_changes;

/// A subquery ready to run many times.
pub(super) struct SubRun {
    plan: Rc<SubPlan>,
    node: Rc<RefCell<PlanNode>>,
    params: Vec<i32>,
    set: Vec<i32>,
    /// The parameters that change before each time.
    given: Bitmapset,
    test: Option<Program>,
    hashed: Option<Hashed>,
    memo: Option<Memo>,
}

/// The value a subquery gave for each value of its parameters, while they fit. The reference runs it for every row.
struct Memo {
    /// The parameters it is given, in order, and those it takes from above, which hold for all that is kept.
    given: Vec<i32>,
    above: Bitmapset,
    /// How many times a parameter had changed when it was last looked at.
    looked: u64,
    values: HashMap<Vec<u8>, Option<Datum>>,
    used: usize,
    hits: u64,
}

/// What an entry of a memo takes besides its bytes.
const MEMO_ENTRY: usize = 64;

impl Memo {
    /// For a subquery that is one value, whose rows depend on nothing but its parameters.
    fn new(s: &mut Session, es: &EState, n: &SubPlan) -> SqlResult<Option<Memo>> {
        use SubLinkType as L;
        let one = matches!(n.sub_link_type, L::ExprSublink | L::ExistsSublink | L::ArraySublink);
        if !one || n.par_param.is_empty() {
            return Ok(None);
        }
        let plans = &es.stmt.subplans;
        let plan =
            plans.get((n.plan_id as usize).wrapping_sub(1)).and_then(|p| Some((p, p.plan()?)));
        let Some((node, plan)) = plan else { return Ok(None) };
        // One that its plan does not say it reads would not be looked at.
        if plan.ext_param.is_empty() || plan_changes(s, plans, node)? {
            return Ok(None);
        }
        Ok(Some(Memo {
            above: plan.ext_param.difference(&set_of(&n.par_param)),
            given: int_list(&n.par_param)?,
            looked: es.clock(),
            values: HashMap::default(),
            used: 0,
            hits: 0,
        }))
    }

    /// What it is looked for by, once what does not hold any more is gone.
    fn key(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Vec<u8>> {
        if !es.changed(self.looked, &self.above).is_empty() {
            self.values.clear();
            self.used = 0;
        }
        self.looked = es.clock();
        let values = self.given.iter().map(|id| es.param(s, *id)).collect::<SqlResult<_>>()?;
        Ok(bytes_of(&Row(values)))
    }

    /// Keeps a value if it fits; `false` once there is no more room and what is kept is seldom asked for.
    fn keep(&mut self, limit: usize, key: Vec<u8>, value: &Option<Datum>) -> bool {
        let of_value = if let Some(Datum::Bytes(bytes)) = value { bytes.len() } else { 0 };
        let more = MEMO_ENTRY + key.len() + of_value;
        if self.used + more > limit {
            return self.hits >= self.values.len() as u64;
        }
        self.used += more;
        self.values.insert(key, value.clone());
        true
    }
}

/// The rows of a subquery kept to look for equal ones.
struct Hashed {
    left: Projection,
    right: Projection,
    left_hash: Vec<Site>,
    /// The function that compares a value of the left with one of the right.
    cross: Vec<Site>,
    whole: TupleTable,
    /// The rows with some null; without them when a null result is the same as false.
    with_nulls: Option<TupleTable>,
    /// When its rows were read. Another place of the statement can have the same subquery.
    built: Option<u64>,
}

fn too_many_rows() -> SqlError {
    SqlError::new(
        states::CARDINALITY_VIOLATION,
        "more than one row returned by a subquery used as an expression",
    )
}

/// The array of the values of the first column. An array of arrays has one more dimension.
fn array_of(s: &mut Session, values: &[Option<Datum>], column: Oid) -> SqlResult<Datum> {
    let info = s.type_info(column)?;
    // Only a true array is an element of an array of more dimensions.
    if info.element.is_valid() && info.layout.length == -1 && !info.array.is_valid() {
        if values.iter().any(Option::is_none) {
            return Err(SqlError::new(
                states::NULL_VALUE_NOT_ALLOWED,
                "cannot accumulate null arrays",
            ));
        }
        let layout = s.type_info(info.element)?.layout;
        for value in values.iter().flatten() {
            if Array::from_datum(value, layout)?.lengths.is_empty() {
                return Err(SqlError::new(
                    states::ARRAY_SUBSCRIPT_ERROR,
                    "cannot accumulate empty arrays",
                ));
            }
        }
        let mismatch = "cannot accumulate arrays of different dimensionality";
        return super::row::array_of_arrays(s, values, (info.element, layout), mismatch);
    }
    Array::vector(column, values.to_vec()).to_datum(info.layout)
}

impl SubRun {
    pub fn new(s: &mut Session, env: &Env<'_>, n: &SubPlan) -> SqlResult<SubRun> {
        if n.sub_link_type == SubLinkType::CteSublink {
            return Err(SqlError::internal("CTE subplans should not be executed via ExecSubPlan"));
        }
        let set = int_list(&n.set_param)?;
        if !set.is_empty() && n.sub_link_type != SubLinkType::MultiexprSublink {
            return Err(SqlError::internal("cannot set parent params from subquery"));
        }
        Ok(SubRun {
            node: env.es.subplan(n.plan_id)?,
            params: int_list(&n.param_ids)?,
            set,
            given: set_of(&n.par_param),
            test: Program::option(s, env, n.testexpr.as_ref())?,
            hashed: if n.use_hash_table { Some(Hashed::new(s, env, n)?) } else { None },
            memo: Memo::new(s, env.es, n)?,
            plan: Rc::new(n.clone()),
        })
    }

    /// The value of the subquery for the rows of the context.
    pub fn run(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<Option<Datum>> {
        s.check()?;
        match &mut self.hashed {
            Some(hashed) => hashed.run(s, cx, &self.node, &self.params),
            None => self.recall(s, cx),
        }
    }

    /// The value it gave for the same parameters, or a new one.
    fn recall(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<Option<Datum>> {
        let es = cx.es;
        // A second look at a changed row reads other rows, and what a statement calls may change what a function reads.
        let holds = es.recheck.borrow().is_none() && !es.calls_out.get();
        let Some(memo) = self.memo.as_mut().filter(|_| holds) else { return self.scan(s, cx) };
        let key = memo.key(s, es)?;
        if let Some(value) = memo.values.get(&key) {
            memo.hits += 1;
            return Ok(value.clone());
        }
        let value = self.scan(s, cx)?;
        let limit = hash_mem(s);
        if self.memo.as_mut().is_some_and(|memo| !memo.keep(limit, key, &value)) {
            self.memo = None;
        }
        Ok(value)
    }

    fn scan(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<Option<Datum>> {
        use SubLinkType as L;
        let es = cx.es;
        let kind = self.plan.sub_link_type;
        let mut node = self.node.borrow_mut();
        node.refresh(s, es, &self.given)?;
        let mut result = match kind {
            L::AllSublink => Some(true.into()),
            L::ExprSublink | L::RowcompareSublink => None,
            _ => Some(false.into()),
        };
        let mut found = false;
        let mut values = Vec::new();
        while let Some(slot) = node.next(s, es, Direction::Forward)? {
            if kind == L::ExistsSublink {
                return Ok(Some(true.into()));
            }
            if kind == L::ArraySublink {
                values.push(slot.get(1).cloned());
                continue;
            }
            if found && matches!(kind, L::ExprSublink | L::MultiexprSublink | L::RowcompareSublink)
            {
                return Err(too_many_rows());
            }
            found = true;
            match kind {
                L::ExprSublink => {
                    result = slot.get(1).cloned();
                    continue;
                }
                L::MultiexprSublink => {
                    set_columns(es, &self.set, &slot.row)?;
                    continue;
                }
                _ => set_columns(es, &self.params, &slot.row)?,
            }
            let test = self
                .test
                .as_mut()
                .ok_or_else(|| SqlError::internal("a subquery lacks its comparison"))?;
            let met = test.eval(s, cx)?;
            match (&met, kind) {
                (_, L::RowcompareSublink) | (None, _) => result = met,
                (Some(value), L::AnySublink) if value.as_bool()? => return Ok(met),
                (Some(value), L::AllSublink) if !value.as_bool()? => return Ok(met),
                _ => {}
            }
        }
        if kind == L::ArraySublink {
            return array_of(s, &values, self.plan.first_col_type).map(Some);
        }
        if kind == L::MultiexprSublink && !found {
            set_columns(es, &self.set, &Row::default())?;
        }
        Ok(result)
    }
}

fn set_columns(es: &EState, params: &[i32], row: &Row) -> SqlResult<()> {
    for (i, id) in params.iter().enumerate() {
        es.set_param(*id, ParamExec::Value(row.0.get(i).cloned().flatten()))?;
    }
    Ok(())
}

impl Hashed {
    fn new(s: &mut Session, env: &Env<'_>, n: &SubPlan) -> SqlResult<Hashed> {
        if !n.par_param.is_empty() || !n.args.is_empty() {
            return Err(SqlError::internal("hashed subplan with direct correlation not supported"));
        }
        let test = need(n.testexpr.as_ref())?;
        let operators = match test {
            Node::OpExpr(_) => std::slice::from_ref(test),
            Node::BoolExpr(b) if b.boolop == BoolExprType::AndExpr => &b.args[..],
            other => {
                let tag = other.tag();
                return Err(SqlError::internal(format!("unrecognized testexpr type: {tag}")));
            }
        };
        let (mut left, mut right) = (Vec::new(), Vec::new());
        let (mut left_hash, mut right_hash) = (Vec::new(), Vec::new());
        let (mut cross, mut equal) = (Vec::new(), Vec::new());
        for operator in operators {
            let Node::OpExpr(operator) = operator else {
                return Err(SqlError::internal("a hashed subplan compares without an operator"));
            };
            let [a, b] = &operator.args[..] else {
                return Err(SqlError::internal("an operator of a hashed subplan lacks a side"));
            };
            left.push(a);
            right.push(b);
            let collation = operator.inputcollid;
            cross.push(Site::new(s, operator.opfuncid, collation)?);
            let (_, same) = same_side_operators(s, operator.opno)?;
            let same = operator_function(s, same)?;
            equal.push(Site::new(s, same, collation)?);
            let (l, r) = hash_functions(s, operator.opno)?;
            left_hash.push(Site::new(s, l, collation)?);
            right_hash.push(Site::new(s, r, collation)?);
        }
        let columns: Vec<i16> = (1..=left.len() as i16).collect();
        let with_nulls = if n.unknown_eq_false {
            None
        } else {
            let hash = copies(s, &right_hash)?;
            let equal = copies(s, &equal)?;
            Some(TupleTable::with(s, columns.clone(), hash, equal, SOME_ROWS, 0))
        };
        Ok(Hashed {
            left: Projection::of(s, env, &left)?,
            right: Projection::of(s, env, &right)?,
            left_hash,
            cross,
            whole: TupleTable::with(s, columns, right_hash, equal, SOME_ROWS, 0),
            with_nulls,
            built: None,
        })
    }

    fn build(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        node: &mut PlanNode,
        params: &[i32],
    ) -> SqlResult<()> {
        self.whole.clear();
        if let Some(table) = &mut self.with_nulls {
            table.clear();
        }
        node.refresh(s, es, &Bitmapset::new())?;
        let read = es.clock();
        while let Some(slot) = node.next(s, es, Direction::Forward)? {
            set_columns(es, params, &slot.row)?;
            let row = self.right.row(s, &Context::new(es))?;
            if row.0.iter().all(Option::is_some) {
                self.whole.insert(s, &row)?;
            } else if let Some(table) = &mut self.with_nulls {
                table.insert(s, &row)?;
            }
        }
        self.built = Some(read);
        Ok(())
    }

    fn run(
        &mut self,
        s: &mut Session,
        cx: &Context<'_>,
        node: &RefCell<PlanNode>,
        params: &[i32],
    ) -> SqlResult<Option<Datum>> {
        {
            let mut node = node.borrow_mut();
            if self.built.is_none_or(|read| node.changed_after(cx.es, read)) {
                self.build(s, cx.es, &mut node, params)?;
            }
        }
        let some_nulls = self.with_nulls.as_ref().is_some_and(|t| !t.is_empty());
        if self.whole.is_empty() && !some_nulls {
            return Ok(Some(false.into()));
        }
        let row = self.left.row(s, cx)?;
        let nulls = row.0.iter().filter(|v| v.is_none()).count();
        if nulls == 0 {
            if self.whole.find(s, &row, &mut self.left_hash, &mut self.cross)?.is_some() {
                return Ok(Some(true.into()));
            }
        } else if self.with_nulls.is_none() {
            return Ok(Some(false.into()));
        } else if nulls == row.0.len() {
            return Ok(None);
        }
        // A row that is not known to be different makes the result unknown.
        if let Some(table) = &self.with_nulls
            && partial_match(s, table, &row, &mut self.cross)?
        {
            return Ok(None);
        }
        if nulls > 0 && partial_match(s, &self.whole, &row, &mut self.cross)? {
            return Ok(None);
        }
        Ok(Some(false.into()))
    }
}

/// The rows a table starts with room for.
const SOME_ROWS: f64 = 256.0;

fn copies(s: &mut Session, sites: &[Site]) -> SqlResult<Vec<Site>> {
    sites.iter().map(|site| Site::new(s, site.info.oid, site.collation)).collect()
}

/// Whether some row of the table has no column that is known to differ.
fn partial_match(
    s: &mut Session,
    table: &TupleTable,
    row: &Row,
    equal: &mut [Site],
) -> SqlResult<bool> {
    'rows: for other in table.rows() {
        s.check()?;
        for ((a, b), equal) in row.0.iter().zip(&other.0).zip(&mut *equal) {
            if a.is_some() && b.is_some() && !equal.test(s, &[a.clone(), b.clone()])? {
                continue 'rows;
            }
        }
        return Ok(true);
    }
    Ok(false)
}

/// Runs a subquery that gives its values once, and gives them to its parameters.
pub(crate) fn run_init_plan(s: &mut Session, es: &Rc<EState>, plan: &SubPlan) -> SqlResult<()> {
    use SubLinkType as L;
    let kind = plan.sub_link_type;
    match kind {
        L::AnySublink | L::AllSublink => {
            return Err(SqlError::internal("ANY/ALL subselect unsupported as initplan"));
        }
        L::CteSublink => {
            return Err(SqlError::internal(
                "CTE subplans should not be executed via ExecSetParamPlan",
            ));
        }
        _ if !plan.par_param.is_empty() || !plan.args.is_empty() => {
            return Err(SqlError::internal(
                "correlated subplans should not be executed via ExecSetParamPlan",
            ));
        }
        _ => {}
    }
    let set = int_list(&plan.set_param)?;
    let node = es.subplan(plan.plan_id)?;
    let mut node = node.borrow_mut();
    node.refresh(s, es, &Bitmapset::new())?;
    let mut found: Option<Row> = None;
    let mut values = Vec::new();
    while let Some(slot) = node.next(s, es, Direction::Forward)? {
        match kind {
            L::ExistsSublink => {
                found = Some(Row(vec![Some(true.into())]));
                break;
            }
            L::ArraySublink => values.push(slot.get(1).cloned()),
            _ if found.is_some() => return Err(too_many_rows()),
            _ => found = Some(slot.row.clone()),
        }
    }
    let row = match kind {
        L::ArraySublink => Row(vec![Some(array_of(s, &values, plan.first_col_type)?)]),
        L::ExistsSublink => found.unwrap_or_else(|| Row(vec![Some(false.into())])),
        _ => found.unwrap_or_default(),
    };
    set_columns(es, &set, &row)
}
