//! Translated from `eval_const_expressions` of optimizer/util/clauses.c of the reference (see NOTICE): an expression with
//! what does not depend on the rows already worked out.

use teseladb_rel_core::ids::{pg_constraint, pg_proc, pg_type};
use teseladb_rel_core::record::row_type;
use teseladb_rel_core::{Oid, Row, Session, SqlResult};
use teseladb_rel_nodes::pipeline::{Params, Pipeline};
use teseladb_rel_nodes::{
    BoolExprType, BoolTestType, BooleanTest, CaseExpr, CaseWhen, CoalesceExpr, CoerceToDomain,
    CoercionForm, Const, ConvertRowtypeExpr, DistinctExpr, FieldSelect, JsonConstructorExpr,
    JsonConstructorType, Node, NullTest, NullTestType, OpExpr, Param, ParamKind, RelabelType, Var,
};

use super::catalog;
use super::clauses::{contain_mutable_functions, xml_is_immutable};
use super::expr::{apply_relabel_type, expr_collation, expr_type, expr_typmod};
use super::helper::{self, Answer, Helper, Request};
use super::make::{and_clause, args_of, bool_const, constant, not_clause, or_clause};
use super::nonnull::{NotNull, expr_is_nonnullable};
use super::support::simplify_aggref;
use super::typcache::base_type;
use super::walk::{Mutate, Walk, mutate, mutate_children, walk_children};
use crate::prep::qual::negate_clause;

/// What the folding asks of the query and tells it.
pub trait FoldRoot: NotNull {
    /// The plan has the body of a function inside.
    fn uses_function(&mut self, function: Oid);
    /// The plan counts on a domain without conditions.
    fn uses_type(&mut self, type_oid: Oid);
}

/// Works out what can be of an expression before it runs.
pub fn eval_const_expressions(
    s: &mut Session,
    root: Option<&mut dyn FoldRoot>,
    params: Option<&Params>,
    node: Node,
) -> SqlResult<Node> {
    Fold { s, root, params, estimate: false, active: Vec::new(), case_value: None }.fold(node)
}

/// The same to guess a value, not to run it: a stable function is worked out too.
pub fn estimate_expression_value(
    s: &mut Session,
    params: Option<&Params>,
    node: Node,
) -> SqlResult<Node> {
    Fold { s, root: None, params, estimate: true, active: Vec::new(), case_value: None }.fold(node)
}

/// `contain_mutable_functions_after_planning`: whether the result of an expression can change with the same input, once the
/// defaults of its functions and the body of those that are a query are in it. A function of any type says the worst it can
/// be, and its body for the types of a call can be better.
pub fn mutable_after_planning(s: &mut Session, node: &Node) -> SqlResult<bool> {
    let planned = eval_const_expressions(s, None, None, node.clone())?;
    contain_mutable_functions(s, &planned)
}

pub(super) struct Fold<'a, 'r> {
    pub(super) s: &'a mut Session,
    pub(super) root: Option<&'a mut (dyn FoldRoot + 'r)>,
    pub(super) params: Option<&'a Params>,
    pub(super) estimate: bool,
    /// The functions whose body is being put in place, so that a recursive one ends.
    pub(super) active: Vec<Oid>,
    /// The constant a `CASE` compares.
    pub(super) case_value: Option<Node>,
}

impl Mutate for Fold<'_, '_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        *node = self.fold(std::mem::take(node))?;
        Ok(())
    }
}

pub(super) fn is_const(node: &Node) -> bool {
    matches!(node, Node::Const(_))
}

/// Whether what a node holds is all constants.
fn holds_constants(node: &Node) -> SqlResult<bool> {
    struct NotConst;
    impl Walk for NotConst {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::Const(_) => Ok(false),
                Node::List(_) => walk_children(node, self),
                // The names of the columns of a row are not expressions.
                Node::String(_) => Ok(false),
                _ => Ok(true),
            }
        }
    }
    Ok(!walk_children(node, &mut NotConst)?)
}

