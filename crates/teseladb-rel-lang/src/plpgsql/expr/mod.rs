//! Translated from src/pl/plpgsql/src/pl_exec.c of the reference (see NOTICE): the plans of the expressions and of the
//! statements of SQL of a function.

pub mod hooks;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::rc::Rc;

use teseladb_rel_catalog::dependency::is_pinned;
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::services::SpiPlan;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::{CommandTag, ParseContext, RawParseMode, in_statement};
use teseladb_rel_nodes::pipeline::{ParamTypes, Params, Pipeline};
use teseladb_rel_nodes::{CmdType, Node, ParamKind, Query, RawStmt, SelectStmt, Var};
use teseladb_rel_nodes::{Flow, Visit, Visitor, VisitorMut};
use teseladb_rel_plan::cache::Stamp;

use self::hooks::{SlotType, Variables};
use super::ast::{Expr, Function};
use crate::types::Arguments;

/// What a text of SQL does, as far as its first look says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kind {
    /// It has no statement.
    pub empty: bool,
    /// It inserts, updates, deletes or merges.
    pub changes: bool,
    /// It is `SELECT INTO`, which makes a table.
    pub makes_table: bool,
    /// It is `CREATE TABLE AS`, whose tag is that of a `SELECT` though it gives no rows.
    pub creates_table: bool,
    /// It copies to or from the client.
    pub copies: bool,
    /// It is about transactions.
    pub transaction: bool,
    /// The tag of a statement that gives no rows, when it is known before it runs.
    pub no_rows: Option<&'static str>,
}

fn is_select_into(select: &SelectStmt) -> bool {
    match &select.larg {
        Some(left) => is_select_into(left),
        None => select.into_clause.is_some(),
    }
}

impl Kind {
    /// Looks at the statements of a text.
    pub fn of(s: &mut Session, statements: &[RawStmt]) -> Kind {
        let tag = s.slot::<CommandTag>().0;
        let mut kind = Kind { empty: statements.is_empty(), ..Kind::default() };
        for statement in statements.iter().filter_map(|r| r.stmt.as_ref()) {
            match statement {
                Node::InsertStmt(_)
                | Node::UpdateStmt(_)
                | Node::DeleteStmt(_)
                | Node::MergeStmt(_) => kind.changes = true,
                Node::SelectStmt(select) => kind.makes_table |= is_select_into(select),
                Node::CreateTableAsStmt(_) => kind.creates_table = true,
                Node::CopyStmt(copy) => kind.copies |= copy.filename.is_none(),
                Node::TransactionStmt(_) => kind.transaction = true,
                _ => {}
            }
            let gives_rows = match statement {
                Node::SelectStmt(select) => !is_select_into(select),
                Node::InsertStmt(n) => n.returning_clause.is_some(),
                Node::UpdateStmt(n) => n.returning_clause.is_some(),
                Node::DeleteStmt(n) => n.returning_clause.is_some(),
                Node::MergeStmt(n) => n.returning_clause.is_some(),
                Node::CreateTableAsStmt(_) | Node::CopyStmt(_) | Node::TransactionStmt(_) => false,
                _ => true,
            };
            if !gives_rows && kind.no_rows.is_none() {
                let is_select = matches!(statement, Node::SelectStmt(_));
                kind.no_rows = Some(if is_select { "SELECT INTO" } else { tag(statement) });
            }
        }
        kind
    }
}

/// An expression that is evaluated without a query.
#[derive(Debug)]
pub struct Simple {
    /// The expression.
    pub node: Node,
    /// The variables it reads, which are its columns in this order, and their types. The variable it is assigned to is not
    /// one of them.
    pub reads: Vec<(usize, Oid)>,
    /// Its type.
    pub type_oid: Oid,
    /// The modifier of its type.
    pub type_mod: i32,
    /// Whether it can read what the function has changed.
    pub mutable: bool,
    /// Whether nothing it uses can change: it is made of the initial functions and types.
    pub fixed: bool,
    /// The start of the transaction in which it is being evaluated. One that calls its own function, or that failed in
    /// this transaction, runs as a statement, which the context of its errors shows.
    in_use: Cell<Option<i64>>,
}

