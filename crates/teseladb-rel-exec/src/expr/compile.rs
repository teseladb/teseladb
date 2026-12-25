//! From an expression to its steps.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::record::{bless, layouts, row_type};
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::{Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    BoolExpr, BoolExprType, BoolTestType, Flow, INNER_VAR, MinMaxOp, Node, NullTestType, OUTER_VAR,
    ParamKind, ScalarArrayOpExpr, SubLinkType, SubPlan, Var, VarReturningType, Visitor,
};

use super::subplan::SubRun;
use super::{ArrayCache, At, Env, Parent, Program, Reg, Source, Step};
use crate::lookup::{Site, check_execute, need_compare};
use crate::typing::{expr_type, need, type_name};

/// The most arguments a function takes.
const MAX_ARGUMENTS: usize = 100;

pub(super) struct Compiler<'a> {
    pub env: &'a Env<'a>,
    pub program: Program,
    /// The value under test of the `CASE` the expression is in.
    pub case: Option<Reg>,
    /// The value the constraint of a domain tests.
    pub domain: Option<Reg>,
    /// The SQL/JSON expression that keeps the errors of the data instead of failing.
    pub soft: Option<usize>,
}

/// The error of a column that was dropped or changed of type since the plan was made (`CheckVarSlotCompatibility`). It is
/// given when a row is read.
pub(super) fn mismatch(s: &mut Session, env: &Env<'_>, var: &Var) -> Option<SqlError> {
    let desc = match source(var) {
        Source::Scan => env.scan.as_ref(),
        Source::Outer => env.outer.as_ref(),
        Source::Inner => env.inner.as_ref(),
        Source::Old | Source::New => None,
    }?;
    let attnum = usize::try_from(var.varattno).ok().filter(|n| *n > 0)?;
    let Some(attribute) = desc.attributes.get(attnum - 1) else {
        let message = format!("attribute number {attnum} exceeds number of columns {}", desc.len());
        return Some(SqlError::internal(message));
    };
    // The rows of a node are of no type of the catalog.
    let row = if desc.type_oid.is_valid() { desc.type_oid } else { t::RECORDOID };
    if attribute.dropped {
        let of = type_name(s, row);
        let message = format!("attribute {attnum} of type {of} has been dropped");
        return Some(SqlError::new(states::UNDEFINED_COLUMN, message));
    }
    if attribute.type_oid == var.vartype {
        return None;
    }
    let of = type_name(s, row);
    let (has, wants) = (type_name(s, attribute.type_oid), type_name(s, var.vartype));
    let message = format!("attribute {attnum} of type {of} has wrong type");
    let detail = format!("Table has type {has}, but query expects {wants}.");
    Some(SqlError::new(states::DATATYPE_MISMATCH, message).detail(detail))
}

/// The row a column is of.
pub(super) fn source(var: &Var) -> Source {
    match (var.varno, var.varreturningtype) {
        (INNER_VAR, _) => Source::Inner,
        (OUTER_VAR, _) => Source::Outer,
        (_, VarReturningType::VarReturningDefault) => Source::Scan,
        (_, VarReturningType::VarReturningOld) => Source::Old,
        (_, VarReturningType::VarReturningNew) => Source::New,
    }
}

/// The integers of a list.
pub(super) fn int_list(list: &[Node]) -> SqlResult<Vec<i32>> {
    list.iter()
        .map(|n| match n {
            Node::IntItem(i) => Ok(*i),
            other => Err(SqlError::internal(format!("a list of integers holds a {}", other.tag()))),
        })
        .collect()
}

/// The identifiers of a list.
pub(crate) fn oid_list(list: &[Node]) -> SqlResult<Vec<Oid>> {
    list.iter()
        .map(|n| match n {
            Node::OidItem(i) => Ok(*i),
            other => {
                Err(SqlError::internal(format!("a list of identifiers holds a {}", other.tag())))
            }
        })
        .collect()
}

/// The subplans of an expression that give the values of several columns (`expr_setup_walker`).
#[derive(Default)]
struct Several(Vec<SubPlan>);

