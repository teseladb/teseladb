//! Translated from ParseFuncOrColumn and ParseComplexProjection of parser/parse_func.c and transformFuncCall of
//! parser/parse_expr.c of the reference (see NOTICE): a call, or the field of a row written like one.

use teseladb_rel_catalog::describe::regtypes::FUNC_MAX_ARGS;
use teseladb_rel_catalog::forms::{Form, PgAggregate};
use teseladb_rel_catalog::lsyscache::{format_type_be, get_array_type, get_base_element_type};
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_core::ids::{CacheId, pg_aggregate as agg, pg_type as t};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    Aggref, ArrayExpr, CoercionContext, CoercionForm, FuncCall, FuncExpr, NO_NULLTREATMENT, Node,
    WindowFunc, expr_location, list_location,
};

use super::{
    CallShape, Found, FuncDetail, FuncKind, check_set_placement, function_detail,
    function_signature, make_arguments, not_found, too_many_arguments, unify_hypothetical_args,
};
use crate::analyze::agg::{transform_aggregate_call, transform_window_call};
use crate::analyze::clause::transform_condition;
use crate::analyze::coerce::{Coercion, coerce_type, enforce_generic_type_consistency, is_complex};
use crate::analyze::expr::{needed, recurse, transform_expr};
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::find_item_column;
use crate::analyze::result::expr_result_type;
use crate::analyze::state::{ParseState, RowSource};
use crate::analyze::target_list::{field, record_desc};

/// The analysis of a call written in an expression.
pub(crate) fn transform_call(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut call: FuncCall,
) -> SqlResult<Node> {
    let before = p.top.last_set;
    let mut args = Vec::with_capacity(call.args.len());
    for arg in std::mem::take(&mut call.args) {
        args.push(recurse(s, p, arg)?);
    }
    // The arguments of `WITHIN GROUP` are of the call too.
    if call.agg_within_group {
        for by in &call.agg_order {
            let Node::SortBy(by) = by else { return needed(None) };
            args.push(transform_expr(s, p, needed(by.node.clone())?, ExprKind::OrderBy)?);
        }
    }
    let name = std::mem::take(&mut call.funcname);
    needed(parse_call(s, p, &name, args, before, How::Call(call))?)
}

/// The field of a row, or the function of one argument, a name after a dot stands for. `None` when there is neither.
pub fn column_of(
    s: &mut Session,
    p: &mut ParseState<'_>,
    name: &str,
    value: Node,
    before: Option<RowSource>,
    location: i32,
) -> SqlResult<Option<Node>> {
    parse_call(s, p, &[Node::string(name)], vec![value], before, How::Column(location))
}

/// How a function is called.
#[derive(Debug)]
pub enum How {
    /// As a column, at this place.
    Column(i32),
    /// In an expression.
    Call(FuncCall),
    /// By `CALL`.
    Procedure(FuncCall),
}

/// What the errors say of a call.
struct Written<'a> {
    name: &'a [Node],
    names: &'a [String],
    types: &'a [Oid],
    location: i32,
}

impl Written<'_> {
    fn name(&self) -> String {
        name_list_to_string(self.name)
    }

    fn signature(&self, s: &mut Session) -> SqlResult<String> {
        function_signature(s, &self.name(), self.names, self.types)
    }

    fn error(&self, p: &ParseState<'_>, code: SqlState, message: String) -> SqlError {
        p.error(code, message, self.location)
    }

    fn wrong(&self, p: &ParseState<'_>, message: String) -> SqlError {
        self.error(p, states::WRONG_OBJECT_TYPE, message)
    }
}

/// The names of the last arguments of a call.
fn argument_names(p: &ParseState<'_>, args: &[Node]) -> SqlResult<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for arg in args {
        if let Node::NamedArgExpr(named) = arg {
            let name = named.name.clone().unwrap_or_default();
            if names.contains(&name) {
                let message = format!("argument name \"{name}\" used more than once");
                return Err(p.error(states::SYNTAX_ERROR, message, named.location));
            }
            names.push(name);
        } else if !names.is_empty() {
            let message = "positional argument cannot follow named argument";
            return Err(p.error(states::SYNTAX_ERROR, message, expr_location(arg)));
        }
    }
    Ok(names)
}