impl Simple {
    /// Evaluates it, unless it is already in use.
    pub fn enter<T>(
        &self,
        s: &mut Session,
        evaluate: impl FnOnce(&mut Session) -> SqlResult<T>,
    ) -> SqlResult<Option<T>> {
        let now = Some(s.env().transaction_start());
        if self.in_use.replace(now) == now {
            return Ok(None);
        }
        let value = evaluate(s)?;
        self.in_use.set(None);
        Ok(Some(value))
    }
}

/// A text ready to run.
pub struct Prepared {
    /// What it was made with.
    made: Stamp,
    /// The variables it uses, in order.
    pub used: Vec<usize>,
    /// The type of each one.
    pub types: Vec<Oid>,
    /// What it does.
    pub kind: Kind,
    /// The variables that get the results of a procedure.
    pub outputs: Option<Vec<usize>>,
    /// Itself, when it is a simple expression.
    pub simple: Option<Simple>,
    /// Its plan. A simple expression has one only if it has run as a statement.
    plan: OnceCell<SpiPlan>,
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Prepared({:?}, uses {:?})", self.kind, self.used)
    }
}

/// The plan of an expression, made the first time it runs.
#[derive(Debug, Default)]
pub struct PlanCell(pub RefCell<Option<Rc<Prepared>>>);

/// The plan a text has, if it is still good.
pub fn current(s: &mut Session, expr: &Expr) -> SqlResult<Option<Rc<Prepared>>> {
    let Some(plan) = expr.plan.0.borrow().clone() else { return Ok(None) };
    let is_fixed = plan.simple.as_ref().is_some_and(|s| s.fixed) && plan.plan().is_none();
    // The plan of a statement looks at the policies of the rows by itself.
    let is_good =
        if is_fixed { plan.made.has_same_names(s)? } else { plan.made.is_current(s, false)? };
    Ok(is_good.then_some(plan))
}

fn declared(types: &[SlotType]) -> Vec<Oid> {
    types.iter().map(|t| t.as_ref().map_or(Oid::INVALID, |t| t.0)).collect()
}

/// How the names of a text are read.
fn context_of(
    function: &Rc<Function>,
    expr: &Expr,
    types: Vec<SlotType>,
) -> (Rc<Variables>, ParseContext) {
    let variables = Rc::new(Variables {
        function: function.clone(),
        text: expr.text.to_string(),
        names: expr.names.clone(),
        types,
        used: RefCell::default(),
    });
    let hooks = variables.clone();
    (variables, ParseContext { mode: expr.mode, hooks: Some(hooks) })
}

impl Prepared {
    /// The plan of the text as a statement, if it has been made.
    pub fn plan(&self) -> Option<&SpiPlan> {
        self.plan.get()
    }

    /// Makes the plan of a simple expression that runs as a statement.
    pub fn make_plan(
        &self,
        s: &mut Session,
        function: &Rc<Function>,
        expr: &Expr,
        types: Vec<SlotType>,
    ) -> SqlResult<SpiPlan> {
        let declared = declared(&types);
        let (_, context) = context_of(function, expr, types);
        let plan = context.scope(s, |s| s.spi().prepare(s, &expr.text, &declared))?;
        Ok(self.plan.get_or_init(|| plan).clone())
    }
}

