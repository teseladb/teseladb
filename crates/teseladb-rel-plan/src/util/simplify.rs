//! Translated from `simplify_function`, `expand_function_arguments` and `inline_function` of optimizer/util/clauses.c of the
//! reference (see NOTICE): a call that is worked out now, or whose function leaves its body in its place.

use teseladb_rel_core::ids::{pg_language, pg_proc, pg_type};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::SqlBody;
use teseladb_rel_nodes::{
    CmdType, CoerceViaIO, CoercionForm, CollateExpr, FuncExpr, Node, OpExpr, ParamKind, Query,
    from_text,
};

use super::cast::recheck_cast_function_args;
use super::catalog::{self, BOOLEAN_EQUAL, BOOLEAN_NOT_EQUAL};
use super::clauses::{
    contain_mutable_functions, contain_nonstrict_functions, contain_subplans,
    contain_volatile_functions,
};
use super::const_fold::{Fold, evaluate_expr, is_const, is_null};
use super::cost::{cost_qual_eval, cpu_operator_cost};
use super::expr::{expr_collation, expr_type, expr_typmod};
use super::helper::{self, Answer, Helper, Request};
use super::make::constant;
use super::support::simplify_call;
use super::walk::{Mutate, Walk, mutate, mutate_children, walk, walk_children, walk_list};
use crate::prep::qual::negate_clause;

/// The type of a result, its modifier and its collation.
pub(super) type ResultType = (Oid, i32, Oid);

impl Fold<'_, '_> {
    pub(super) fn func_expr(&mut self, e: Box<FuncExpr>) -> SqlResult<Node> {
        let node = Node::FuncExpr(e);
        let typmod = expr_typmod(self.s, &node)?;
        let Node::FuncExpr(mut e) = node else { return Ok(node) };
        let args = std::mem::take(&mut e.args);
        e.args = self.function_args(e.funcid, e.funcresulttype, args)?;
        let result = (e.funcresulttype, typmod, e.funccollid);
        let simple =
            self.simplify(e.funcid, result, e.inputcollid, &e.args, e.funcvariadic, true)?;
        Ok(simple.unwrap_or(Node::FuncExpr(e)))
    }

    pub(super) fn op_expr(&mut self, mut e: Box<OpExpr>) -> SqlResult<Node> {
        catalog::set_opfuncid(self.s, e.opno, &mut e.opfuncid)?;
        let args = std::mem::take(&mut e.args);
        e.args = self.function_args(e.opfuncid, e.opresulttype, args)?;
        let result = (e.opresulttype, -1, e.opcollid);
        if let Some(simple) =
            self.simplify(e.opfuncid, result, e.inputcollid, &e.args, false, true)?
        {
            return Ok(simple);
        }
        if matches!(e.opno, BOOLEAN_EQUAL | BOOLEAN_NOT_EQUAL)
            && let Some(simple) = simplify_boolean_equality(self.s, e.opno, &e.args)?
        {
            return Ok(simple);
        }
        Ok(Node::OpExpr(e))
    }

    /// `x::text::type` is a call to the output of one type and another to the input of the other.
    pub(super) fn coerce_via_io(&mut self, mut e: Box<CoerceViaIO>) -> SqlResult<Node> {
        let from = expr_type(self.s, e.arg.as_ref().unwrap_or(&Node::Null))?;
        let output = catalog::type_output(self.s, from)?;
        let (input, io_param) = catalog::type_input(self.s, e.resulttype)?;
        let arg = e.arg.take().into_iter().collect();
        let mut args = self.function_args(output, pg_type::CSTRINGOID, arg)?;
        let text = (pg_type::CSTRINGOID, -1, Oid::INVALID);
        if let Some(text) = self.simplify(output, text, Oid::INVALID, &args, false, true)? {
            let word = |s: &mut Session, type_oid, value: Datum| {
                constant(s, type_oid, -1, Oid::INVALID, Some(value)).map(Node::from)
            };
            let input_args = [
                text,
                word(self.s, pg_type::OIDOID, io_param.into())?,
                word(self.s, pg_type::INT4OID, (-1).into())?,
            ];
            let result = (e.resulttype, -1, e.resultcollid);
            if let Some(value) =
                self.simplify(input, result, Oid::INVALID, &input_args, false, false)?
            {
                return Ok(value);
            }
            // The text stays worked out although its reading waits.
            let [text, ..] = input_args;
            args = vec![text];
        }
        e.arg = args.pop();
        Ok(Node::CoerceViaIO(e))
    }