/// Finds the functions of the operators of a tree, which is what whoever runs it calls.
pub fn fix_opfuncids(s: &mut Session, node: &mut Node) -> SqlResult<()> {
    struct Fix<'a>(&'a mut Session);
    impl Mutate for Fix<'_> {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            match node {
                Node::OpExpr(e) => catalog::set_opfuncid(self.0, e.opno, &mut e.opfuncid)?,
                Node::DistinctExpr(e) => catalog::set_opfuncid(self.0, e.opno, &mut e.opfuncid)?,
                Node::NullIfExpr(e) => catalog::set_opfuncid(self.0, e.opno, &mut e.opfuncid)?,
                Node::ScalarArrayOpExpr(e) => {
                    catalog::set_opfuncid(self.0, e.opno, &mut e.opfuncid)?;
                }
                _ => {}
            }
            mutate_children(node, self)
        }
    }
    mutate(node, &mut Fix(s))
}

/// The value of an expression without columns, as a constant.
pub fn evaluate_expr(
    s: &mut Session,
    mut node: Node,
    type_oid: Oid,
    type_mod: i32,
    collation: Oid,
) -> SqlResult<Node> {
    fix_opfuncids(s, &mut node)?;
    let evaluate = s.slot::<Pipeline>().evaluate;
    let value = evaluate(s, &node, &Row::default())?;
    Ok(constant(s, type_oid, type_mod, collation, value)?.into())
}

/// Whether a value of a domain has to be checked.
pub fn domain_has_constraints(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    let mut info = s.type_info(type_oid)?;
    while info.kind == pg_type::TYPTYPE_DOMAIN {
        if info.row.bool(pg_type::TYPNOTNULL)? {
            return Ok(true);
        }
        let filter = [(pg_constraint::CONTYPID, info.oid.into())];
        let catalog = s.catalog();
        for row in catalog.known(s, pg_constraint::CONSTRAINT_RELATION_ID, &filter)?.iter() {
            if row.char(pg_constraint::CONTYPE)? == pg_constraint::CONSTRAINT_CHECK {
                return Ok(true);
            }
        }
        info = s.type_info(info.base)?;
    }
    Ok(false)
}

fn relabel(resulttype: Oid, resulttypmod: i32, resultcollid: Oid) -> RelabelType {
    RelabelType {
        arg: None,
        resulttype,
        resulttypmod,
        resultcollid,
        relabelformat: CoercionForm::CoerceImplicitCast,
        location: -1,
    }
}

