//! Translated from optimizer/util/clauses.c of the reference (see NOTICE): what an expression has inside.

use teseladb_rel_core::ids::{pg_cast, pg_proc, pg_type};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, functions};
use teseladb_rel_data::json::path::path_is_mutable;
use teseladb_rel_nodes::{
    BoolExprType, JsonExpr, Node, OpExpr, Param, ParamKind, Query, ScalarArrayOpExpr,
    SubscriptingRef, XmlExprOp,
};

use super::catalog;
use super::expr::expr_type;
use super::typcache::{base_type, is_true_array, type_ops};
use super::var::{contain_var_clause, contain_var_or_representative};
use super::walk::{
    IGNORE_RC_SUBQUERIES, Walk, walk, walk_children, walk_list, walk_query, walk_query_or_expr,
};

/// A walk that finds the nodes a test accepts, without entering the subqueries.
struct Find<F>(F);

impl<F: FnMut(&Node) -> bool> Walk for Find<F> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        Ok((self.0)(node) || walk_children(node, self)?)
    }
}

fn find(node: &Node, test: impl FnMut(&Node) -> bool) -> SqlResult<bool> {
    walk(node, &mut Find(test))
}

/// Whether there is an aggregate of the level of the expression.
pub fn contain_agg_clause(node: &Node) -> SqlResult<bool> {
    find(node, |n| matches!(n, Node::Aggref(_) | Node::GroupingFunc(_)))
}

/// Whether there is a window function.
pub fn contain_window_function(node: &Node) -> SqlResult<bool> {
    walk_query_or_expr(node, &mut Find(|n: &Node| matches!(n, Node::WindowFunc(_))), 0)
}

/// Whether there is a subquery, planned or not.
pub fn contain_subplans(node: &Node) -> SqlResult<bool> {
    find(node, |n| matches!(n, Node::SubPlan(_) | Node::AlternativeSubPlan(_) | Node::SubLink(_)))
}

/// Whether there is a subquery that is not planned.
pub fn contain_sublink(node: &Node) -> SqlResult<bool> {
    let mut find = Find(|n: &Node| matches!(n, Node::SubLink(_)));
    walk_query_or_expr(node, &mut find, IGNORE_RC_SUBQUERIES)
}

/// Whether there is one of these parameters of execution.
pub fn contain_exec_param(node: &Node, params: &[i32]) -> SqlResult<bool> {
    find(
        node,
        |n| matches!(n, Node::Param(p) if p.paramkind == ParamKind::ParamExec && params.contains(&p.paramid)),
    )
}

/// Asks a question of each function that a node calls by itself, not of those of its arguments.
pub fn check_functions(
    s: &mut Session,
    node: &Node,
    ask: &mut dyn FnMut(&mut Session, Oid) -> SqlResult<bool>,
) -> SqlResult<bool> {
    let mut of_operator = |s: &mut Session, op: Oid, function: Oid| {
        let mut function = function;
        catalog::set_opfuncid(s, op, &mut function)?;
        ask(s, function)
    };
    match node {
        Node::OpExpr(e) => of_operator(s, e.opno, e.opfuncid),
        Node::DistinctExpr(e) => of_operator(s, e.opno, e.opfuncid),
        Node::NullIfExpr(e) => of_operator(s, e.opno, e.opfuncid),
        Node::ScalarArrayOpExpr(e) => of_operator(s, e.opno, e.opfuncid),
        Node::RowCompareExpr(e) => {
            for op in &e.opnos {
                if let Node::OidItem(op) = op
                    && of_operator(s, *op, Oid::INVALID)?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Node::Aggref(e) => ask(s, e.aggfnoid),
        Node::WindowFunc(e) => ask(s, e.winfnoid),
        Node::FuncExpr(e) => ask(s, e.funcid),
        Node::CoerceViaIO(e) => {
            let (input, _) = catalog::type_input(s, e.resulttype)?;
            if ask(s, input)? {
                return Ok(true);
            }
            let from = expr_type(s, e.arg.as_ref().unwrap_or(&Node::Null))?;
            let output = catalog::type_output(s, from)?;
            ask(s, output)
        }
        _ => Ok(false),
    }
}

/// Whether there is a function whose result can change between two calls with the same arguments.
pub fn contain_mutable_functions(s: &mut Session, node: &Node) -> SqlResult<bool> {
    walk(node, &mut Mutable(s))
}

struct Mutable<'a>(&'a mut Session);

impl Walk for Mutable<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        let mutable = &mut |s: &mut Session, f| {
            Ok(catalog::func_volatile(s, f)? != pg_proc::PROVOLATILE_IMMUTABLE)
        };
        if check_functions(self.0, node, mutable)? {
            return Ok(true);
        }
        match node {
            Node::JsonConstructorExpr(e) => {
                for arg in &e.args {
                    let type_oid = expr_type(self.0, arg)?;
                    if !json_output_is_immutable(self.0, type_oid)? {
                        return Ok(true);
                    }
                }
            }
            Node::JsonExpr(e) if json_path_is_mutable(self.0, e)? => return Ok(true),
            Node::SQLValueFunction(_) | Node::NextValueExpr(_) => {
                return Ok(true);
            }
            Node::XmlExpr(e) if !xml_is_immutable(e.op) => return Ok(true),
            _ => {}
        }
        walk_children(node, self)
    }

    fn query(&mut self, query: &Query) -> SqlResult<bool> {
        walk_query(query, self, 0)
    }
}