/// The expression of a call with its arguments analysed. `None` only for a name that is no column.
pub fn parse_call(
    s: &mut Session,
    p: &mut ParseState<'_>,
    name: &[Node],
    mut args: Vec<Node>,
    before: Option<RowSource>,
    how: How,
) -> SqlResult<Option<Node>> {
    let (is_column, procedure, mut call) = match how {
        How::Column(location) => {
            let ignore_nulls = NO_NULLTREATMENT;
            (true, false, FuncCall { location, ignore_nulls, ..FuncCall::default() })
        }
        How::Call(call) => (false, false, call),
        How::Procedure(call) => (false, true, call),
    };
    let location = call.location;
    let filter = call.agg_filter.take();
    let filter = transform_condition(s, p, filter, ExprKind::Filter, "FILTER")?;
    if args.len() > FUNC_MAX_ARGS {
        return Err(p.at(too_many_arguments(), location));
    }
    let mut types = Vec::with_capacity(args.len());
    for arg in &args {
        types.push(expr_type(s, arg)?);
    }
    if !is_column && !call.agg_within_group {
        // A parameter of type `void` is the result of a function called with no arguments.
        let given = args.into_iter().zip(types);
        (args, types) =
            given.filter(|(arg, of)| *of != t::VOIDOID || !matches!(arg, Node::Param(_))).unzip();
    }
    let names = argument_names(p, &args)?;
    let projection = types.len() == 1
        && !procedure
        && call.agg_order.is_empty()
        && filter.is_none()
        && !call.agg_star
        && !call.agg_distinct
        && call.over.is_none()
        && !call.func_variadic
        && names.is_empty()
        && name.len() == 1
        && (types[0] == t::RECORDOID || is_complex(s, types[0])?);
    let field_name = name.first().and_then(Node::as_string).unwrap_or_default();
    if projection
        && is_column
        && let Some(found) = project(s, p, field_name, &args[0], location)?
    {
        return Ok(Some(found));
    }
    let shape = CallShape {
        names: &names,
        expand_variadic: !call.func_variadic,
        expand_defaults: true,
        include_out: procedure,
    };
    let detail = function_detail(s, name, &mut args, &types, shape);
    let detail = detail.map_err(|e| p.called_at(e, location))?;
    let written = Written { name, names: &names, types: &types, location };
    check_kind(s, p, &written, &detail, procedure)?;
    let is_plain = match &detail {
        FuncDetail::Coercion(_) => true,
        FuncDetail::Found(found) => matches!(found.kind, FuncKind::Normal | FuncKind::Procedure),
        _ => false,
    };
    if is_plain {
        check_plain(p, &written, &call, filter.is_some())?;
    }
    let found = match detail {
        FuncDetail::Found(found) => *found,
        FuncDetail::Coercion(to) => {
            let how = Coercion {
                typmod: -1,
                context: CoercionContext::CoercionExplicit,
                form: CoercionForm::CoerceExplicitCall,
                location,
            };
            let arg = needed(args.pop())?;
            return coerce_type(s, p, arg, types[0], to, how).map(Some);
        }
        _ if is_column => return Ok(None),
        FuncDetail::Multiple => {
            let what = if procedure { "procedure" } else { "function" };
            let message = format!("{what} {} is not unique", written.signature(s)?);
            let error = written.error(p, states::AMBIGUOUS_FUNCTION, message);
            return Err(error
                .detail(format!("Could not choose a best candidate {what}."))
                .hint("You might need to add explicit type casts."));
        }
        FuncDetail::NotFound(flags) => {
            if projection && let Some(found) = project(s, p, field_name, &args[0], location)? {
                return Ok(Some(found));
            }
            let misplaced = call.agg_order.len() > 1 && !call.agg_within_group;
            let what = if procedure && !misplaced { "procedure" } else { "function" };
            let message = format!("{what} {} does not exist", written.signature(s)?);
            let error = written.error(p, states::UNDEFINED_FUNCTION, message);
            return Err(if misplaced {
                error
                    .detail("No aggregate function matches the given name and argument types.")
                    .hint("Perhaps you misplaced ORDER BY; ORDER BY must appear after all regular arguments of the aggregate.")
            } else {
                not_found(flags, !names.is_empty(), procedure, error)
            });
        }
    };
    let mut aggkind = 0;
    let mut found = found;
    let mut actual = types.clone();
    match found.kind {
        FuncKind::Aggregate => {
            aggkind = check_aggregate(s, p, &written, &call, &found)?;
            if aggkind == agg::AGGKIND_HYPOTHETICAL {
                let aggregated = call.agg_order.len();
                unify_hypothetical_args(s, p, &mut args, aggregated, &mut actual, &found.declared)?;
            }
        }
        FuncKind::Window => {
            if call.over.is_none() {
                let message = format!("window function {} requires an OVER clause", written.name());
                return Err(written.wrong(p, message));
            }
            if call.agg_within_group {
                let message =
                    format!("window function {} cannot have WITHIN GROUP", written.name());
                return Err(written.wrong(p, message));
            }
        }
        FuncKind::Normal | FuncKind::Procedure => {}
    }
    for value in &found.defaults {
        if actual.len() >= FUNC_MAX_ARGS {
            return Err(p.at(too_many_arguments(), location));
        }
        actual.push(expr_type(s, value)?);
    }
    let result =
        enforce_generic_type_consistency(s, &actual, &mut found.declared, found.result, false)?;
    let internal = |p: &ParseState<'_>, what: &str| {
        let message = format!("functions {what} type \"internal\" cannot be called explicitly");
        Err(written.error(p, states::FEATURE_NOT_SUPPORTED, message))
    };
    if found.declared.contains(&t::INTERNALOID) {
        return internal(p, "accepting");
    }
    if result == t::INTERNALOID {
        return internal(p, "returning");
    }
    args = make_arguments(s, p, args, &actual, &found.declared)?;
    let variadic = gather_variadic(s, p, &mut args, &actual, &found, call.func_variadic)?;
    if found.returns_set {
        check_set_placement(p, before, location)?;
    }
    let made: Node = match (found.kind, call.over.take()) {
        (FuncKind::Normal | FuncKind::Procedure, _) => FuncExpr {
            funcid: found.oid,
            funcresulttype: result,
            funcretset: found.returns_set,
            funcvariadic: variadic,
            funcformat: call.funcformat,
            args,
            location,
            ..FuncExpr::default()
        }
        .into(),
        (FuncKind::Aggregate, None) => {
            check_aggregate_arguments(p, &written, &args, &call)?;
            if found.returns_set {
                let message = "aggregates cannot return sets".to_owned();
                return Err(written.error(p, states::INVALID_FUNCTION_DEFINITION, message));
            }
            if !names.is_empty() {
                let message = "aggregates cannot use named arguments".to_owned();
                return Err(written.error(p, states::FEATURE_NOT_SUPPORTED, message));
            }
            let made = Aggref {
                aggfnoid: found.oid,
                aggtype: result,
                aggfilter: filter,
                aggstar: call.agg_star,
                aggvariadic: variadic,
                aggkind,
                aggno: -1,
                aggtransno: -1,
                location,
                ..Aggref::default()
            };
            transform_aggregate_call(s, p, made, args, call.agg_order, call.agg_distinct)?.into()
        }
        (kind, over) => {
            let winagg = kind == FuncKind::Aggregate;
            check_window_call(p, &written, &args, &call, winagg, filter.is_some())?;
            if let Some(last) = p.top.last_set.filter(|last| Some(*last) != before) {
                let message = "window function calls cannot contain set-returning function calls";
                let error = p.error(states::FEATURE_NOT_SUPPORTED, message, last.location);
                return Err(error.hint(
                    "You might be able to move the set-returning function into a LATERAL FROM item.",
                ));
            }
            if found.returns_set {
                let message = "window functions cannot return sets".to_owned();
                return Err(written.error(p, states::INVALID_FUNCTION_DEFINITION, message));
            }
            let made = WindowFunc {
                winfnoid: found.oid,
                wintype: result,
                args,
                winstar: call.agg_star,
                winagg,
                aggfilter: filter,
                ignore_nulls: call.ignore_nulls,
                location,
                ..WindowFunc::default()
            };
            let over = over.ok_or_else(|| SqlError::internal("a window is missing"))?;
            transform_window_call(p, made, *over)?.into()
        }
    };
    if found.returns_set {
        p.found_set(expr_location(&made));
    }
    Ok(Some(made))
}

