//! Expressions compiled to a list of steps over registers. Translated from executor/execExpr.c and
//! executor/execExprInterp.c of the reference (see NOTICE).
//!
//! Each step leaves its value in a register of its own. The arguments of a call are registers one after another, so the
//! function reads them in their place and a row asks for no memory beyond what its values need.

mod compile;
mod construct;
mod domain;
mod json;
#[cfg(test)]
mod json_tests;
mod row;
mod run;
pub(crate) mod subplan;
pub(crate) mod subscript;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::TIDOID;
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::subscript::SubscriptCall;
use teseladb_rel_core::{Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{
    Aggref, Bitmapset, CmdType, CompareType, Node, SQLValueFunctionOp, WindowFunc,
};

use crate::lookup::Site;
use crate::state::{EState, Slot, SlotData};
pub(crate) use compile::oid_list;
#[cfg(test)]
pub(crate) use run::tid;
use run::{CTID, place};
pub(crate) use run::{place_of_tid, plain_tid, row_id, tids_of, without_places};
use subplan::SubRun;
use subscript::Container;

/// A register.
type Reg = usize;
/// A place in the list of steps.
type At = usize;

/// The row a column is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Scan,
    Outer,
    Inner,
    Old,
    New,
}

/// What an expression reads when it runs.
#[derive(Clone, Copy)]
pub(crate) struct Context<'a> {
    pub es: &'a Rc<EState>,
    pub scan: Option<&'a SlotData>,
    pub outer: Option<&'a SlotData>,
    pub inner: Option<&'a SlotData>,
    /// The row before and after a change, for `RETURNING`.
    pub old: Option<&'a SlotData>,
    pub new: Option<&'a SlotData>,
    /// The results of the aggregates or of the window functions of the node.
    pub results: &'a [Option<Datum>],
    /// The columns the current set groups by.
    pub grouped: Option<&'a Bitmapset>,
    /// The value an expression outside a `CASE` reads as the one under test.
    pub case_value: Option<&'a Datum>,
    /// The value a constraint of a domain tests.
    pub domain_value: Option<&'a Datum>,
    /// What the `MERGE` is doing.
    pub merge_action: Option<CmdType>,
}

impl<'a> Context<'a> {
    pub fn new(es: &'a Rc<EState>) -> Context<'a> {
        Context {
            es,
            scan: None,
            outer: None,
            inner: None,
            old: None,
            new: None,
            results: &[],
            grouped: None,
            case_value: None,
            domain_value: None,
            merge_action: None,
        }
    }

    /// The same with a row for the columns of a table.
    #[must_use]
    pub fn scan(self, slot: &'a SlotData) -> Context<'a> {
        Context { scan: Some(slot), ..self }
    }

    /// The same with the rows of the children.
    #[must_use]
    pub fn joined(self, outer: Option<&'a SlotData>, inner: Option<&'a SlotData>) -> Context<'a> {
        Context { outer, inner, ..self }
    }

    fn slot(&self, source: Source) -> Option<&'a SlotData> {
        match source {
            Source::Scan => self.scan,
            Source::Outer => self.outer,
            Source::Inner => self.inner,
            Source::Old => self.old,
            Source::New => self.new,
        }
    }

    fn need(&self, source: Source) -> SqlResult<&'a SlotData> {
        self.slot(source)
            .ok_or_else(|| SqlError::internal(format!("an expression reads no {source:?} row")))
    }
}

/// The node an expression belongs to, when that changes what it can hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Parent {
    #[default]
    Other,
    Agg,
    Window,
    Merge,
}

/// What the compilation of an expression needs to know.
pub(crate) struct Env<'a> {
    pub es: &'a Rc<EState>,
    pub scan: Option<Rc<TupleDesc>>,
    pub outer: Option<Rc<TupleDesc>>,
    pub inner: Option<Rc<TupleDesc>>,
    /// How many of the last columns of `scan` are for the executor alone.
    pub hidden: usize,
    pub parent: Parent,
    /// Whether the node is an aggregation by several sets of columns.
    pub grouping_sets: bool,
    /// The aggregates the expressions of the node hold.
    pub aggs: RefCell<Vec<Aggref>>,
    /// Its window functions.
    pub windows: RefCell<Vec<WindowFunc>>,
}

impl<'a> Env<'a> {
    pub fn new(es: &'a Rc<EState>) -> Env<'a> {
        Env {
            es,
            scan: None,
            outer: None,
            inner: None,
            hidden: 0,
            parent: Parent::Other,
            grouping_sets: false,
            aggs: RefCell::default(),
            windows: RefCell::default(),
        }
    }

    pub fn joined(
        es: &'a Rc<EState>,
        outer: Rc<TupleDesc>,
        inner: Option<Rc<TupleDesc>>,
    ) -> Env<'a> {
        Env { outer: Some(outer), inner, ..Env::new(es) }
    }
}

