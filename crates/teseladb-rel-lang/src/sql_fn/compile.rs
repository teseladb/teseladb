//! Translated from src/backend/executor/functions.c and src/backend/utils/cache/funccache.c of the reference (see NOTICE):
//! the text of a function made ready to run, a statement at a time, when each one is going to run. A statement can use
//! what the ones before it define.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::result_type::{CallTypes, ResultType, result_type};
use teseladb_rel_core::{HashMap, Oid, Row, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::hooks::{CommandTag, ParseContext};
use teseladb_rel_nodes::pipeline::{ParamTypes, Params, Pipeline};
use teseladb_rel_nodes::{
    CmdType, Node, PlannedStmt, PlannedStmtOrigin, Query, RawStmt, from_text,
};
use teseladb_rel_parse::rewrite::acquire_rewrite_locks;
use teseladb_rel_plan::cache::{Choice, Stamp, is_for_role, is_transient, locks};

use super::names::ParseInfo;
use super::retval::{Expected, check_retval, check_statement, no_result};

/// The plans of a function: they run without going back, and can use other processes.
const CURSOR_OPTIONS: i32 = 0x0004 | 0x0800;

/// The statements of a function.
#[derive(Debug)]
pub enum Source {
    /// Read from its text.
    Raw(Vec<RawStmt>),
    /// Kept analyzed (`prosqlbody`).
    Analyzed(Vec<Query>),
}

impl Source {
    /// How many there are.
    pub fn count(&self) -> usize {
        match self {
            Source::Raw(list) => list.len(),
            Source::Analyzed(list) => list.len(),
        }
    }
}

/// The plans of the queries that the rules make of a statement.
pub type Plans = Vec<Rc<PlannedStmt>>;

/// A statement with its names resolved and its rules applied.
#[derive(Debug)]
struct Prepared {
    made: Stamp,
    /// Whether its queries have the policies of the rows of the role they were made for.
    by_role: bool,
    queries: Vec<Query>,
    /// The plans for any value of the arguments, with the role they were made for.
    generic: RefCell<Option<(Plans, Oid)>>,
    /// For the last one, whether its rows are those of the result.
    whole: bool,
}

/// A function ready to run.
#[derive(Debug)]
pub struct Function {
    /// Its names.
    pub info: Rc<ParseInfo>,
    /// What it gives back.
    pub expected: Expected,
    /// Whether it returns a set.
    pub returns_set: bool,
    /// Whether it only reads, at the snapshot of whoever calls it.
    pub read_only: bool,
    /// Its statements.
    pub source: Source,
    prepared: RefCell<Vec<Option<Rc<Prepared>>>>,
    /// For each statement, whether to plan it for the values of the arguments. It lasts when they are prepared again.
    choices: Vec<Choice>,
    whole: Cell<Option<bool>>,
}

/// How a function is called, which is a part of what it is compiled to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    function: Oid,
    arguments: Vec<Oid>,
    result: Oid,
    collation: Oid,
    columns: Option<RowShape>,
}

/// What two descriptions have in common when one can be used in place of the other (`equalRowTypes`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RowShape {
    type_oid: Oid,
    /// The version of its layout, which only a type with a name has.
    version: u64,
    columns: Vec<ColumnShape>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ColumnShape {
    name: Rc<str>,
    type_oid: Oid,
    type_mod: i32,
    collation: Oid,
    dropped: bool,
    /// The length and the alignment of the values a dropped column had.
    kept: Option<(i16, u8)>,
}

impl RowShape {
    fn of(desc: &TupleDesc) -> RowShape {
        let is_record = desc.type_oid == pg_type::RECORDOID;
        let columns = desc.attributes.iter().map(|a| ColumnShape {
            name: a.name.clone(),
            type_oid: a.type_oid,
            type_mod: a.type_mod,
            collation: a.collation,
            dropped: a.dropped,
            kept: a.kept.filter(|_| a.dropped).map(|k| (k.length, k.align)),
        });
        RowShape {
            type_oid: desc.type_oid,
            version: if is_record { 0 } else { desc.version(desc.len()) },
            columns: columns.collect(),
        }
    }
}