impl Fold<'_, '_> {
    pub(super) fn fold(&mut self, node: Node) -> SqlResult<Node> {
        self.s.check_stack()?;
        match node {
            Node::Null | Node::SubPlan(_) | Node::AlternativeSubPlan(_) => Ok(node),
            Node::Param(p) => self.param(*p),
            Node::WindowFunc(mut e) => {
                let args = std::mem::take(&mut e.args);
                e.args = self.function_args(e.winfnoid, e.wintype, args)?;
                e.aggfilter = self.option(e.aggfilter)?;
                Ok(Node::WindowFunc(e))
            }
            Node::FuncExpr(e) => self.func_expr(e),
            Node::Aggref(_) => self.aggref(node),
            Node::OpExpr(e) => self.op_expr(e),
            Node::DistinctExpr(e) => self.distinct(e),
            Node::NullIfExpr(_) => self.null_if(node),
            Node::ScalarArrayOpExpr(_) => {
                let mut node = self.generic(node)?;
                let mut function = Oid::INVALID;
                if let Node::ScalarArrayOpExpr(e) = &mut node {
                    catalog::set_opfuncid(self.s, e.opno, &mut e.opfuncid)?;
                    function = e.opfuncid;
                }
                if holds_constants(&node)? && self.is_safe(function)? {
                    return self.evaluate(node);
                }
                Ok(node)
            }
            Node::BoolExpr(mut e) => match e.boolop {
                BoolExprType::NotExpr => {
                    let arg = self.fold(e.args.pop().unwrap_or_default())?;
                    negate_clause(self.s, arg)
                }
                boolop => self.and_or(boolop, e.args),
            },
            Node::JsonValueExpr(mut e) => {
                e.formatted_expr = self.option(e.formatted_expr)?;
                if let Some(formatted @ Node::Const(_)) = e.formatted_expr {
                    return Ok(formatted);
                }
                e.raw_expr = self.option(e.raw_expr)?;
                Ok(Node::JsonValueExpr(e))
            }
            Node::JsonConstructorExpr(e) => self.json_constructor(*e),
            Node::RelabelType(mut e) => {
                let arg = self.fold(e.arg.take().unwrap_or_default())?;
                apply_relabel_type(self.s, arg, *e)
            }
            Node::CoerceViaIO(e) => self.coerce_via_io(e),
            Node::ArrayCoerceExpr(mut e) => {
                e.arg = self.option(e.arg)?;
                let outer = self.case_value.take();
                e.elemexpr = self.option(e.elemexpr)?;
                self.case_value = outer;
                // The conditions of a domain can change, so they are checked when it runs.
                let element = e.elemexpr.as_ref().unwrap_or(&Node::Null);
                let evaluates = e.arg.as_ref().is_some_and(is_const)
                    && !matches!(element, Node::Null | Node::CoerceToDomain(_))
                    && !contain_mutable_functions(self.s, element)?;
                let node = Node::ArrayCoerceExpr(e);
                if evaluates { self.evaluate(node) } else { Ok(node) }
            }
            Node::CollateExpr(mut e) => {
                let arg = self.fold(e.arg.take().unwrap_or_default())?;
                let (type_oid, type_mod) = (expr_type(self.s, &arg)?, expr_typmod(self.s, &arg)?);
                let to = relabel(type_oid, type_mod, e.coll_oid);
                apply_relabel_type(self.s, arg, RelabelType { location: e.location, ..to })
            }
            Node::CaseExpr(_) => self.case(node),
            Node::CaseTestExpr(_) => Ok(self.case_value.clone().unwrap_or(node)),
            Node::SubscriptingRef(_)
            | Node::ArrayExpr(_)
            | Node::RowExpr(_)
            | Node::MinMaxExpr(_) => {
                let node = self.generic(node)?;
                if holds_constants(&node)? { self.evaluate(node) } else { Ok(node) }
            }
            Node::CoalesceExpr(_) => self.coalesce(node),
            Node::SQLValueFunction(e) if self.estimate => {
                let (type_oid, type_mod) = (e.type_, e.typmod);
                let node = Node::SQLValueFunction(e);
                evaluate_expr(self.s, node, type_oid, type_mod, Oid::INVALID)
            }
            Node::XmlExpr(e) => {
                let fixed = self.estimate || xml_is_immutable(e.op);
                let node = self.generic(Node::XmlExpr(e))?;
                if fixed && holds_constants(&node)? { self.evaluate(node) } else { Ok(node) }
            }
            Node::FieldSelect(e) => self.field_select(e),
            Node::NullTest(e) => self.null_test(*e),
            Node::BooleanTest(e) => self.boolean_test(*e),
            Node::CoerceToDomain(e) => self.coerce_to_domain(*e),
            Node::PlaceHolderVar(e) if e.phlevelsup > 0 => Ok(Node::PlaceHolderVar(e)),
            Node::PlaceHolderVar(e) if self.estimate => self.fold(e.phexpr.unwrap_or_default()),
            Node::ConvertRowtypeExpr(e) => self.convert_rowtype(*e),
            node => self.generic(node),
        }
    }

    /// Folds what a node holds.
    fn generic(&mut self, mut node: Node) -> SqlResult<Node> {
        mutate_children(&mut node, self)?;
        Ok(node)
    }

    fn option(&mut self, node: Option<Node>) -> SqlResult<Option<Node>> {
        node.map(|node| self.fold(node)).transpose()
    }