/// Fails for a function called by `CALL` and for a procedure called in an expression.
fn check_kind(
    s: &mut Session,
    p: &ParseState<'_>,
    written: &Written<'_>,
    detail: &FuncDetail,
    procedure: bool,
) -> SqlResult<()> {
    let is_procedure = match detail {
        FuncDetail::Found(found) => found.kind == FuncKind::Procedure,
        FuncDetail::Coercion(_) => false,
        _ => return Ok(()),
    };
    if is_procedure == procedure {
        return Ok(());
    }
    let signature = written.signature(s)?;
    Err(if procedure {
        let error = written.wrong(p, format!("{signature} is not a procedure"));
        error.hint("To call a function, use SELECT.")
    } else {
        let error = written.wrong(p, format!("{signature} is a procedure"));
        error.hint("To call a procedure, use CALL.")
    })
}

/// Fails for a function that is no aggregate with what only an aggregate has.
fn check_plain(
    p: &ParseState<'_>,
    written: &Written<'_>,
    call: &FuncCall,
    filter: bool,
) -> SqlResult<()> {
    let name = written.name();
    let message = if call.agg_star {
        format!("{name}(*) specified, but {name} is not an aggregate function")
    } else if call.agg_distinct {
        format!("DISTINCT specified, but {name} is not an aggregate function")
    } else if call.agg_within_group {
        format!("WITHIN GROUP specified, but {name} is not an aggregate function")
    } else if !call.agg_order.is_empty() {
        format!("ORDER BY specified, but {name} is not an aggregate function")
    } else if filter {
        format!("FILTER specified, but {name} is not an aggregate function")
    } else if call.over.is_some() {
        format!("OVER specified, but {name} is not a window function nor an aggregate function")
    } else if call.ignore_nulls != NO_NULLTREATMENT {
        format!("RESPECT/IGNORE NULLS specified, but {name} is not a window function")
    } else {
        return Ok(());
    };
    Err(written.wrong(p, message))
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "argument" } else { "arguments" }
}