/// Whether the path of a JSON function may give another result in another session. One that is not a constant may.
fn json_path_is_mutable(s: &mut Session, node: &JsonExpr) -> SqlResult<bool> {
    let Some(Node::Const(path)) = &node.path_spec else { return Ok(true) };
    let Some(path) = &path.constvalue else { return Ok(false) };
    let mut variables = Vec::with_capacity(node.passing_names.len());
    for (name, value) in node.passing_names.iter().zip(&node.passing_values) {
        let Node::String(name) = name else {
            return Err(SqlError::internal("the name of a variable of a path is not a text"));
        };
        variables.push((name.as_str(), expr_type(s, value)?));
    }
    path_is_mutable(s, path, &variables)
}

/// Whether the text of a value in JSON is always the same.
fn json_output_is_immutable(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    let info = base_type(s, type_oid)?;
    Ok(match info.oid {
        pg_type::BOOLOID | pg_type::JSONOID | pg_type::JSONBOID => true,
        pg_type::DATEOID | pg_type::TIMESTAMPOID | pg_type::TIMESTAMPTZOID => false,
        pg_type::ANYARRAYOID | pg_type::ANYCOMPATIBLEARRAYOID | pg_type::RECORDARRAYOID => false,
        _ if info.relation.is_valid() || is_true_array(&info)? => false,
        pg_type::RECORDOID => false,
        oid => {
            let mut function = None;
            if oid >= FIRST_NORMAL_OID
                && let Some(cast) =
                    s.lookup(CacheId::Castsourcetarget, &[oid.into(), pg_type::JSONOID.into()])?
                && cast.char(pg_cast::CASTMETHOD)? == COERCION_METHOD_FUNCTION
            {
                function = Some(cast.oid(pg_cast::CASTFUNC)?).filter(|f| f.is_valid());
            }
            let function = match function {
                Some(function) => function,
                None => catalog::type_output(s, oid)?,
            };
            catalog::func_volatile(s, function)? == pg_proc::PROVOLATILE_IMMUTABLE
        }
    })
}

const FIRST_NORMAL_OID: Oid = Oid(16384);
const COERCION_METHOD_FUNCTION: u8 = b'f';

/// Whether an operation on XML gives always the same: the ones that write values depend on how dates are shown.
pub fn xml_is_immutable(op: XmlExprOp) -> bool {
    !matches!(op, XmlExprOp::IsXmlelement | XmlExprOp::IsXmlforest)
}

/// Whether there is a function whose result can change between two rows.
pub fn contain_volatile_functions(s: &mut Session, node: &Node) -> SqlResult<bool> {
    walk(node, &mut Volatile { s, but_nextval: false })
}

/// The same, but `nextval` does not count.
pub fn contain_volatile_functions_not_nextval(s: &mut Session, node: &Node) -> SqlResult<bool> {
    walk(node, &mut Volatile { s, but_nextval: true })
}

struct Volatile<'a> {
    s: &'a mut Session,
    but_nextval: bool,
}