#[derive(Default)]
struct Compiled(HashMap<Key, (Rc<Row>, Rc<Function>)>);

/// A call: what a function needs to know to be compiled.
#[derive(Clone, Copy, Debug)]
pub struct Shape<'a> {
    /// The function.
    pub function: Oid,
    /// The types of the arguments and of the result.
    pub types: CallTypes<'a>,
    /// The columns the caller expects.
    pub columns: Option<&'a Rc<TupleDesc>>,
}

/// The function ready to run, compiled only if its definition is new. One that is running goes on with its own.
pub fn function(s: &mut Session, row: &Rc<Row>, shape: Shape<'_>) -> SqlResult<Rc<Function>> {
    let result = result_type(s, shape.function, Some(shape.types), shape.columns)?;
    let key = Key {
        function: shape.function,
        arguments: shape.types.args.to_vec(),
        result: shape.types.result,
        collation: shape.types.collation,
        columns: result.desc.as_deref().map(RowShape::of),
    };
    if let Some((from, function)) = s.slot::<Compiled>().0.get(&key)
        && (Rc::ptr_eq(from, row) || **from == **row)
    {
        return Ok(function.clone());
    }
    let function = Rc::new(compile(s, row, shape, result)?);
    s.slot::<Compiled>().0.insert(key, (row.clone(), function.clone()));
    Ok(function)
}

/// The statements a function keeps analyzed.
pub fn stored_body(row: &Row) -> SqlResult<Option<Vec<Query>>> {
    let Some(text) = row.get(pg_proc::PROSQLBODY) else { return Ok(None) };
    let wrong =
        |what: String| SqlError::internal(format!("the body of a function is wrong: {what}"));
    let tree: Node = from_text(text.as_str()?).map_err(|e| wrong(e.to_string()))?;
    // The body of `BEGIN ATOMIC` is a list with the list of its statements inside.
    let list = match tree {
        Node::List(mut outer) if !outer.is_empty() => match outer.swap_remove(0) {
            Node::List(inner) => inner,
            other => vec![other],
        },
        Node::List(_) => Vec::new(),
        one => vec![one],
    };
    let query = |node| match node {
        Node::Query(query) => Ok(*query),
        other => Err(wrong(other.tag().to_owned())),
    };
    list.into_iter().map(query).collect::<SqlResult<_>>().map(Some)
}

fn compile(
    s: &mut Session,
    row: &Row,
    shape: Shape<'_>,
    result: ResultType,
) -> SqlResult<Function> {
    let CallTypes { args, collation, .. } = shape.types;
    let info = ParseInfo::new(s, row, args, collation)?;
    let source = match stored_body(row)? {
        Some(queries) => Source::Analyzed(queries),
        None => {
            let parse = s.slot::<Pipeline>().parse;
            Source::Raw(ParseContext::default().scope(s, |s| parse(s, &info.text))?)
        }
    };
    if source.count() == 0 && result.oid != pg_type::VOIDOID {
        return Err(no_result(s, result.oid)?);
    }
    let count = source.count();
    Ok(Function {
        info: Rc::new(info),
        expected: Expected {
            oid: result.oid,
            desc: result.desc,
            kind: row.char(pg_proc::PROKIND)?,
        },
        returns_set: row.bool(pg_proc::PRORETSET)?,
        read_only: row.char(pg_proc::PROVOLATILE)? != pg_proc::PROVOLATILE_VOLATILE,
        source,
        prepared: RefCell::new(vec![None; count]),
        choices: vec![Choice::new(CURSOR_OPTIONS); count],
        whole: Cell::new(None),
    })
}

/// The queries a statement is, with its names resolved and its rules applied.
pub fn analyze_and_rewrite(
    s: &mut Session,
    info: &Rc<ParseInfo>,
    raw: &RawStmt,
) -> SqlResult<Vec<Query>> {
    let query = analyze(s, info, raw)?;
    rewrite(s, query)
}