/// Makes the plan of a text of a function whose variables have these types now.
pub fn prepare(
    s: &mut Session,
    function: &Rc<Function>,
    expr: &Expr,
    types: Vec<SlotType>,
) -> SqlResult<Rc<Prepared>> {
    let (text, mode) = (&*expr.text, expr.mode);
    let made = Stamp::now(s)?;
    let declared = declared(&types);
    let (variables, context) = context_of(function, expr, types);
    let (kind, outputs, simple, plan) = context.scope(s, |s| {
        let pipeline = *s.slot::<Pipeline>();
        let raw = (pipeline.parse)(s, text).map_err(|e| in_statement(e, text, mode))?;
        let kind = Kind::of(s, &raw);
        let first = first_look(s, &raw, text, &declared);
        let (call, simple) = first.map_err(|e| in_statement(e, text, mode))?;
        let outputs = call.map(|c| call_outputs(s, &c)).transpose()?;
        let simple = simple.and_then(|mut simple| {
            let mut found = Found(BTreeSet::new());
            let _ = simple.node.visit(&mut found);
            let read: Vec<usize> = found.0.into_iter().collect();
            by_column(&mut simple.node, &read)?;
            simple.reads = read.into_iter().map(|slot| (slot, declared[slot])).collect();
            Some(simple)
        });
        let plan = OnceCell::new();
        if simple.is_none() {
            let _ = plan.set(s.spi().prepare(s, text, &declared)?);
        }
        Ok((kind, outputs, simple, plan))
    })?;
    let used = variables.used();
    let types = used.iter().map(|u| declared[*u]).collect();
    let prepared = Rc::new(Prepared { made, used, types, kind, outputs, simple, plan });
    let before = expr.plan.0.borrow_mut().replace(prepared.clone());
    // The catalogs changed, not the expression: if it was in use, it goes on so.
    if let (Some(now), Some(before)) =
        (&prepared.simple, before.as_ref().and_then(|b| b.simple.as_ref()))
    {
        now.in_use.set(before.in_use.get());
    }
    Ok(prepared)
}

type FirstLook = (Option<Query>, Option<Simple>);

/// Analyzes what the language has to know about before it runs: a simple expression and a `CALL`.
fn first_look(s: &mut Session, raw: &[RawStmt], text: &str, types: &[Oid]) -> SqlResult<FirstLook> {
    let [statement] = raw else { return Ok((None, None)) };
    let may_be_simple = match &statement.stmt {
        Some(Node::SelectStmt(select)) => looks_simple(select),
        Some(Node::PLAssignStmt(assign)) => assign.val.as_deref().is_some_and(looks_simple),
        Some(Node::CallStmt(_)) => false,
        _ => return Ok((None, None)),
    };
    let is_call = matches!(statement.stmt, Some(Node::CallStmt(_)));
    if !may_be_simple && !is_call {
        return Ok((None, None));
    }
    let pipeline = *s.slot::<Pipeline>();
    let mut params = ParamTypes { types: types.to_vec(), fixed: true };
    let query = (pipeline.analyze)(s, statement, text, &mut params)?;
    if is_call {
        return Ok((Some(query), None));
    }
    Ok((None, if is_simple(&query) { simple(s, query, types)? } else { None }))
}

fn looks_simple(select: &SelectStmt) -> bool {
    select.from_clause.is_empty()
        && select.where_clause.is_none()
        && select.values_lists.is_empty()
        && select.larg.is_none()
        && select.with_clause.is_none()
        && select.into_clause.is_none()
        && select.target_list.len() == 1
}

fn is_simple(query: &Query) -> bool {
    let from = query.jointree.as_deref();
    query.command_type == CmdType::CmdSelect
        && query.rtable.is_empty()
        && !(query.has_aggs || query.has_window_funcs || query.has_target_sr_fs)
        && !query.has_sub_links
        && query.cte_list.is_empty()
        && from.is_none_or(|f| f.fromlist.is_empty() && f.quals.is_none())
        && query.group_clause.is_empty()
        && query.grouping_sets.is_empty()
        && query.having_qual.is_none()
        && query.window_clause.is_empty()
        && query.distinct_clause.is_empty()
        && query.sort_clause.is_empty()
        && query.limit_offset.is_none()
        && query.limit_count.is_none()
        && query.set_operations.is_none()
        && query.target_list.len() == 1
}

/// Takes the expression out of the plan of its query.
fn simple(s: &mut Session, query: Query, types: &[Oid]) -> SqlResult<Option<Simple>> {
    let pipeline = *s.slot::<Pipeline>();
    // Before the planner puts the body of a function in the place of its call, which leaves no trace of the function.
    let fixed = query.target_list.iter().all(|target| match target {
        Node::TargetEntry(target) => target.expr.as_ref().is_some_and(is_fixed),
        _ => false,
    });
    let plan = Rc::new((pipeline.plan)(s, query, 0, None)?);
    let Some(expression) = plan.plan_tree.as_ref().and_then(expression_of) else {
        return Ok(None);
    };
    let node = expression.clone();
    let params: Params = types.iter().map(|t| (*t, None)).collect();
    // The columns of the plan say the type of the expression.
    let mut execution = (pipeline.execute)(s, plan, params)?;
    let desc = execution.desc();
    execution.finish(s)?;
    let [column] = &desc.attributes[..] else { return Ok(None) };
    let mutable = is_mutable(s, &node)?;
    let (type_oid, type_mod) = (column.type_oid, column.type_mod);
    let reads = Vec::new();
    Ok(Some(Simple { node, reads, type_oid, type_mod, mutable, fixed, in_use: Cell::new(None) }))
}