impl Walk for Volatile<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        let but_nextval = self.but_nextval;
        let volatile = &mut |s: &mut Session, f| {
            Ok(!(but_nextval && f == functions::F_NEXTVAL)
                && catalog::func_volatile(s, f)? == pg_proc::PROVOLATILE_VOLATILE)
        };
        if check_functions(self.s, node, volatile)? {
            return Ok(true);
        }
        if !but_nextval && matches!(node, Node::NextValueExpr(_)) {
            return Ok(true);
        }
        walk_children(node, self)
    }

    fn query(&mut self, query: &Query) -> SqlResult<bool> {
        walk_query(query, self, 0)
    }
}

/// The types that can be read by a subscript give null for a null and for a subscript out of bounds.
fn subscript_is_known(s: &mut Session, e: &SubscriptingRef) -> SqlResult<bool> {
    let handler = s.type_info(e.refcontainertype)?.row.oid(pg_type::TYPSUBSCRIPT)?;
    Ok(matches!(
        handler,
        functions::F_ARRAY_SUBSCRIPT_HANDLER
            | functions::F_RAW_ARRAY_SUBSCRIPT_HANDLER
            | functions::F_JSONB_SUBSCRIPT_HANDLER
    ))
}

/// Whether something in the expression can give a value for a null.
pub fn contain_nonstrict_functions(s: &mut Session, node: &Node) -> SqlResult<bool> {
    walk(node, &mut NonStrict(s))
}

struct NonStrict<'a>(&'a mut Session);

impl Walk for NonStrict<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        match node {
            Node::Aggref(_)
            | Node::GroupingFunc(_)
            | Node::WindowFunc(_)
            | Node::DistinctExpr(_)
            | Node::NullIfExpr(_)
            | Node::SubLink(_)
            | Node::SubPlan(_)
            | Node::AlternativeSubPlan(_)
            | Node::FieldStore(_)
            | Node::CaseExpr(_)
            | Node::ArrayExpr(_)
            | Node::RowExpr(_)
            | Node::RowCompareExpr(_)
            | Node::CoalesceExpr(_)
            | Node::MinMaxExpr(_)
            | Node::XmlExpr(_)
            | Node::NullTest(_)
            | Node::BooleanTest(_)
            | Node::JsonConstructorExpr(_) => return Ok(true),
            Node::BoolExpr(e) if e.boolop != BoolExprType::NotExpr => return Ok(true),
            Node::SubscriptingRef(e) => {
                if e.refassgnexpr.is_some() || !subscript_is_known(self.0, e)? {
                    return Ok(true);
                }
            }
            Node::ScalarArrayOpExpr(e) => {
                if !is_strict_saop(self.0, e, false)? {
                    return Ok(true);
                }
            }
            // The function of the elements is not called for a null array.
            Node::ArrayCoerceExpr(e) => return walk_list(&e.arg, self),
            // The input and output functions are not called for a null.
            Node::CoerceViaIO(_) => {}
            node => {
                let nonstrict = &mut |s: &mut Session, f| Ok(!catalog::func_strict(s, f)?);
                if check_functions(self.0, node, nonstrict)? {
                    return Ok(true);
                }
            }
        }
        walk_children(node, self)
    }
}

/// Whether `x op ANY (array)` is null, or false if that will do, when `x` is null.
pub fn is_strict_saop(s: &mut Session, e: &ScalarArrayOpExpr, false_ok: bool) -> SqlResult<bool> {
    let mut function = e.opfuncid;
    catalog::set_opfuncid(s, e.opno, &mut function)?;
    if !catalog::func_strict(s, function)? {
        return Ok(false);
    }
    if e.use_or && false_ok {
        return Ok(true);
    }
    // With no elements the result is not null whatever `x` is.
    Ok(match e.args.get(1) {
        Some(Node::Const(c)) => match &c.constvalue {
            Some(array) => array_len(array.as_bytes()?) > 0,
            None => false,
        },
        Some(Node::ArrayExpr(a)) => !a.elements.is_empty() && !a.multidims,
        _ => false,
    })
}

/// How many elements an array has, from its header.
pub fn array_len(array: &[u8]) -> usize {
    let word = |i: usize| {
        let bytes = array.get(i * 4..i * 4 + 4).and_then(|b| b.try_into().ok());
        usize::try_from(bytes.map_or(0, i32::from_le_bytes)).unwrap_or(0)
    };
    match word(0) {
        0 => 0,
        dimensions => (0..dimensions).map(|d| word(3 + d)).product(),
    }
}