enum Step {
    Var {
        source: Source,
        attnum: i16,
        out: Reg,
    },
    /// A column that is not what the plan expects.
    Mismatch(SqlError),
    SysVar {
        source: Source,
        attnum: i16,
        out: Reg,
    },
    /// Takes away what a `ctid` carries for the nodes that find its row again.
    PlainTid {
        out: Reg,
    },
    WholeRow {
        source: Source,
        desc: Rc<TupleDesc>,
        layouts: Vec<ElementLayout>,
        out: Reg,
    },
    Const {
        value: Option<Datum>,
        out: Reg,
    },
    Copy {
        from: Reg,
        out: Reg,
    },
    ParamExec {
        id: i32,
        out: Reg,
    },
    ParamExtern {
        id: i32,
        type_oid: Oid,
        out: Reg,
    },
    ParamSet {
        id: i32,
        from: Reg,
    },
    CaseValue {
        out: Reg,
    },
    DomainValue {
        out: Reg,
    },
    Result {
        at: usize,
        out: Reg,
    },
    Grouping {
        columns: Vec<i32>,
        out: Reg,
    },
    MergeAction {
        out: Reg,
    },
    Call {
        site: usize,
        first: Reg,
        count: usize,
        out: Reg,
    },
    Distinct {
        site: usize,
        first: Reg,
        out: Reg,
    },
    NullIf {
        site: usize,
        first: Reg,
        out: Reg,
    },
    /// The scalar and each element are the two registers from `first`.
    AnyArray {
        site: usize,
        first: Reg,
        array: Reg,
        cache: usize,
        any: bool,
        out: Reg,
    },
    HashedArray {
        site: usize,
        hash: usize,
        first: Reg,
        array: Reg,
        cache: usize,
        any: bool,
        out: Reg,
    },
    /// A part of an `AND` or an `OR`: `stop` is the value that ends it.
    Bool {
        out: Reg,
        null: Reg,
        first: bool,
        last: bool,
        stop: bool,
        to: At,
    },
    Not {
        out: Reg,
    },
    /// A condition of a list: anything but true ends it.
    Qual {
        out: Reg,
        to: At,
    },
    Jump {
        to: At,
    },
    JumpIfNull {
        value: Reg,
        to: At,
    },
    JumpIfNotNull {
        value: Reg,
        to: At,
    },
    JumpIfNotTrue {
        value: Reg,
        to: At,
    },
    SubPlan {
        run: usize,
        out: Reg,
    },
    FieldSelect {
        field: i16,
        type_oid: Oid,
        out: Reg,
    },
    FieldDeform {
        from: Reg,
        first: Reg,
        desc: Rc<TupleDesc>,
    },
    RowForm {
        first: Reg,
        desc: Rc<TupleDesc>,
        layouts: Vec<ElementLayout>,
        out: Reg,
    },
    IoCoerce {
        output: usize,
        input: usize,
        parameter: Oid,
        soft: Option<usize>,
        out: Reg,
    },
    ArrayCoerce {
        from: ElementLayout,
        to: ElementLayout,
        element: Oid,
        map: Option<usize>,
        out: Reg,
    },
    Relabel {
        to: Storage,
        out: Reg,
    },
    ConvertRow {
        to: Oid,
        out: Reg,
    },
    ArrayForm {
        first: Reg,
        count: usize,
        element: Oid,
        layout: ElementLayout,
        nested: bool,
        out: Reg,
    },
    RowCompare {
        site: usize,
        first: Reg,
        out: Reg,
        null: At,
        done: At,
    },
    RowCompareEnd {
        kind: CompareType,
        out: Reg,
    },
    MinMax {
        site: usize,
        first: Reg,
        count: usize,
        work: Reg,
        greatest: bool,
        out: Reg,
    },
    SqlValue {
        op: SQLValueFunctionOp,
        type_mod: i32,
        out: Reg,
    },
    /// A function of the reference without a row in `pg_proc`.
    Unlisted {
        name: &'static str,
        types: Vec<Oid>,
        result: Oid,
        first: Reg,
        out: Reg,
    },
    /// A subscript of a type of an extension: `handler` is the function of its type. The registers are the container, the
    /// new value of an assignment and the subscripts.
    TypeSubscript {
        handler: Oid,
        request: Box<SubscriptCall>,
        first: Reg,
        out: Reg,
    },
    JsonPath {
        state: usize,
        out: Reg,
    },
    JsonCoerce {
        state: usize,
        exists: bool,
        to_int: bool,
        out: Reg,
    },
    JsonCheck {
        state: usize,
        out: Reg,
    },
    JumpUnless {
        state: usize,
        flow: json::Flow,
        to: At,
    },
    /// Whether each column of a row is null, or none is.
    RowNull {
        is_null: bool,
        out: Reg,
    },
    NullTest {
        is_null: bool,
        out: Reg,
    },
    /// The value of the test for true, false and null.
    BoolTest {
        results: [bool; 3],
        out: Reg,
    },
    DomainNotNull {
        domain: Oid,
        soft: Option<usize>,
        value: Reg,
    },
    DomainCheck {
        domain: Oid,
        constraint: String,
        soft: Option<usize>,
        check: Reg,
    },
    CurrentOf,
    NextValue {
        sequence: Oid,
        type_oid: Oid,
        out: Reg,
    },
    /// The expression of an old or a new row that is not there is null.
    Returning {
        old: bool,
        out: Reg,
        to: At,
    },
    /// The indexes: null ones end the reading and are an error when something is assigned.
    Subscripts {
        first: Reg,
        count: usize,
        given: Vec<bool>,
        assign: bool,
        out: Reg,
        to: At,
    },
    Subscript(Box<Subscript>),
}