impl Visitor for Several {
    fn node(&mut self, node: &Node) -> Flow {
        match node {
            // What they read is not worked out with the expression.
            Node::Aggref(_) | Node::WindowFunc(_) | Node::GroupingFunc(_) => {
                return Flow::Continue(());
            }
            Node::SubPlan(plan) if plan.sub_link_type == SubLinkType::MultiexprSublink => {
                self.0.push((**plan).clone());
            }
            _ => {}
        }
        node.visit_children(self)
    }
}

impl<'a> Compiler<'a> {
    pub fn new(env: &'a Env<'a>) -> Compiler<'a> {
        Compiler { env, program: Program::default(), case: None, domain: None, soft: None }
    }

    pub fn finish(mut self, out: Reg) -> Program {
        self.program.out = out;
        if self.program.machine.regs.is_empty() {
            self.program.machine.regs.push(None);
        }
        self.program
    }

    pub fn reg(&mut self) -> Reg {
        self.regs(1)
    }

    /// Some registers one after another; the first one.
    pub fn regs(&mut self, count: usize) -> Reg {
        let regs = &mut self.program.machine.regs;
        let first = regs.len();
        regs.resize(first + count, None);
        first
    }

    pub fn push(&mut self, step: Step) -> At {
        self.program.steps.push(step);
        self.program.steps.len() - 1
    }

    pub fn here(&self) -> At {
        self.program.steps.len()
    }

    /// Makes the jumps at some places come here.
    pub fn land(&mut self, jumps: &[At]) {
        let here = self.here();
        for at in jumps {
            match &mut self.program.steps[*at] {
                Step::Bool { to, .. }
                | Step::Qual { to, .. }
                | Step::Jump { to }
                | Step::JumpIfNull { to, .. }
                | Step::JumpIfNotNull { to, .. }
                | Step::JumpIfNotTrue { to, .. }
                | Step::JumpUnless { to, .. }
                | Step::Returning { to, .. }
                | Step::Subscripts { to, .. } => *to = here,
                _ => unreachable!("only a jump is given a place to go"),
            }
        }
    }

    pub fn site(&mut self, site: Site) -> usize {
        let sites = &mut self.program.machine.sites;
        sites.push(site);
        sites.len() - 1
    }

    /// Conditions that all have to be met.
    pub fn quals(&mut self, s: &mut Session, quals: &[Node], out: Reg) -> SqlResult<()> {
        let mut jumps = Vec::with_capacity(quals.len());
        for qual in quals {
            self.expr(s, qual, out)?;
            jumps.push(self.push(Step::Qual { out, to: 0 }));
        }
        self.land(&jumps);
        Ok(())
    }

    /// The arguments of a call in registers one after another. A constant is put there once.
    pub(super) fn arguments(&mut self, s: &mut Session, args: &[Node]) -> SqlResult<Reg> {
        let first = self.regs(args.len());
        for (i, arg) in args.iter().enumerate() {
            if let Node::Const(value) = arg {
                self.program.machine.regs[first + i].clone_from(&value.constvalue);
            } else {
                self.expr(s, arg, first + i)?;
            }
        }
        Ok(first)
    }

    /// The call of a function: its site and the first register of its arguments.
    fn function(
        &mut self,
        s: &mut Session,
        function: Oid,
        args: &[Node],
        collation: Oid,
        result: Oid,
        variadic: bool,
    ) -> SqlResult<(usize, Reg)> {
        check_execute(s, function)?;
        if args.len() > MAX_ARGUMENTS {
            return Err(SqlError::new(
                states::TOO_MANY_ARGUMENTS,
                format!("cannot pass more than {MAX_ARGUMENTS} arguments to a function"),
            ));
        }
        let mut types = Vec::with_capacity(args.len());
        for arg in args {
            types.push(expr_type(s, arg)?);
        }
        let mut site = Site::new(s, function, collation)?.typed(types, result, variadic);
        site.state.computed = args.first().is_some_and(|first| !is_column(first));
        self.env.es.calls(&site.info);
        if site.info.returns_set {
            return Err(SqlError::unsupported(
                "set-valued function called in context that cannot accept a set",
            ));
        }
        let site = self.site(site);
        Ok((site, self.arguments(s, args)?))
    }

    /// Leaves the value of an expression in `out`.
    pub fn expr(&mut self, s: &mut Session, node: &Node, out: Reg) -> SqlResult<()> {
        s.check_stack()?;
        match node {
            Node::Var(var) => self.var(s, var, out)?,
            Node::Const(n) => {
                self.push(Step::Const { value: n.constvalue.clone(), out });
            }
            Node::Param(n) => {
                self.push(match n.paramkind {
                    ParamKind::ParamExec => Step::ParamExec { id: n.paramid, out },
                    ParamKind::ParamExtern => {
                        Step::ParamExtern { id: n.paramid, type_oid: n.paramtype, out }
                    }
                    other => {
                        let kind = other as i32;
                        return Err(SqlError::internal(format!("unrecognized paramkind: {kind}")));
                    }
                });
                if n.paramtype == t::TIDOID && self.env.es.marks_rows() {
                    self.push(Step::PlainTid { out });
                }
            }
            Node::Aggref(n) => {
                if self.env.parent != Parent::Agg {
                    return Err(SqlError::internal("Aggref found in non-Agg plan node"));
                }
                self.env.aggs.borrow_mut().push((**n).clone());
                self.push(Step::Result { at: n.aggno as usize, out });
            }
            Node::GroupingFunc(n) => {
                if self.env.parent != Parent::Agg {
                    return Err(SqlError::internal("GroupingFunc found in non-Agg plan node"));
                }
                let columns = if self.env.grouping_sets { int_list(&n.cols)? } else { vec![] };
                self.push(Step::Grouping { columns, out });
            }
            Node::WindowFunc(n) => {
                if self.env.parent != Parent::Window {
                    return Err(SqlError::internal("WindowFunc found in non-WindowAgg plan node"));
                }
                let mut windows = self.env.windows.borrow_mut();
                windows.push((**n).clone());
                self.push(Step::Result { at: windows.len() - 1, out });
            }
            Node::MergeSupportFunc(_) => {
                if self.env.parent != Parent::Merge {
                    return Err(SqlError::internal(
                        "MergeSupportFunc found in non-merge plan node",
                    ));
                }
                self.push(Step::MergeAction { out });
            }
            Node::SubscriptingRef(n) => self.subscript(s, n, out)?,
            Node::FuncExpr(n) => {
                let (site, first) = self.function(
                    s,
                    n.funcid,
                    &n.args,
                    n.inputcollid,
                    n.funcresulttype,
                    n.funcvariadic,
                )?;
                self.push(Step::Call { site, first, count: n.args.len(), out });
            }
            Node::NamedArgExpr(n) => self.expr(s, need(n.arg.as_ref())?, out)?,
            Node::OpExpr(n) => {
                let (site, first) =
                    self.function(s, n.opfuncid, &n.args, n.inputcollid, n.opresulttype, false)?;
                self.push(Step::Call { site, first, count: n.args.len(), out });
            }
            Node::DistinctExpr(n) => {
                let (site, first) =
                    self.function(s, n.opfuncid, &n.args, n.inputcollid, t::BOOLOID, false)?;
                self.push(Step::Distinct { site, first, out });
            }
            Node::NullIfExpr(n) => {
                let (site, first) =
                    self.function(s, n.opfuncid, &n.args, n.inputcollid, t::BOOLOID, false)?;
                self.push(Step::NullIf { site, first, out });
            }
            Node::ScalarArrayOpExpr(n) => self.any_array(s, n, out)?,
            Node::BoolExpr(n) => self.bool_expr(s, n, out)?,
            Node::SubPlan(n) => self.subplan(s, n, out)?,
            Node::FieldSelect(n) => {
                self.expr(s, need(n.arg.as_ref())?, out)?;
                self.push(Step::FieldSelect { field: n.fieldnum, type_oid: n.resulttype, out });
            }
            Node::FieldStore(n) => self.field_store(s, n, out)?,
            Node::RelabelType(n) => {
                self.expr(s, need(n.arg.as_ref())?, out)?;
                let to = s.type_info(n.resulttype)?.layout.storage;
                if becomes_another(to) {
                    self.push(Step::Relabel { to, out });
                }
            }
            Node::CollateExpr(n) => self.expr(s, need(n.arg.as_ref())?, out)?,
            Node::CoerceViaIO(n) => {
                let arg = need(n.arg.as_ref())?;
                let from = expr_type(s, arg)?;
                self.expr(s, arg, out)?;
                self.io_coerce(s, from, n.resulttype, out)?;
            }
            Node::ArrayCoerceExpr(n) => self.array_coerce(s, n, out)?,
            Node::ConvertRowtypeExpr(n) => {
                self.expr(s, need(n.arg.as_ref())?, out)?;
                self.push(Step::ConvertRow { to: n.resulttype, out });
            }
            Node::CaseExpr(n) => self.case_expr(s, n, out)?,
            Node::CaseTestExpr(_) => {
                self.push(match self.case {
                    Some(from) => Step::Copy { from, out },
                    None => Step::CaseValue { out },
                });
            }
            Node::ArrayExpr(n) => self.array_expr(s, n, out)?,
            Node::RowExpr(n) => self.row_expr(s, n, out)?,
            Node::RowCompareExpr(n) => self.row_compare(s, n, out)?,
            Node::CoalesceExpr(n) => {
                let mut jumps = Vec::with_capacity(n.args.len());
                for arg in &n.args {
                    self.expr(s, arg, out)?;
                    jumps.push(self.push(Step::JumpIfNotNull { value: out, to: 0 }));
                }
                self.land(&jumps);
            }
            Node::MinMaxExpr(n) => {
                let function = need_compare(s, n.minmaxtype)?;
                let site = Site::new(s, function, n.inputcollid)?.typed(
                    vec![n.minmaxtype; 2],
                    t::INT4OID,
                    false,
                );
                let site = self.site(site);
                let first = self.arguments(s, &n.args)?;
                let work = self.regs(2);
                let greatest = n.op == MinMaxOp::IsGreatest;
                self.push(Step::MinMax { site, first, count: n.args.len(), work, greatest, out });
            }
            Node::SQLValueFunction(n) => {
                self.push(Step::SqlValue { op: n.op, type_mod: n.typmod, out });
            }
            Node::XmlExpr(_)
            | Node::JsonValueExpr(_)
            | Node::JsonConstructorExpr(_)
            | Node::JsonIsPredicate(_)
            | Node::JsonExpr(_) => self.documents(s, node, out)?,
            Node::NullTest(n) => {
                self.expr(s, need(n.arg.as_ref())?, out)?;
                let is_null = n.nulltesttype == NullTestType::IsNull;
                self.push(if n.argisrow {
                    Step::RowNull { is_null, out }
                } else {
                    Step::NullTest { is_null, out }
                });
            }
            Node::BooleanTest(n) => {
                self.expr(s, need(n.arg.as_ref())?, out)?;
                let results = match n.booltesttype {
                    BoolTestType::IsTrue => [true, false, false],
                    BoolTestType::IsNotTrue => [false, true, true],
                    BoolTestType::IsFalse => [false, true, false],
                    BoolTestType::IsNotFalse => [true, false, true],
                    BoolTestType::IsUnknown => [false, false, true],
                    BoolTestType::IsNotUnknown => [true, true, false],
                };
                self.push(Step::BoolTest { results, out });
            }
            Node::CoerceToDomain(n) => {
                self.expr(s, need(n.arg.as_ref())?, out)?;
                self.domain(s, n.resulttype, out)?;
            }
            Node::CoerceToDomainValue(_) => {
                self.push(match self.domain {
                    Some(from) => Step::Copy { from, out },
                    None => Step::DomainValue { out },
                });
            }
            Node::CurrentOfExpr(_) => {
                self.push(Step::CurrentOf);
            }
            Node::NextValueExpr(n) => {
                self.push(Step::NextValue { sequence: n.seqid, type_oid: n.type_id, out });
            }
            Node::ReturningExpr(n) => {
                let jump = self.push(Step::Returning { old: n.retold, out, to: 0 });
                self.expr(s, need(n.retexpr.as_ref())?, out)?;
                self.land(&[jump]);
            }
            other => {
                return Err(SqlError::internal(format!("unrecognized node type: {}", other.tag())));
            }
        }
        Ok(())
    }

    fn var(&mut self, s: &mut Session, var: &Var, out: Reg) -> SqlResult<()> {
        let source = source(var);
        if var.varattno != 0 {
            let attnum = var.varattno;
            if let Some(error) = mismatch(s, self.env, var) {
                self.push(Step::Mismatch(error));
                return Ok(());
            }
            self.push(if attnum > 0 {
                Step::Var { source, attnum, out }
            } else {
                Step::SysVar { source, attnum, out }
            });
            if attnum > 0 && var.vartype == t::TIDOID && self.env.es.marks_rows() {
                self.push(Step::PlainTid { out });
            }
            return Ok(());
        }
        let input = match source {
            Source::Outer => &self.env.outer,
            Source::Inner => &self.env.inner,
            _ => &self.env.scan,
        };
        let desc = if var.vartype == t::RECORDOID {
            let input = input.clone().ok_or_else(|| {
                SqlError::internal("a whole row is asked of a node that does not say its columns")
            })?;
            let mut desc = (*input).clone();
            if source == Source::Scan {
                desc.attributes.truncate(desc.len() - self.env.hidden);
            }
            (desc.type_oid, desc.type_mod) = (t::RECORDOID, -1);
            if let Ok(rte) = self.env.es.range_table(var.varno as u32)
                && let Some(names) = &rte.eref
            {
                for (a, name) in desc.attributes.iter_mut().zip(&names.colnames) {
                    a.name = Rc::from(name.as_string().unwrap_or(""));
                }
            }
            bless(s, &desc)
        } else {
            let desc = row_type(s, var.vartype, -1)?;
            if let Some(input) = input {
                same_row_type(s, input, &desc)?;
            }
            desc
        };
        let layouts = layouts(s, &desc)?;
        self.push(Step::WholeRow { source, desc, layouts, out });
        Ok(())
    }

    fn any_array(&mut self, s: &mut Session, n: &ScalarArrayOpExpr, out: Reg) -> SqlResult<()> {
        let [scalar, array] = &n.args[..] else {
            return Err(SqlError::internal("an operator over an array has other arguments"));
        };
        let hashed = n.hashfuncid.is_valid();
        // A `NOT IN` that uses a hash looks for equal elements.
        let function = if n.negfuncid.is_valid() { n.negfuncid } else { n.opfuncid };
        check_execute(s, function)?;
        if hashed {
            check_execute(s, n.hashfuncid)?;
        }
        let left = expr_type(s, scalar)?;
        let array_type = expr_type(s, array)?;
        let element = s.type_info(array_type)?.element;
        let site =
            Site::new(s, function, n.inputcollid)?.typed(vec![left, element], t::BOOLOID, false);
        let site = self.site(site);
        let first = self.regs(2);
        self.expr(s, scalar, first)?;
        let from = self.reg();
        self.expr(s, array, from)?;
        let cache = self.program.machine.arrays.len();
        self.program.machine.arrays.push(ArrayCache::default());
        let any = n.use_or;
        if hashed {
            let hash = Site::new(s, n.hashfuncid, n.inputcollid)?;
            let hash = self.site(hash);
            self.push(Step::HashedArray { site, hash, first, array: from, cache, any, out });
        } else {
            self.push(Step::AnyArray { site, first, array: from, cache, any, out });
        }
        Ok(())
    }

    fn bool_expr(&mut self, s: &mut Session, n: &BoolExpr, out: Reg) -> SqlResult<()> {
        if n.boolop == BoolExprType::NotExpr {
            self.expr(s, need(n.args.first())?, out)?;
            self.push(Step::Not { out });
            return Ok(());
        }
        let stop = n.boolop == BoolExprType::OrExpr;
        let null = self.reg();
        let mut jumps = Vec::with_capacity(n.args.len());
        for (i, arg) in n.args.iter().enumerate() {
            self.expr(s, arg, out)?;
            let (first, last) = (i == 0, i + 1 == n.args.len());
            jumps.push(self.push(Step::Bool { out, null, first, last, stop, to: 0 }));
        }
        self.land(&jumps);
        Ok(())
    }

    fn subplan(&mut self, s: &mut Session, n: &SubPlan, out: Reg) -> SqlResult<()> {
        // It ran before the list: what is left here is a null nobody reads.
        if n.sub_link_type == SubLinkType::MultiexprSublink {
            self.push(Step::Const { value: None, out });
            return Ok(());
        }
        self.run_subplan(s, n, out)
    }

    /// Runs the subplans that give the values of several columns before anything reads one of them
    /// (`ExecCreateExprSetupSteps`).
    pub fn set_up<'n>(
        &mut self,
        s: &mut Session,
        nodes: impl IntoIterator<Item = &'n Node>,
    ) -> SqlResult<()> {
        let mut found = Several::default();
        for node in nodes {
            // It never stops before the end.
            let _ = found.node(node);
        }
        for plan in found.0 {
            let out = self.reg();
            self.run_subplan(s, &plan, out)?;
        }
        Ok(())
    }

    /// The subplan itself, also of a list of columns.
    fn run_subplan(&mut self, s: &mut Session, n: &SubPlan, out: Reg) -> SqlResult<()> {
        let ids = int_list(&n.par_param)?;
        for (id, arg) in ids.into_iter().zip(&n.args) {
            self.expr(s, arg, out)?;
            self.push(Step::ParamSet { id, from: out });
        }
        let run = SubRun::new(s, self.env, n)?;
        self.program.machine.subplans.push(run);
        let run = self.program.machine.subplans.len() - 1;
        self.push(Step::SubPlan { run, out });
        Ok(())
    }
}