/// Whether a function that can tell its arguments by its errors is given a column.
pub fn contain_leaked_vars(s: &mut Session, node: &Node) -> SqlResult<bool> {
    walk(node, &mut Leaked(s))
}

struct Leaked<'a>(&'a mut Session);

impl Walk for Leaked<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        match node {
            Node::Var(_)
            | Node::Const(_)
            | Node::Param(_)
            | Node::ArrayExpr(_)
            | Node::FieldSelect(_)
            | Node::FieldStore(_)
            | Node::NamedArgExpr(_)
            | Node::BoolExpr(_)
            | Node::RelabelType(_)
            | Node::CollateExpr(_)
            | Node::CaseExpr(_)
            | Node::CaseWhen(_)
            | Node::CaseTestExpr(_)
            | Node::RowExpr(_)
            | Node::SQLValueFunction(_)
            | Node::NullTest(_)
            | Node::BooleanTest(_)
            | Node::NextValueExpr(_)
            | Node::ReturningExpr(_)
            | Node::List(_)
            // What the lists of a node hold besides expressions.
            | Node::IntItem(_)
            | Node::OidItem(_)
            | Node::String(_) => {}
            Node::FuncExpr(_)
            | Node::OpExpr(_)
            | Node::DistinctExpr(_)
            | Node::NullIfExpr(_)
            | Node::ScalarArrayOpExpr(_)
            | Node::CoerceViaIO(_)
            | Node::ArrayCoerceExpr(_) => {
                let leaks = &mut |s: &mut Session, f| Ok(!catalog::func_leakproof(s, f)?);
                if check_functions(self.0, node, leaks)? && contain_var_or_representative(node)? {
                    return Ok(true);
                }
            }
            Node::SubscriptingRef(e) => {
                let leakproof = e.refassgnexpr.is_none() && subscript_is_known(self.0, e)?;
                if !leakproof && contain_var_or_representative(node)? {
                    return Ok(true);
                }
            }
            Node::RowCompareExpr(e) => {
                for ((op, left), right) in e.opnos.iter().zip(&e.largs).zip(&e.rargs) {
                    let Node::OidItem(op) = op else { continue };
                    let function = catalog::opcode(self.0, *op)?;
                    if !catalog::func_leakproof(self.0, function)?
                        && (contain_var_or_representative(left)?
                            || contain_var_or_representative(right)?)
                    {
                        return Ok(true);
                    }
                }
            }
            Node::MinMaxExpr(e) => {
                let compare = type_ops(self.0, e.minmaxtype)?.compare;
                let leakproof =
                    compare.is_valid() && catalog::func_leakproof(self.0, compare)?;
                if !leakproof {
                    for arg in &e.args {
                        if contain_var_or_representative(arg)? {
                            return Ok(true);
                        }
                    }
                }
            }
            // It is worked out where the cursor is, not by a function.
            Node::CurrentOfExpr(_) => return Ok(false),
            _ => return Ok(true),
        }
        walk_children(node, self)
    }
}

/// `pull_exec_params`: the parameters the plan sets while it runs, each once.
pub fn exec_params(nodes: &[Node]) -> SqlResult<Vec<Param>> {
    struct Params(Vec<Param>);
    impl Walk for Params {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            if let Node::Param(param) = node {
                if param.paramkind == ParamKind::ParamExec && !self.0.contains(param) {
                    self.0.push((**param).clone());
                }
                return Ok(false);
            }
            walk_children(node, self)
        }
    }
    let mut found = Params(Vec::new());
    walk_list(nodes, &mut found)?;
    Ok(found.0)
}

/// Whether an expression has the same value for every row of the query.
pub fn is_pseudo_constant(s: &mut Session, node: &Node) -> SqlResult<bool> {
    Ok(!contain_var_clause(node)? && !contain_volatile_functions(s, node)?)
}