/// A subscript: the registers of its upper bounds are followed by those of its lower ones.
struct Subscript {
    container: Container,
    first: Reg,
    upper: usize,
    given: Vec<bool>,
    slice: bool,
    action: Action,
    out: Reg,
}

enum Action {
    Fetch,
    /// Leaves the part to change in a register.
    Old(Reg),
    Assign(Reg),
}

/// The elements of an array that many rows are compared with.
#[derive(Default)]
struct ArrayCache {
    /// The array they are of.
    of: Option<Rc<[u8]>>,
    values: Vec<Option<Datum>>,
    /// By their hash, for the arrays that are searched so.
    table: HashMap<i32, Vec<Datum>>,
    has_null: bool,
}

/// What the steps work with.
#[derive(Default)]
struct Machine {
    regs: Vec<Option<Datum>>,
    sites: Vec<Site>,
    arrays: Vec<ArrayCache>,
    subplans: Vec<SubRun>,
    programs: Vec<Program>,
    jsons: Vec<json::JsonState>,
}

/// An expression ready to run.
#[derive(Default)]
pub(crate) struct Program {
    steps: Vec<Step>,
    machine: Machine,
    out: Reg,
}

impl Program {
    /// Compiles an expression.
    pub fn new(s: &mut Session, env: &Env<'_>, node: &Node) -> SqlResult<Program> {
        let mut c = compile::Compiler::new(env);
        c.set_up(s, [node])?;
        let out = c.reg();
        c.expr(s, node, out)?;
        Ok(c.finish(out))
    }

    /// Compiles an expression that comes from a catalog and not from a plan (`ExecPrepareExpr`).
    pub fn prepared(s: &mut Session, env: &Env<'_>, node: Node) -> SqlResult<Program> {
        let prepare = s.slot::<Pipeline>().prepare;
        let node = prepare(s, node)?;
        Program::new(s, env, &node)
    }

    /// Compiles an expression that may be missing.
    pub fn option(
        s: &mut Session,
        env: &Env<'_>,
        node: Option<&Node>,
    ) -> SqlResult<Option<Program>> {
        node.map(|n| Program::new(s, env, n)).transpose()
    }

    /// Compiles some conditions that all have to be met; `None` when there is none.
    pub fn qual(s: &mut Session, env: &Env<'_>, quals: &[Node]) -> SqlResult<Option<Program>> {
        if quals.is_empty() {
            return Ok(None);
        }
        let mut c = compile::Compiler::new(env);
        c.set_up(s, quals)?;
        let out = c.reg();
        c.quals(s, quals, out)?;
        Ok(Some(c.finish(out)))
    }