    pub(super) fn list(&mut self, nodes: Vec<Node>) -> SqlResult<Vec<Node>> {
        nodes.into_iter().map(|node| self.fold(node)).collect()
    }

    fn evaluate(&mut self, node: Node) -> SqlResult<Node> {
        let (type_oid, type_mod) = (expr_type(self.s, &node)?, expr_typmod(self.s, &node)?);
        let collation = expr_collation(&node)?;
        evaluate_expr(self.s, node, type_oid, type_mod, collation)
    }

    /// Whether a function can be called now.
    pub(super) fn is_safe(&mut self, function: Oid) -> SqlResult<bool> {
        let volatile = catalog::func_volatile(self.s, function)?;
        Ok(volatile == pg_proc::PROVOLATILE_IMMUTABLE
            || (self.estimate && volatile == pg_proc::PROVOLATILE_STABLE))
    }

    fn is_nonnullable(&mut self, node: &Node) -> SqlResult<bool> {
        let root = self.root.as_mut().map(|root| &mut **root as &mut dyn NotNull);
        expr_is_nonnullable(self.s, root, node)
    }

    fn param(&mut self, p: Param) -> SqlResult<Node> {
        let given = usize::try_from(p.paramid)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| self.params?.get(n));
        match given {
            Some((type_oid, value))
                if p.paramkind == ParamKind::ParamExtern
                    && type_oid.is_valid()
                    && *type_oid == p.paramtype =>
            {
                let value = value.clone();
                let c = constant(self.s, p.paramtype, p.paramtypmod, p.paramcollid, value)?;
                Ok(Const { location: p.location, ..c }.into())
            }
            _ => Ok(p.into()),
        }
    }

    fn aggref(&mut self, node: Node) -> SqlResult<Node> {
        match (self.generic(node)?, &mut self.root) {
            (Node::Aggref(agg), Some(root)) => match Helper::of(self.s, agg.aggfnoid)? {
                Some(Helper::Ours(helper)) => simplify_aggref(self.s, &mut **root, helper, agg),
                Some(Helper::Called(helper)) => {
                    let request = Request::SimplifyAggref(agg.clone());
                    let answer = helper::ask(self.s, None, helper, request)?;
                    let Some(Answer::Expression(simple)) = answer else {
                        return Ok(Node::Aggref(agg));
                    };
                    Ok(simple)
                }
                None => Ok(Node::Aggref(agg)),
            },
            (node, _) => Ok(node),
        }
    }

    fn distinct(&mut self, mut e: Box<DistinctExpr>) -> SqlResult<Node> {
        e.args = self.list(std::mem::take(&mut e.args))?;
        let nulls = e.args.iter().filter(|a| is_null(a)).count();
        let columns = e.args.iter().filter(|a| !is_const(a)).count();
        if columns == 0 {
            if nulls > 0 {
                return Ok(bool_const(Some(nulls < e.args.len())));
            }
            catalog::set_opfuncid(self.s, e.opno, &mut e.opfuncid)?;
            let equal = self.evaluate_function(
                e.opfuncid,
                (e.opresulttype, -1, e.opcollid),
                e.inputcollid,
                &e.args,
                false,
            )?;
            if let Some(Node::Const(c)) = equal {
                return Ok(match &c.constvalue {
                    Some(equal) => bool_const(Some(!equal.as_bool()?)),
                    None => bool_const(None),
                });
            }
            return Ok(Node::DistinctExpr(e));
        }
        let mut nullable = false;
        for arg in e.args.iter().filter(|a| !is_const(a)) {
            nullable = nullable || !self.is_nonnullable(arg)?;
        }
        if !nullable {
            if nulls > 0 {
                return Ok(bool_const(Some(true)));
            }
            let equal = OpExpr {
                opno: e.opno,
                opfuncid: e.opfuncid,
                opresulttype: pg_type::BOOLOID,
                opretset: e.opretset,
                opcollid: e.opcollid,
                inputcollid: e.inputcollid,
                args: e.args,
                location: e.location,
            };
            let different = negate_clause(self.s, equal.into())?;
            return self.fold(different);
        }
        if nulls > 0 {
            let arg = e.args.into_iter().find(|a| !is_const(a));
            let test = NullTest {
                arg,
                nulltesttype: NullTestType::IsNotNull,
                argisrow: false,
                location: e.location,
            };
            return self.fold(test.into());
        }
        Ok(Node::DistinctExpr(e))
    }

    fn null_if(&mut self, node: Node) -> SqlResult<Node> {
        let typmod = expr_typmod(self.s, &node)?;
        let mut node = self.generic(node)?;
        let Node::NullIfExpr(e) = &mut node else { return Ok(node) };
        // Nothing is equal to a null, so the result is the first one.
        if e.args.iter().any(is_null) {
            let to = relabel(e.opresulttype, typmod, e.opcollid);
            return apply_relabel_type(self.s, e.args.swap_remove(0), to);
        }
        catalog::set_opfuncid(self.s, e.opno, &mut e.opfuncid)?;
        let function = e.opfuncid;
        if e.args.iter().all(is_const) && self.is_safe(function)? {
            return self.evaluate(node);
        }
        Ok(node)
    }

    fn and_or(&mut self, boolop: BoolExprType, args: Vec<Node>) -> SqlResult<Node> {
        let is_or = boolop == BoolExprType::OrExpr;
        let mut waiting = args;
        waiting.reverse();
        let (mut out, mut null) = (Vec::with_capacity(waiting.len()), false);
        while let Some(mut arg) = waiting.pop() {
            if args_of(&arg, boolop).is_none() {
                arg = self.fold(arg)?;
            }
            match arg {
                // The clauses inside one of the same kind come out, before or after they are folded.
                Node::BoolExpr(e) if e.boolop == boolop => waiting.extend(e.args.into_iter().rev()),
                Node::Const(c) => match &c.constvalue {
                    None => null = true,
                    Some(value) if value.as_bool()? == is_or => return Ok(bool_const(Some(is_or))),
                    Some(_) => {}
                },
                arg => out.push(arg),
            }
        }
        if null {
            out.push(bool_const(None));
        }
        Ok(match out.len() {
            0 => bool_const(Some(!is_or)),
            1 => out.swap_remove(0),
            _ if is_or => or_clause(out),
            _ => and_clause(out),
        })
    }

    fn json_constructor(&mut self, mut e: JsonConstructorExpr) -> SqlResult<Node> {
        if e.type_ == JsonConstructorType::JsctorJsonArrayQuery {
            return self.fold(e.func.unwrap_or_default());
        }
        e.args = self.list(e.args)?;
        e.func = self.option(e.func)?;
        // The CaseTestExpr of the coercion is not that of a CASE around it.
        let outer = self.case_value.take();
        e.coercion = self.option(e.coercion)?;
        self.case_value = outer;
        Ok(e.into())
    }

    fn case(&mut self, node: Node) -> SqlResult<Node> {
        let typmod = expr_typmod(self.s, &node)?;
        let Node::CaseExpr(e) = node else { return Ok(node) };
        let CaseExpr { casetype, casecollid, arg, args, mut defresult, location } = *e;
        let mut arg = self.option(arg)?;
        // With a constant to compare, each condition is folded with it inside and the CASE no longer has it.
        let value = if arg.as_ref().is_some_and(is_const) { arg.take() } else { None };
        let outer = std::mem::replace(&mut self.case_value, value);
        let mut whens = Vec::with_capacity(args.len());
        let mut decided = false;
        for when in args {
            let Node::CaseWhen(when) = when else { continue };
            let condition = self.fold(when.expr.unwrap_or_default())?;
            if let Node::Const(c) = &condition {
                match &c.constvalue {
                    Some(value) if value.as_bool()? => decided = true,
                    _ => continue,
                }
            }
            let result = self.option(when.result)?;
            if decided {
                defresult = result;
                break;
            }
            whens.push(CaseWhen { expr: Some(condition), result, location: when.location }.into());
        }
        if !decided {
            defresult = self.option(defresult)?;
        }
        self.case_value = outer;
        if whens.is_empty() {
            let to = relabel(casetype, typmod, casecollid);
            return apply_relabel_type(self.s, defresult.unwrap_or_default(), to);
        }
        Ok(CaseExpr { casetype, casecollid, arg, args: whens, defresult, location }.into())
    }

    fn coalesce(&mut self, node: Node) -> SqlResult<Node> {
        let typmod = expr_typmod(self.s, &node)?;
        let Node::CoalesceExpr(mut e) = node else { return Ok(node) };
        let mut args = Vec::with_capacity(e.args.len());
        for arg in e.args {
            let arg = self.fold(arg)?;
            if is_null(&arg) {
                continue;
            }
            // What comes after one that is never null is not reached.
            let last = is_const(&arg) || self.is_nonnullable(&arg)?;
            args.push(arg);
            if last {
                break;
            }
        }
        match args.len() {
            0 => Ok(constant(self.s, e.coalescetype, -1, e.coalescecollid, None)?.into()),
            1 => {
                let to = relabel(e.coalescetype, typmod, e.coalescecollid);
                apply_relabel_type(self.s, args.swap_remove(0), to)
            }
            _ => {
                e.args = args;
                Ok(CoalesceExpr { ..*e }.into())
            }
        }
    }

    /// Whether a field of a row type is still as an expression says it is.
    fn field_matches(&mut self, type_oid: Oid, e: &FieldSelect) -> SqlResult<bool> {
        if type_oid == pg_type::RECORDOID {
            return Ok(true);
        }
        let base = base_type(self.s, type_oid)?.oid;
        let desc = row_type(self.s, base, -1)?;
        Ok(desc.attribute(e.fieldnum).is_some_and(|field| {
            !field.dropped
                && field.type_oid == e.resulttype
                && field.type_mod == e.resulttypmod
                && field.collation == e.resultcollid
        }))
    }

    fn field_select(&mut self, mut e: Box<FieldSelect>) -> SqlResult<Node> {
        e.arg = self.option(e.arg)?;
        match &e.arg {
            // A field of the whole row of a table is one of its columns.
            Some(Node::Var(v))
                if v.varattno == 0
                    && v.varlevelsup == 0
                    && self.field_matches(v.vartype, &e)? =>
            {
                Ok(Var {
                    varno: v.varno,
                    varattno: e.fieldnum,
                    vartype: e.resulttype,
                    vartypmod: e.resulttypmod,
                    varcollid: e.resultcollid,
                    varnullingrels: v.varnullingrels.clone(),
                    varlevelsup: v.varlevelsup,
                    varreturningtype: v.varreturningtype,
                    varnosyn: u32::try_from(v.varno).unwrap_or(0),
                    varattnosyn: e.fieldnum,
                    location: -1,
                }
                .into())
            }
            Some(Node::RowExpr(row)) => {
                let field = usize::try_from(e.fieldnum).ok().and_then(|n| n.checked_sub(1));
                if let Some(field) = field.and_then(|n| row.args.get(n))
                    && self.field_matches(row.row_typeid, &e)?
                    && e.resulttype == expr_type(self.s, field)?
                    && e.resulttypmod == expr_typmod(self.s, field)?
                    && e.resultcollid == expr_collation(field)?
                {
                    return Ok(field.clone());
                }
                Ok(Node::FieldSelect(e))
            }
            Some(Node::Const(c)) if self.field_matches(c.consttype, &e)? => {
                self.evaluate(Node::FieldSelect(e))
            }
            _ => Ok(Node::FieldSelect(e)),
        }
    }

    fn null_test(&mut self, mut e: NullTest) -> SqlResult<Node> {
        let arg = self.option(e.arg.take())?;
        let wants_null = e.nulltesttype == NullTestType::IsNull;
        if !e.argisrow {
            let is_null = match &arg {
                Some(Node::Const(c)) => Some(c.constvalue.is_none()),
                Some(arg) if self.is_nonnullable(arg)? => Some(false),
                _ => None,
            };
            if let Some(is_null) = is_null {
                return Ok(bool_const(Some(is_null == wants_null)));
            }
            return Ok(NullTest { arg, ..e }.into());
        }
        let row = match arg {
            Some(Node::RowExpr(row)) => row,
            arg => return Ok(NullTest { arg, ..e }.into()),
        };
        // A test of a row is a test of each field, which looks at a field that is a row as a value.
        let mut tests = Vec::with_capacity(row.args.len());
        for field in row.args {
            let is_null = match &field {
                Node::Const(c) => Some(c.constvalue.is_none()),
                field if self.is_nonnullable(field)? => Some(false),
                _ => None,
            };
            match is_null {
                Some(is_null) if is_null != wants_null => return Ok(bool_const(Some(false))),
                Some(_) => {}
                None => {
                    tests.push(NullTest { arg: Some(field), argisrow: false, ..e.clone() }.into())
                }
            }
        }
        Ok(match tests.len() {
            0 => bool_const(Some(true)),
            1 => tests.swap_remove(0),
            _ => and_clause(tests),
        })
    }

    fn boolean_test(&mut self, mut e: BooleanTest) -> SqlResult<Node> {
        let arg = self.fold(e.arg.take().unwrap_or_default())?;
        if let Node::Const(c) = &arg {
            let value = c.constvalue.as_ref().map(|v| v.as_bool()).transpose()?;
            return Ok(bool_const(Some(match e.booltesttype {
                BoolTestType::IsTrue => value == Some(true),
                BoolTestType::IsNotTrue => value != Some(true),
                BoolTestType::IsFalse => value == Some(false),
                BoolTestType::IsNotFalse => value != Some(false),
                BoolTestType::IsUnknown => value.is_none(),
                BoolTestType::IsNotUnknown => value.is_some(),
            })));
        }
        if self.is_nonnullable(&arg)? {
            return Ok(match e.booltesttype {
                BoolTestType::IsTrue | BoolTestType::IsNotFalse => arg,
                BoolTestType::IsFalse | BoolTestType::IsNotTrue => not_clause(arg),
                BoolTestType::IsUnknown => bool_const(Some(false)),
                BoolTestType::IsNotUnknown => bool_const(Some(true)),
            });
        }
        Ok(BooleanTest { arg: Some(arg), ..e }.into())
    }

    fn coerce_to_domain(&mut self, mut e: CoerceToDomain) -> SqlResult<Node> {
        let arg = self.fold(e.arg.take().unwrap_or_default())?;
        if !self.estimate && domain_has_constraints(self.s, e.resulttype)? {
            return Ok(CoerceToDomain { arg: Some(arg), ..e }.into());
        }
        if let Some(root) = &mut self.root
            && !self.estimate
        {
            root.uses_type(e.resulttype);
        }
        let to = RelabelType {
            relabelformat: e.coercionformat,
            location: e.location,
            ..relabel(e.resulttype, e.resulttypmod, e.resultcollid)
        };
        apply_relabel_type(self.s, arg, to)
    }

    fn convert_rowtype(&mut self, mut e: ConvertRowtypeExpr) -> SqlResult<Node> {
        e.arg = match self.option(e.arg)? {
            Some(Node::ConvertRowtypeExpr(inner)) => {
                if e.convertformat == CoercionForm::CoerceImplicitCast {
                    e.convertformat = inner.convertformat;
                }
                inner.arg
            }
            arg => arg,
        };
        let evaluates = e.arg.as_ref().is_some_and(is_const);
        if evaluates { self.evaluate(e.into()) } else { Ok(e.into()) }
    }
}

pub(super) fn is_null(node: &Node) -> bool {
    matches!(node, Node::Const(c) if c.constvalue.is_none())
}

#[cfg(test)]
#[path = "const_fold_tests.rs"]
mod tests;