/// Fails when the rows of a node are not those a whole row was asked of.
fn same_row_type(
    s: &mut Session,
    input: &teseladb_rel_core::TupleDesc,
    wanted: &teseladb_rel_core::TupleDesc,
) -> SqlResult<()> {
    let mismatch = || {
        SqlError::new(
            states::DATATYPE_MISMATCH,
            "table row type and query-specified row type do not match",
        )
    };
    // The columns for the executor alone come after the others.
    if input.len() < wanted.len() {
        let has = input.len();
        let plural = if has == 1 { "" } else { "s" };
        return Err(mismatch().detail(format!(
            "Table row contains {has} attribute{plural}, but query expects {}.",
            wanted.len()
        )));
    }
    for (i, (has, wants)) in input.attributes.iter().zip(&wanted.attributes).enumerate() {
        if has.type_oid != wants.type_oid && !wants.dropped && !has.dropped {
            let (has, wants) = (type_name(s, has.type_oid), type_name(s, wants.type_oid));
            return Err(mismatch().detail(format!(
                "Table has type {has} at ordinal position {}, but query expects {wants}.",
                i + 1
            )));
        }
    }
    Ok(())
}

/// The first columns of a row, those of its type.
pub(super) fn first_columns(row: &Row, count: usize) -> Row {
    let mut values = row.0.clone();
    values.resize(count, None);
    Row(values)
}

/// Whether what has the same bytes as a value held like this can be held in another way.
fn becomes_another(to: Storage) -> bool {
    use Storage::{Float4, Float8, Int4, Int8};
    matches!(to, Int4 | Int8 | Storage::Oid | Float4 | Float8)
}

/// Whether an expression gives a column as it is, though it may be under another type.
fn is_column(mut node: &Node) -> bool {
    while let Node::RelabelType(relabel) = node {
        let Some(arg) = &relabel.arg else { return false };
        node = arg;
    }
    matches!(node, Node::Var(_))
}