fn expression_of(node: &Node) -> Option<&Node> {
    let plan = node.plan()?;
    let [Node::TargetEntry(target)] = &plan.targetlist[..] else { return None };
    let expression = target.expr.as_ref()?;
    if !plan.qual.is_empty() || !plan.init_plan.is_empty() {
        return None;
    }
    match node {
        Node::ResultPlan(result) if result.resconstantqual.is_none() && plan.lefttree.is_none() => {
            Some(expression)
        }
        Node::Gather(_) | Node::Material(_) if matches!(expression, Node::Const(_)) => {
            Some(expression)
        }
        Node::Gather(_) | Node::Material(_) => expression_of(plan.lefttree.as_ref()?),
        _ => None,
    }
}

/// The functions an expression calls, and whether it has something else whose value can change.
#[derive(Default)]
struct Calls {
    functions: BTreeSet<Oid>,
    unknown: bool,
}

impl Visitor for Calls {
    fn node(&mut self, node: &Node) -> Flow {
        match node {
            Node::FuncExpr(e) => {
                self.functions.insert(e.funcid);
            }
            Node::OpExpr(e) => {
                self.functions.insert(e.opfuncid);
            }
            Node::DistinctExpr(e) => {
                self.functions.insert(e.opfuncid);
            }
            Node::NullIfExpr(e) => {
                self.functions.insert(e.opfuncid);
            }
            Node::ScalarArrayOpExpr(e) => {
                self.functions.insert(e.opfuncid);
            }
            Node::Const(_)
            | Node::Param(_)
            | Node::Var(_)
            | Node::RelabelType(_)
            | Node::CollateExpr(_)
            | Node::BoolExpr(_)
            | Node::CaseExpr(_)
            | Node::CaseWhen(_)
            | Node::CaseTestExpr(_)
            | Node::CoalesceExpr(_)
            | Node::NullTest(_)
            | Node::BooleanTest(_)
            | Node::ArrayExpr(_)
            | Node::RowExpr(_)
            | Node::FieldSelect(_)
            | Node::SubscriptingRef(_)
            | Node::CoerceToDomain(_) => {}
            _ => {
                self.unknown = true;
                return ControlFlow::Break(());
            }
        }
        node.visit_children(self)
    }
}