/// A statement with its names resolved.
pub fn analyze(s: &mut Session, info: &Rc<ParseInfo>, raw: &RawStmt) -> SqlResult<Query> {
    let analyze = s.slot::<Pipeline>().analyze;
    let mut params = ParamTypes { types: Vec::new(), fixed: true };
    let context = ParseContext { hooks: Some(info.clone()), ..ParseContext::default() };
    context.scope(s, |s| analyze(s, raw, &info.text, &mut params))
}

/// The queries the rules make of one.
pub fn rewrite(s: &mut Session, query: Query) -> SqlResult<Vec<Query>> {
    if query.command_type == CmdType::CmdUtility {
        return Ok(vec![query]);
    }
    (s.slot::<Pipeline>().rewrite)(s, query)
}

/// The same for a statement that comes from a catalog, whose tables are locked first.
pub fn rewrite_stored(s: &mut Session, mut query: Query) -> SqlResult<Vec<Query>> {
    if query.command_type != CmdType::CmdUtility {
        acquire_rewrite_locks(s, &mut query, true, false)?;
    }
    rewrite(s, query)
}

fn plan(
    s: &mut Session,
    query: &Query,
    params: Option<&Params>,
    plan_origin: PlannedStmtOrigin,
) -> SqlResult<PlannedStmt> {
    if query.command_type == CmdType::CmdUtility {
        return Ok(PlannedStmt {
            command_type: CmdType::CmdUtility,
            query_id: query.query_id,
            plan_origin,
            can_set_tag: query.can_set_tag,
            utility_stmt: query.utility_stmt.clone(),
            stmt_location: query.stmt_location,
            stmt_len: query.stmt_len,
            ..PlannedStmt::default()
        });
    }
    let make = s.slot::<Pipeline>().plan;
    let plan = make(s, query.clone(), CURSOR_OPTIONS, params.cloned())?;
    Ok(PlannedStmt { plan_origin, ..plan })
}

/// Whether a plan writes nothing, not even a lock.
fn is_read_only(plan: &PlannedStmt) -> bool {
    plan.command_type == CmdType::CmdSelect && plan.row_marks.is_empty() && !plan.has_modifying_cte
}

/// The name of the command of a plan.
fn tag(s: &mut Session, plan: &PlannedStmt) -> &'static str {
    let of = s.slot::<CommandTag>().0;
    match plan.command_type {
        CmdType::CmdInsert => "INSERT",
        CmdType::CmdUpdate => "UPDATE",
        CmdType::CmdDelete => "DELETE",
        CmdType::CmdMerge => "MERGE",
        _ => of(&Node::PlannedStmt(Box::new(plan.clone()))),
    }
}

impl Function {
    /// The error of this function while it runs a statement, from 1, or before the first one.
    pub fn in_error(&self, error: SqlError, statement: usize) -> SqlError {
        in_text(error, &self.info.text).within(self.context(statement))
    }

    /// Its line of the context.
    pub fn context(&self, statement: usize) -> String {
        match statement {
            0 => startup(&self.info.name),
            n => format!("SQL function \"{}\" statement {n}", self.info.name),
        }
    }

    /// The plans to run a statement with some arguments, and whether the rows of the last one are those of the result. A
    /// procedure can get here just after its caller ended the transaction, when there is no snapshot, and analysis and
    /// planning read tables.
    pub fn plans(
        &self,
        s: &mut Session,
        place: usize,
        params: &Params,
    ) -> SqlResult<(Plans, bool)> {
        let txn = s.txn();
        if txn.active_snapshot(s).is_ok() {
            return self.choose(s, place, params);
        }
        let snapshot = txn.statement_snapshot(s)?;
        txn.push_snapshot(s, snapshot);
        let plans = self.choose(s, place, params);
        txn.pop_snapshot(s);
        plans
    }