    /// The arguments of a call, in their order, with the defaults of those it does not give, and folded.
    pub(super) fn function_args(
        &mut self,
        function: Oid,
        result: Oid,
        args: Vec<Node>,
    ) -> SqlResult<Vec<Node>> {
        let args = expand_function_arguments(self.s, function, result, args)?;
        self.list(args)
    }

    /// Another expression with the result of a call whose arguments are ready. Without `inline` only a constant will do.
    fn simplify(
        &mut self,
        function: Oid,
        result: ResultType,
        input_collation: Oid,
        args: &[Node],
        variadic: bool,
        inline: bool,
    ) -> SqlResult<Option<Node>> {
        let known = self.evaluate_function(function, result, input_collation, args, variadic)?;
        if known.is_some() || !inline {
            return Ok(known);
        }
        let row = catalog::function_row(self.s, function)?;
        let helper = Helper::of_row(self.s, &row)?;
        if let Some(Helper::Ours(helper)) = helper
            && let Some(simple) = simplify_call(self.s, helper, args)?
        {
            return Ok(Some(simple));
        }
        let call = call(function, result, input_collation, args, variadic);
        if let Some(Helper::Called(helper)) = helper {
            let funcretset = row.bool(pg_proc::PRORETSET)?;
            let request = Request::Simplify(FuncExpr { funcretset, ..call.clone() }.into());
            if let Some(Answer::Expression(simple)) = helper::ask(self.s, None, helper, request)? {
                return Ok(Some(simple));
            }
        }
        self.inline_function(&call)
    }

    /// The result of a call with constant arguments, when it is always the same.
    pub(super) fn evaluate_function(
        &mut self,
        function: Oid,
        result: ResultType,
        input_collation: Oid,
        args: &[Node],
        variadic: bool,
    ) -> SqlResult<Option<Node>> {
        let row = catalog::function_row(self.s, function)?;
        // A row without a type has nowhere to say which one it is.
        if row.bool(pg_proc::PRORETSET)? || row.oid(pg_proc::PRORETTYPE)? == pg_type::RECORDOID {
            return Ok(None);
        }
        let (type_oid, type_mod, collation) = result;
        if row.bool(pg_proc::PROISSTRICT)? && args.iter().any(is_null) {
            return Ok(Some(constant(self.s, type_oid, type_mod, collation, None)?.into()));
        }
        if !args.iter().all(is_const) || !self.is_safe(function)? {
            return Ok(None);
        }
        let call = call(function, result, input_collation, args, variadic);
        evaluate_expr(self.s, call.into(), type_oid, type_mod, collation).map(Some)
    }