/// Whether the value of an expression can change between two statements. A kind of expression not known here can: that only
/// costs a snapshot.
fn is_mutable(s: &mut Session, node: &Node) -> SqlResult<bool> {
    let mut calls = Calls::default();
    let _ = node.visit(&mut calls);
    if calls.unknown {
        return Ok(true);
    }
    for function in calls.functions {
        let row = s.need(CacheId::Procoid, &[function.into()])?;
        if row.char(pg_proc::PROVOLATILE)? != pg_proc::PROVOLATILE_IMMUTABLE {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Looks for something in an expression that a command can change or drop.
struct Changing;

impl Visitor for Changing {
    fn node(&mut self, node: &Node) -> Flow {
        let function = |oid| is_pinned(pg_proc::PROCEDURE_RELATION_ID, oid);
        let of = |oid| is_pinned(pg_type::TYPE_RELATION_ID, oid);
        let is_fixed = match node {
            Node::FuncExpr(e) => function(e.funcid) && of(e.funcresulttype),
            Node::OpExpr(e) => function(e.opfuncid) && of(e.opresulttype),
            Node::DistinctExpr(e) => function(e.opfuncid),
            Node::NullIfExpr(e) => function(e.opfuncid) && of(e.opresulttype),
            Node::ScalarArrayOpExpr(e) => function(e.opfuncid),
            // The value of one of these is an object.
            Node::Const(e) => of(e.consttype) && e.consttype != pg_type::REGCLASSOID,
            Node::RelabelType(e) => of(e.resulttype),
            Node::CaseExpr(e) => of(e.casetype),
            Node::CoalesceExpr(e) => of(e.coalescetype),
            Node::ArrayExpr(e) => of(e.array_typeid),
            Node::Param(_)
            | Node::BoolExpr(_)
            | Node::CaseWhen(_)
            | Node::CaseTestExpr(_)
            | Node::NullTest(_)
            | Node::BooleanTest(_) => true,
            _ => false,
        };
        if is_fixed { node.visit_children(self) } else { ControlFlow::Break(()) }
    }
}

fn is_fixed(node: &Node) -> bool {
    node.visit(&mut Changing).is_continue()
}

/// The variables of an expression.
struct Found(BTreeSet<usize>);

impl Visitor for Found {
    fn node(&mut self, node: &Node) -> Flow {
        if let Node::Param(p) = node
            && p.paramkind == ParamKind::ParamExtern
            && let Ok(number) = usize::try_from(p.paramid - 1)
        {
            self.0.insert(number);
        }
        node.visit_children(self)
    }
}

struct ByColumn<'a> {
    used: &'a [usize],
    missing: bool,
}

impl VisitorMut for ByColumn<'_> {
    fn node(&mut self, node: &mut Node) -> Flow {
        if let Node::Param(p) = node
            && p.paramkind == ParamKind::ParamExtern
        {
            let place = self.used.iter().position(|u| *u as i32 + 1 == p.paramid);
            let Some(varattno) = place.and_then(|p| i16::try_from(p + 1).ok()) else {
                self.missing = true;
                return ControlFlow::Break(());
            };
            *node = Node::Var(Box::new(Var {
                varno: 1,
                varattno,
                vartype: p.paramtype,
                vartypmod: p.paramtypmod,
                varcollid: p.paramcollid,
                location: p.location,
                ..Var::default()
            }));
            return ControlFlow::Continue(());
        }
        node.visit_children_mut(self)
    }
}

/// Puts the columns of the row of the variables used in the place of the parameters.
pub(crate) fn by_column(node: &mut Node, used: &[usize]) -> Option<()> {
    let mut change = ByColumn { used, missing: false };
    let _ = node.visit_mut(&mut change);
    (!change.missing).then_some(())
}

/// The variables that get the results of a `CALL`.
fn call_outputs(s: &mut Session, query: &Query) -> SqlResult<Vec<usize>> {
    let not_a_call = || SqlError::internal("query for CALL statement is not a CallStmt");
    let Some(Node::CallStmt(call)) = &query.utility_stmt else { return Err(not_a_call()) };
    let function = call.funcexpr.as_ref().ok_or_else(not_a_call)?.funcid;
    let row = s.need(CacheId::Procoid, &[function.into()])?;
    let arguments = Arguments::of(&row)?;
    let results = |i: &usize| {
        matches!(arguments.modes[*i], pg_proc::PROARGMODE_INOUT | pg_proc::PROARGMODE_OUT)
    };
    let mut slots = Vec::new();
    for (i, given) in (0..arguments.types.len()).filter(results).zip(&call.outargs) {
        match given {
            Node::Param(p) if p.paramid > 0 => slots.push(p.paramid as usize - 1),
            _ => {
                let name = &arguments.names[i];
                let which =
                    if name.is_empty() { (i + 1).to_string() } else { format!("\"{name}\"") };
                let message = format!(
                    "procedure parameter {which} is an output parameter but corresponding argument is not writable"
                );
                return Err(SqlError::new(states::SYNTAX_ERROR, message));
            }
        }
    }
    Ok(slots)
}

/// Prepares a text worked out while the function runs, whose parameters are `$1`, `$2`…
pub fn prepare_dynamic(s: &mut Session, text: &str, types: &[Oid]) -> SqlResult<(Kind, SpiPlan)> {
    ParseContext::default().scope(s, |s| {
        let mode = RawParseMode::Default;
        let parse = s.slot::<Pipeline>().parse;
        let raw = parse(s, text).map_err(|e| in_statement(e, text, mode))?;
        let kind = Kind::of(s, &raw);
        Ok((kind, s.spi().prepare(s, text, types)?))
    })
}