    /// Plans for the values of the arguments, or for any value once that is not worse: `GetCachedPlan`.
    fn choose(&self, s: &mut Session, place: usize, params: &Params) -> SqlResult<(Plans, bool)> {
        let make = |s: &mut Session, prepared: &Prepared, params, origin| -> SqlResult<Plans> {
            prepared.queries.iter().map(|q| plan(s, q, params, origin).map(Rc::new)).collect()
        };
        let choice = &self.choices[place];
        let mut prepared = self.prepare(s, place)?;
        let is_planned = prepared.queries.iter().any(|q| q.command_type != CmdType::CmdUtility);
        if !choice.is_custom(s, !params.is_empty(), is_planned) {
            let user = s.user;
            let fits = |(plans, role): &(Plans, Oid)| is_for_role(plans, *role, user);
            let mut kept = prepared.generic.borrow().clone().filter(fits).map(|kept| kept.0);
            if let Some(plans) = &kept
                && !locks::hold(s, &locks::of_plans(plans), &prepared.made, prepared.by_role)?
            {
                prepared = self.prepare(s, place)?;
                kept = None;
            }
            let plans = match kept {
                Some(plans) => plans,
                None => {
                    let plans = make(s, &prepared, None, PlannedStmtOrigin::PlanStmtCacheGeneric)?;
                    choice.made_generic(&plans);
                    if !is_transient(&plans) {
                        prepared.generic.replace(Some((plans.clone(), user)));
                    }
                    plans
                }
            };
            // Now that its cost is known, it may be worse than one for the values.
            if !choice.is_custom(s, !params.is_empty(), is_planned) {
                choice.used_generic();
                return Ok((plans, prepared.whole));
            }
        }
        let plans = make(s, &prepared, Some(params), PlannedStmtOrigin::PlanStmtCacheCustom)?;
        choice.used_custom(s, &plans);
        Ok((plans, prepared.whole))
    }

    /// The queries of a statement, with their tables locked, made again if what they use has changed.
    fn prepare(&self, s: &mut Session, place: usize) -> SqlResult<Rc<Prepared>> {
        let known = self.prepared.borrow()[place].clone();
        if let Some(known) = known
            && known.made.is_current(s, known.by_role)?
            && locks::hold(s, &locks::of_queries(&known.queries), &known.made, known.by_role)?
        {
            return Ok(known);
        }
        let made = Stamp::now(s)?;
        let mut queries = match &self.source {
            Source::Raw(list) => analyze_and_rewrite(s, &self.info, &list[place])?,
            Source::Analyzed(list) => rewrite_stored(s, list[place].clone())?,
        };
        check_statement(&queries)?;
        let mut whole = false;
        if place + 1 == self.source.count() {
            whole = check_retval(s, &mut queries, &self.expected, false)?;
            if self.whole.replace(Some(whole)).is_some_and(|before| before != whole) {
                return Err(SqlError::unsupported("cached plan must not change result type"));
            }
        }
        let by_role = queries.iter().any(|q| q.has_row_security);
        let generic = RefCell::default();
        let prepared = Rc::new(Prepared { made, by_role, queries, generic, whole });
        self.prepared.borrow_mut()[place] = Some(prepared.clone());
        Ok(prepared)
    }

    /// Whether this function can run a plan.
    pub fn check(&self, s: &mut Session, plan: &PlannedStmt) -> SqlResult<()> {
        match &plan.utility_stmt {
            Some(Node::CopyStmt(copy)) if copy.filename.is_none() => {
                let message = "cannot COPY to/from client in an SQL function";
                return Err(SqlError::unsupported(message));
            }
            Some(Node::TransactionStmt(_)) => {
                let message = format!("{} is not allowed in an SQL function", tag(s, plan));
                return Err(SqlError::unsupported(message));
            }
            _ => {}
        }
        if self.read_only && !is_read_only(plan) {
            let message = format!("{} is not allowed in a non-volatile function", tag(s, plan));
            return Err(SqlError::unsupported(message));
        }
        Ok(())
    }
}

/// The line of the context of a function that has not run any statement.
pub fn startup(name: &str) -> String {
    format!("SQL function \"{name}\" during startup")
}

/// The place of an error, as a place inside the function.
pub fn in_text(mut error: SqlError, text: &str) -> SqlError {
    if let Some(position) = error.fields.position.take() {
        error.fields.internal_position = Some(position);
        error.fields.internal_query = Some(text.to_owned());
    }
    error
}