    /// The body of a function written in SQL with the arguments of a call inside, when it is one expression and gives the
    /// same that way.
    fn inline_function(&mut self, call: &FuncExpr) -> SqlResult<Option<Node>> {
        let row = catalog::function_row(self.s, call.funcid)?;
        let volatility = row.char(pg_proc::PROVOLATILE)?;
        let strict = row.bool(pg_proc::PROISSTRICT)?;
        if row.oid(pg_proc::PROLANG)? != pg_language::SQLLANGUAGE_ID
            || row.char(pg_proc::PROKIND)? != pg_proc::PROKIND_FUNCTION
            || row.bool(pg_proc::PROSECDEF)?
            || row.bool(pg_proc::PRORETSET)?
            || row.oid(pg_proc::PRORETTYPE)? == pg_type::RECORDOID
            || row.get(pg_proc::PROCONFIG).is_some()
            || row.need(pg_proc::PRONARGS)?.as_i16()? as usize != call.args.len()
            || self.active.contains(&call.funcid)
        {
            return Ok(None);
        }
        let Some(read_body) = self.s.slot::<SqlBody>().0 else { return Ok(None) };
        let name = row.str(pg_proc::PRONAME)?.to_owned();
        let within =
            |error: SqlError| error.within(format!("SQL function \"{name}\" during inlining"));
        let Some(query) = read_body(self.s, call).map_err(within)? else { return Ok(None) };
        let Some(mut body) = only_expression(query) else { return Ok(None) };
        if expr_type(self.s, &body)? != call.funcresulttype {
            return Ok(None);
        }
        // The body cannot change more often than the function says it does, nor give a value for a null.
        let changes = match volatility {
            pg_proc::PROVOLATILE_IMMUTABLE => contain_mutable_functions(self.s, &body)?,
            pg_proc::PROVOLATILE_STABLE => contain_volatile_functions(self.s, &body)?,
            _ => false,
        };
        if changes
            || (strict && contain_nonstrict_functions(self.s, &body)?)
            || contain_context_dependent_node(&call.args)?
        {
            return Ok(None);
        }
        let mut put = PutArgs { args: &call.args, uses: vec![0; call.args.len()] };
        mutate(&mut body, &mut put).map_err(within)?;
        for (arg, uses) in call.args.iter().zip(put.uses) {
            if (uses == 0 && strict) || (uses > 1 && !self.can_repeat(arg)?) {
                return Ok(None);
            }
        }
        let collation = call.funccollid;
        if collation.is_valid() {
            let own = expr_collation(&body)?;
            if own.is_valid() && own != collation {
                body = CollateExpr { arg: Some(body), coll_oid: collation, location: -1 }.into();
            }
        }
        if let Some(root) = &mut self.root {
            root.uses_function(call.funcid);
        }
        self.active.push(call.funcid);
        let folded = self.fold(body).map_err(within);
        self.active.pop();
        folded.map(Some)
    }

    /// Whether an argument can be worked out more than once for each row.
    fn can_repeat(&mut self, arg: &Node) -> SqlResult<bool> {
        if contain_subplans(arg)? {
            return Ok(false);
        }
        let cost = cost_qual_eval(self.s, None, [arg])?;
        Ok(cost.startup + cost.per_tuple <= 10.0 * cpu_operator_cost(self.s)
            && !contain_volatile_functions(self.s, arg)?)
    }
}

fn call(
    funcid: Oid,
    (funcresulttype, _, funccollid): ResultType,
    inputcollid: Oid,
    args: &[Node],
    funcvariadic: bool,
) -> FuncExpr {
    FuncExpr {
        funcid,
        funcresulttype,
        funcretset: false,
        funcvariadic,
        funcformat: CoercionForm::CoerceExplicitCall,
        funccollid,
        inputcollid,
        args: args.to_vec(),
        location: -1,
    }
}

/// `x = true` is `x`, and `x = false` is `NOT x`.
fn simplify_boolean_equality(s: &mut Session, op: Oid, args: &[Node]) -> SqlResult<Option<Node>> {
    let (c, other) = match args {
        [Node::Const(c), other] | [other, Node::Const(c)] => (c, other),
        _ => return Ok(None),
    };
    let Some(value) = &c.constvalue else { return Ok(None) };
    if value.as_bool()? == (op == BOOLEAN_EQUAL) {
        return Ok(Some(other.clone()));
    }
    negate_clause(s, other.clone()).map(Some)
}

/// The expression of a query that is only `SELECT expression`.
fn only_expression(mut query: Query) -> Option<Node> {
    let from = query.jointree.as_ref();
    let simple = query.command_type == CmdType::CmdSelect
        && !query.has_aggs
        && !query.has_window_funcs
        && !query.has_target_sr_fs
        && !query.has_sub_links
        && query.cte_list.is_empty()
        && query.rtable.is_empty()
        && from.is_none_or(|from| from.fromlist.is_empty() && from.quals.is_none())
        && query.group_clause.is_empty()
        && query.grouping_sets.is_empty()
        && query.having_qual.is_none()
        && query.window_clause.is_empty()
        && query.distinct_clause.is_empty()
        && query.sort_clause.is_empty()
        && query.limit_offset.is_none()
        && query.limit_count.is_none()
        && query.set_operations.is_none()
        && query.target_list.len() == 1;
    match query.target_list.pop() {
        Some(Node::TargetEntry(entry)) if simple => entry.expr,
        _ => None,
    }
}