/// Turns an operator and its arguments round.
pub fn commute(s: &mut Session, e: &mut OpExpr) -> SqlResult<()> {
    if e.args.len() != 2 {
        return Err(SqlError::internal("cannot commute non-binary-operator clause"));
    }
    let commutator = catalog::commutator(s, e.opno)?;
    if !commutator.is_valid() {
        return Err(SqlError::internal(format!(
            "could not find commutator for operator {}",
            e.opno
        )));
    }
    (e.opno, e.opfuncid) = (commutator, Oid::INVALID);
    e.args.swap(0, 1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::make::{and_clause, constant, not_clause};
    use teseladb_rel_core::{FnTable, array::Array, ids::pg_type::INT4OID, ids::pg_type::TEXTOID};
    use teseladb_rel_nodes::{
        ArrayExpr, CoerceViaIO, FuncExpr, JsonConstructorExpr, MinMaxExpr, NextValueExpr, SubLink,
        Var,
    };
    use teseladb_rel_testkit::Kit;

    fn var(vartype: Oid) -> Node {
        Var { varno: 1, varattno: 1, vartype, ..Var::default() }.into()
    }

    fn call(funcid: Oid, args: Vec<Node>) -> Node {
        FuncExpr { funcid, args, ..FuncExpr::default() }.into()
    }

    fn op(opno: u32) -> OpExpr {
        OpExpr {
            opno: Oid(opno),
            args: vec![var(INT4OID), call(functions::F_NOW, vec![])],
            ..OpExpr::default()
        }
    }

    #[test]
    fn a_stable_function_is_mutable_and_not_volatile() {
        let s = &mut Kit::new(&[]).session;
        let now = call(functions::F_NOW, vec![]);
        assert_eq!(contain_mutable_functions(s, &now), Ok(true));
        assert_eq!(contain_volatile_functions(s, &now), Ok(false));
        let random = and_clause(vec![call(functions::F_RANDOM_, vec![])]);
        assert_eq!(contain_volatile_functions(s, &random), Ok(true));
        assert_eq!(is_pseudo_constant(s, &now), Ok(true));
        assert_eq!(is_pseudo_constant(s, &random), Ok(false));
    }

    #[test]
    fn a_volatile_function_is_found_inside_a_subquery() {
        let s = &mut Kit::new(&[]).session;
        let random = call(functions::F_RANDOM_, vec![]);
        let query = Query { target_list: vec![random], ..Query::default() };
        let link = SubLink { subselect: Some(query.into()), ..SubLink::default() };
        assert_eq!(contain_volatile_functions(s, &link.into()), Ok(true));
    }

    #[test]
    fn nextval_is_left_out_when_asked() {
        let s = &mut Kit::new(&[]).session;
        for node in [call(functions::F_NEXTVAL, vec![]), NextValueExpr::default().into()] {
            assert_eq!(contain_volatile_functions(s, &node), Ok(true));
            assert_eq!(contain_volatile_functions_not_nextval(s, &node), Ok(false));
        }
    }

    #[test]
    fn a_cast_by_text_asks_both_functions() {
        let s = &mut Kit::new(&[]).session;
        let mut cast = |from, resulttype| {
            let node = CoerceViaIO { arg: Some(var(from)), resulttype, ..CoerceViaIO::default() };
            contain_mutable_functions(s, &node.into())
        };
        assert_eq!(cast(INT4OID, TEXTOID), Ok(false));
        assert_eq!(cast(pg_type::TIMESTAMPTZOID, TEXTOID), Ok(true));
        assert_eq!(cast(TEXTOID, pg_type::DATEOID), Ok(true));
    }

    #[test]
    fn a_date_in_json_depends_on_the_session() {
        let s = &mut Kit::new(&[]).session;
        let mut json = |type_oid| {
            let node =
                JsonConstructorExpr { args: vec![var(type_oid)], ..JsonConstructorExpr::default() };
            contain_mutable_functions(s, &node.into())
        };
        assert_eq!((json(INT4OID), json(pg_type::BOOLOID)), (Ok(false), Ok(false)));
        assert_eq!((json(pg_type::DATEOID), json(pg_type::INT4ARRAYOID)), (Ok(true), Ok(true)));
    }

    #[test]
    fn a_path_depends_on_the_session_when_its_dates_do() {
        let mut table = FnTable::default();
        teseladb_rel_data::register(&mut table);
        let s = &mut Kit::with_table(table).session;
        let mut query = |path: Option<&str>, passing_values: Vec<Node>| {
            let read = functions::F_JSONPATH_IN;
            let path =
                path.map(|p| s.call(read, Oid::INVALID, &[Some(p.into())]).unwrap().unwrap());
            let path = constant(s, pg_type::JSONPATHOID, -1, Oid::INVALID, path).unwrap();
            let passing_names = passing_values.iter().map(|_| Node::String("x".into())).collect();
            let path_spec = Some(path.into());
            let node = JsonExpr { path_spec, passing_names, passing_values, ..JsonExpr::default() };
            contain_mutable_functions(s, &node.into())
        };
        assert_eq!(query(None, vec![]), Ok(false));
        assert_eq!(query(Some("$.a[0]"), vec![]), Ok(false));
        assert_eq!(query(Some("$.time()"), vec![]), Ok(true));
        assert_eq!(query(Some("$.datetime() < $x"), vec![var(INT4OID)]), Ok(false));
        assert_eq!(query(Some("$.datetime() < $x"), vec![var(pg_type::TIMETZOID)]), Ok(true));
        let node = JsonExpr { path_spec: Some(var(pg_type::JSONPATHOID)), ..JsonExpr::default() };
        assert_eq!(contain_mutable_functions(s, &node.into()), Ok(true));
    }

    #[test]
    fn only_not_is_strict_among_the_boolean_clauses() {
        let s = &mut Kit::new(&[]).session;
        let less = Node::from(OpExpr { opno: Oid(97), args: vec![], ..OpExpr::default() });
        assert_eq!(contain_nonstrict_functions(s, &not_clause(less.clone())), Ok(false));
        assert_eq!(contain_nonstrict_functions(s, &and_clause(vec![less])), Ok(true));
    }

    #[test]
    fn any_over_an_array_is_strict_when_the_array_has_elements() {
        let s = &mut Kit::new(&[]).session;
        let layout = s.type_info(INT4OID).unwrap().layout;
        let mut array = |values: &[i32]| {
            let values = values.iter().map(|v| Some((*v).into())).collect();
            let value = Array::vector(INT4OID, values).to_datum(layout).unwrap();
            constant(s, pg_type::INT4ARRAYOID, -1, Oid::INVALID, Some(value)).unwrap().into()
        };
        let (some, none): (Node, Node) = (array(&[1, 2]), array(&[]));
        let mut strict = |right: Node, use_or, false_ok| {
            let args = vec![var(INT4OID), right];
            let e =
                ScalarArrayOpExpr { opno: Oid(96), use_or, args, ..ScalarArrayOpExpr::default() };
            is_strict_saop(s, &e, false_ok).unwrap()
        };
        assert!(strict(some, false, false));
        assert!(!strict(none.clone(), true, false));
        assert!(strict(none.clone(), true, true));
        assert!(!strict(none, false, true));
        let of_columns = ArrayExpr { elements: vec![var(INT4OID)], ..ArrayExpr::default() };
        assert!(strict(of_columns.clone().into(), false, false));
        assert!(!strict(ArrayExpr { multidims: true, ..of_columns }.into(), false, false));
    }

    #[test]
    fn a_function_that_can_tell_its_arguments_leaks_them() {
        let s = &mut Kit::new(&[]).session;
        assert_eq!(contain_leaked_vars(s, &op(97).into()), Ok(false));
        let division = |arg| call(functions::F_INT4DIV, vec![arg]);
        assert_eq!(contain_leaked_vars(s, &division(var(INT4OID))), Ok(true));
        let one = constant(s, INT4OID, -1, Oid::INVALID, Some(1.into())).unwrap();
        assert_eq!(contain_leaked_vars(s, &division(one.into())), Ok(false));
        let least =
            MinMaxExpr { minmaxtype: INT4OID, args: vec![var(INT4OID)], ..MinMaxExpr::default() };
        assert_eq!(contain_leaked_vars(s, &least.into()), Ok(false));
        // What is not known is taken to leak.
        assert_eq!(contain_leaked_vars(s, &SubLink::default().into()), Ok(true));
    }

    #[test]
    fn a_commuted_operator_has_its_arguments_the_other_way() {
        let s = &mut Kit::new(&[]).session;
        let mut e = op(97);
        commute(s, &mut e).unwrap();
        assert_eq!((e.opno, &e.args[1]), (Oid(521), &var(INT4OID)));
        e.args.pop();
        assert_eq!(
            commute(s, &mut e).unwrap_err().message,
            "cannot commute non-binary-operator clause"
        );
    }
}