/// Checks that an aggregate is called as its kind is, which it gives.
fn check_aggregate(
    s: &mut Session,
    p: &ParseState<'_>,
    written: &Written<'_>,
    call: &FuncCall,
    found: &Found,
) -> SqlResult<u8> {
    let row = s.lookup(CacheId::Aggfnoid, &[found.oid.into()])?;
    let row = row.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for aggregate {}", found.oid))
    })?;
    let form = PgAggregate::of(&row)?;
    let name = written.name();
    if form.aggkind == agg::AGGKIND_NORMAL {
        if call.agg_within_group {
            let message =
                format!("{name} is not an ordered-set aggregate, so it cannot have WITHIN GROUP");
            return Err(written.wrong(p, message));
        }
    } else {
        if !call.agg_within_group {
            let message = format!("WITHIN GROUP is required for ordered-set aggregate {name}");
            return Err(written.wrong(p, message));
        }
        if call.over.is_some() {
            let message = format!("OVER is not supported for ordered-set aggregate {name}");
            return Err(written.error(p, states::FEATURE_NOT_SUPPORTED, message));
        }
        let needed = usize::try_from(form.aggnumdirectargs).unwrap_or_default();
        let hypothetical = form.aggkind == agg::AGGKIND_HYPOTHETICAL;
        if let Some(hint) = direct_arguments(&name, written, call, found, needed, hypothetical) {
            let message = format!("function {} does not exist", written.signature(s)?);
            return Err(written.error(p, states::UNDEFINED_FUNCTION, message).hint(hint));
        }
    }
    if call.ignore_nulls != NO_NULLTREATMENT {
        let message = "aggregate functions do not accept RESPECT/IGNORE NULLS".to_owned();
        return Err(written.wrong(p, message));
    }
    Ok(form.aggkind)
}

/// What is wrong in the number of the direct arguments, those outside `WITHIN GROUP`.
fn direct_arguments(
    name: &str,
    written: &Written<'_>,
    call: &FuncCall,
    found: &Found,
    needed: usize,
    hypothetical: bool,
) -> Option<String> {
    let given = written.types.len();
    let aggregated = call.agg_order.len();
    let direct = given - aggregated;
    let variadic = found.variadic_count;
    // With any number of arguments, those that stand for it are one.
    let declared = if variadic > 1 { given - (variadic - 1) } else { given };
    if !found.variadic_type.is_valid() || needed < declared {
        return (direct != needed).then(|| {
            let what = plural(needed);
            format!("There is an ordered-set aggregate {name}, but it requires {needed} direct {what}, not {direct}.")
        });
    }
    if hypothetical {
        return (variadic != 2 * aggregated).then(|| {
            let here = variadic as i64 - aggregated as i64;
            format!("To use the hypothetical-set aggregate {name}, the number of hypothetical direct arguments (here {here}) must match the number of ordering columns (here {aggregated}).")
        });
    }
    (variadic <= aggregated).then(|| {
        let what = plural(needed);
        format!("There is an ordered-set aggregate {name}, but it requires at least {needed} direct {what}.")
    })
}