/// Puts the arguments of a call in the place of the parameters of the body.
struct PutArgs<'a> {
    args: &'a [Node],
    uses: Vec<u32>,
}

impl Mutate for PutArgs<'_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        let Node::Param(p) = &*node else { return mutate_children(node, self) };
        if p.paramkind != ParamKind::ParamExtern {
            let kind = p.paramkind as i32;
            return Err(SqlError::internal(format!("unexpected paramkind: {kind}")));
        }
        let place = usize::try_from(p.paramid).ok().and_then(|n| n.checked_sub(1));
        let Some((place, arg)) = place.and_then(|n| Some((n, self.args.get(n)?))) else {
            return Err(SqlError::internal(format!("invalid paramid: {}", p.paramid)));
        };
        self.uses[place] += 1;
        *node = arg.clone();
        Ok(())
    }
}

/// Whether there is a node whose value is given by something outside the expressions.
fn contain_context_dependent_node(args: &[Node]) -> SqlResult<bool> {
    struct Dependent(bool);
    impl Dependent {
        fn inside(&mut self, node: &Option<Node>) -> SqlResult<bool> {
            let outer = std::mem::replace(&mut self.0, true);
            let found = walk(node.as_ref().unwrap_or(&Node::Null), self);
            self.0 = outer;
            found
        }
    }
    impl Walk for Dependent {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::CaseTestExpr(_) => Ok(!self.0),
                Node::CaseExpr(e) if e.arg.is_some() => {
                    let outer = std::mem::replace(&mut self.0, true);
                    let found = walk_children(node, self);
                    self.0 = outer;
                    found
                }
                Node::ArrayCoerceExpr(e) => {
                    Ok(walk_list(&e.arg, self)? || self.inside(&e.elemexpr)?)
                }
                Node::JsonConstructorExpr(e) => Ok(walk_list(&e.args, self)?
                    || walk_list(&e.func, self)?
                    || self.inside(&e.coercion)?),
                node => walk_children(node, self),
            }
        }
    }
    walk_list(args, &mut Dependent(false))
}

/// The arguments of a call in the order of the function, with the defaults of those that are not given.
pub fn expand_function_arguments(
    s: &mut Session,
    function: Oid,
    result: Oid,
    args: Vec<Node>,
) -> SqlResult<Vec<Node>> {
    let row = catalog::function_row(s, function)?;
    let count = row.need(pg_proc::PRONARGS)?.as_i16()? as usize;
    let named = args.iter().any(|arg| matches!(arg, Node::NamedArgExpr(_)));
    if !named && args.len() >= count {
        return Ok(args);
    }
    let defaults = if args.len() < count {
        match from_text(row.str(pg_proc::PROARGDEFAULTS)?) {
            Ok(Node::List(defaults)) => defaults,
            Ok(_) => return Err(SqlError::internal("proargdefaults is not a list")),
            Err(error) => return Err(SqlError::internal(format!("proargdefaults: {error}"))),
        }
    } else {
        Vec::new()
    };
    let args = place_arguments(count, args, defaults)?;
    recheck_cast_function_args(s, function, result, args)
}

/// The arguments in their places, and in those without one the defaults, which are those of the last places.
pub(super) fn place_arguments(
    count: usize,
    args: Vec<Node>,
    defaults: Vec<Node>,
) -> SqlResult<Vec<Node>> {
    let mut places: Vec<Option<Node>> = vec![None; count];
    for (i, arg) in args.into_iter().enumerate() {
        let (place, arg) = match arg {
            Node::NamedArgExpr(e) => (usize::try_from(e.argnumber).ok(), e.arg),
            arg => (Some(i), Some(arg)),
        };
        match place.and_then(|place| places.get_mut(place)) {
            Some(place) => *place = arg,
            None => return Err(SqlError::internal("too many function arguments")),
        }
    }
    let first = count
        .checked_sub(defaults.len())
        .ok_or_else(|| SqlError::internal("too many default arguments"))?;
    for (place, default) in places[first..].iter_mut().zip(defaults) {
        place.get_or_insert(default);
    }
    places
        .into_iter()
        .collect::<Option<_>>()
        .ok_or_else(|| SqlError::internal("not enough default arguments"))
}