    /// The value for a row.
    pub fn eval(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<Option<Datum>> {
        self.run(s, cx)?;
        Ok(self.machine.regs[self.out].take())
    }

    /// Whether it is true.
    pub fn test(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<bool> {
        Ok(self.eval(s, cx)? == Some(Datum::Bool(true)))
    }
}

/// The value of an expression whose columns are those of a row.
pub fn evaluate(s: &mut Session, node: &Node, row: &Row) -> SqlResult<Option<Datum>> {
    let es = match &s.slot::<Alone>().0 {
        Some(es) => es.clone(),
        None => {
            let es = Rc::new(EState::new(Rc::default(), Rc::new([])));
            s.slot::<Alone>().0 = Some(es.clone());
            es
        }
    };
    let mut program = Program::new(s, &Env::new(&es), node)?;
    let slot = SlotData { row: row.clone(), system: None };
    program.eval(s, &Context::new(&es).scan(&slot))
}

/// The state of the expressions that are of no plan.
#[derive(Default)]
struct Alone(Option<Rc<EState>>);

/// Whether the conditions are met: without conditions they are.
pub(crate) fn passes(
    qual: &mut Option<Program>,
    s: &mut Session,
    cx: &Context<'_>,
) -> SqlResult<bool> {
    qual.as_mut().map_or(Ok(true), |q| q.test(s, cx))
}

/// The columns a node gives, from the rows it reads.
#[derive(Default)]
pub(crate) struct Projection {
    program: Program,
    /// Where each column is.
    columns: Vec<Column>,
    /// Whether it gives the row it reads as it is.
    same: Option<Source>,
}

enum Column {
    Reg(Reg),
    Var(Source, i16),
    /// Its `ctid`, followed by its place for the store.
    Place(Source),
}

/// The expressions of a target list.
fn expressions(list: &[Node]) -> SqlResult<Vec<&Node>> {
    list.iter().map(|e| crate::typing::need(crate::typing::target(e)?.expr.as_ref())).collect()
}

impl Projection {
    /// Compiles a target list. One of all the columns of the row it reads, in their order, gives that row.
    pub fn new(s: &mut Session, env: &Env<'_>, list: &[Node]) -> SqlResult<Projection> {
        Projection::compiled(s, env, &expressions(list)?, false)
    }

    /// Compiles the target list of a node of the plan: a `ctid` goes on with what it carries for the nodes above.
    pub fn node(s: &mut Session, env: &Env<'_>, list: &[Node]) -> SqlResult<Projection> {
        Projection::compiled(s, env, &expressions(list)?, true)
    }

    /// Compiles a list of expressions.
    pub fn of(s: &mut Session, env: &Env<'_>, list: &[&Node]) -> SqlResult<Projection> {
        Projection::compiled(s, env, list, false)
    }

    fn compiled(
        s: &mut Session,
        env: &Env<'_>,
        list: &[&Node],
        passes: bool,
    ) -> SqlResult<Projection> {
        let mut c = compile::Compiler::new(env);
        c.set_up(s, list.iter().copied())?;
        let mut columns = Vec::with_capacity(list.len());
        for node in list {
            columns.push(match node {
                Node::Var(var)
                    if var.varattno > 0
                        && (passes || var.vartype != TIDOID || !env.es.marks_rows())
                        && compile::mismatch(s, env, var).is_none() =>
                {
                    Column::Var(compile::source(var), var.varattno)
                }
                Node::Var(var) if passes && var.varattno == CTID && env.es.marks(var.varno) => {
                    Column::Place(compile::source(var))
                }
                node => {
                    let out = c.reg();
                    c.expr(s, node, out)?;
                    Column::Reg(out)
                }
            });
        }
        let same = match columns.first() {
            Some(Column::Var(source, 1)) => {
                let desc = match source {
                    Source::Scan => &env.scan,
                    Source::Outer => &env.outer,
                    Source::Inner => &env.inner,
                    Source::Old | Source::New => &None,
                };
                let whole = desc.as_ref().is_some_and(|d| d.len() == columns.len());
                let in_order = columns.iter().enumerate().all(
                    |(i, c)| matches!(c, Column::Var(from, n) if from == source && *n as usize == i + 1),
                );
                (whole && in_order).then_some(*source)
            }
            _ => None,
        };
        Ok(Projection { program: c.finish(0), columns, same })
    }

    /// The row for the rows of the context.
    pub fn row(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<Row> {
        self.program.run(s, cx)?;
        let regs = &mut self.program.machine.regs;
        self.columns
            .iter()
            .map(|c| match c {
                Column::Reg(reg) => Ok(regs[*reg].take()),
                Column::Place(source) => match cx.slot(*source) {
                    Some(slot) => place(slot).map(Some),
                    None => run::missing_row(cx, *source),
                },
                Column::Var(source, attnum) => match cx.slot(*source) {
                    Some(slot) => Ok(slot.row.get(*attnum).cloned()),
                    None => run::missing_row(cx, *source),
                },
            })
            .collect::<SqlResult<Vec<_>>>()
            .map(Row)
    }

    /// The same as a slot. A projection that changes nothing shares `input`, the row it reads.
    pub fn slot(
        &mut self,
        s: &mut Session,
        cx: &Context<'_>,
        input: Option<&Slot>,
    ) -> SqlResult<Slot> {
        match (self.same, input) {
            (Some(_), Some(input)) => Ok(input.clone()),
            _ => self.row(s, cx).map(Slot::new),
        }
    }
}