/// Puts in an array the arguments that go in the one that stands for any number. Whether the last argument is an array.
fn gather_variadic(
    s: &mut Session,
    p: &ParseState<'_>,
    args: &mut Vec<Node>,
    actual: &[Oid],
    found: &Found,
    written: bool,
) -> SqlResult<bool> {
    let any = found.variadic_type == t::ANYOID;
    if found.variadic_count > 0 && !any {
        // The default values are not in the call.
        let elements = args.split_off(args.len() - found.variadic_count);
        let element = expr_type(s, elements.first().unwrap_or(&Node::Null))?;
        let array = get_array_type(s, element)?;
        let location = list_location(&elements);
        if !array.is_valid() {
            let of = format_type_be(s, element)?;
            let message = format!("could not find array type for data type {of}");
            return Err(p.error(states::UNDEFINED_OBJECT, message, location));
        }
        let made = ArrayExpr {
            array_typeid: array,
            element_typeid: element,
            elements,
            location,
            ..ArrayExpr::default()
        };
        args.push(made.into());
        return Ok(true);
    }
    let variadic = written && found.variadic_type.is_valid();
    if any
        && variadic
        && let Some(last) = args.last()
        && !get_base_element_type(s, actual[args.len() - 1])?.is_valid()
    {
        let message = "VARIADIC argument must be an array";
        return Err(p.error(states::DATATYPE_MISMATCH, message, expr_location(last)));
    }
    Ok(variadic)
}

fn check_aggregate_arguments(
    p: &ParseState<'_>,
    written: &Written<'_>,
    args: &[Node],
    call: &FuncCall,
) -> SqlResult<()> {
    if args.len() > FUNC_MAX_ARGS - 1 {
        let message = format!("aggregates cannot have more than {} arguments", FUNC_MAX_ARGS - 1);
        return Err(written.error(p, states::TOO_MANY_ARGUMENTS, message));
    }
    if args.is_empty() && !call.agg_star && !call.agg_within_group {
        let name = written.name();
        let message = format!("{name}(*) must be used to call a parameterless aggregate function");
        return Err(written.wrong(p, message));
    }
    Ok(())
}

fn check_window_call(
    p: &ParseState<'_>,
    written: &Written<'_>,
    args: &[Node],
    call: &FuncCall,
    winagg: bool,
    filter: bool,
) -> SqlResult<()> {
    let refused =
        |message: &str| Err(written.error(p, states::FEATURE_NOT_SUPPORTED, message.to_owned()));
    if call.agg_distinct {
        return refused("DISTINCT is not implemented for window functions");
    }
    if winagg {
        check_aggregate_arguments(p, written, args, call)?;
    }
    if !call.agg_order.is_empty() {
        return refused("aggregate ORDER BY is not implemented for window functions");
    }
    if !winagg && filter {
        return refused("FILTER is not implemented for non-aggregate window functions");
    }
    Ok(())
}

/// The field of a row, if it has it.
fn project(
    s: &mut Session,
    p: &mut ParseState<'_>,
    name: &str,
    row: &Node,
    location: i32,
) -> SqlResult<Option<Node>> {
    let desc = match row {
        // That of a table is its column itself.
        Node::Var(var) if var.varattno == 0 => {
            let item = p.item_of(var).cloned();
            let item =
                item.ok_or_else(|| SqlError::internal("nsitem not found (internal error)"))?;
            let up = var.varlevelsup;
            let found = find_item_column(s, p, &item, up, name, location)?;
            return Ok(found.map(Node::from));
        }
        Node::Var(var) if var.vartype == t::RECORDOID => Some(record_desc(s, p, var)?),
        row => expr_result_type(s, row)?.desc,
    };
    let Some(desc) = desc else { return Ok(None) };
    let found = desc.attributes.iter().position(|a| !a.dropped && &*a.name == name);
    Ok(found.map(|n| field(row, n, &desc.attributes[n]).into()))
}
