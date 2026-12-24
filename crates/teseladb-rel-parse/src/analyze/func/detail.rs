//! Translated from func_get_detail, make_fn_arguments and unify_hypothetical_args of parser/parse_func.c of the reference
//! (see NOTICE).

use teseladb_rel_catalog::forms::PgProc;
use teseladb_rel_catalog::lsyscache::get_function;
use teseladb_rel_catalog::namespace::{
    Candidate, FGC_VARIADIC_FAIL, FunctionSearch, function_candidates,
};
use teseladb_rel_core::ids::{pg_proc, pg_type as t};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{CoercionContext, Node, TypeName, from_text};

use super::candidates::{match_argument_types, select_candidate};
use crate::analyze::coerce::{
    Coercion, CoercionPath, coerce_type, find_coercion_pathway, is_complex, select_common_type,
    select_common_typmod, type_category,
};
use crate::analyze::state::ParseState;
use crate::analyze::type_name::lookup_type_name;

/// What a call is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FuncKind {
    /// A function.
    Normal,
    /// A procedure.
    Procedure,
    /// An aggregate.
    Aggregate,
    /// A window function.
    Window,
}

/// The function of a call.
#[derive(Clone, Debug)]
pub struct Found {
    /// What it is.
    pub kind: FuncKind,
    /// The function.
    pub oid: Oid,
    /// The type of its result.
    pub result: Oid,
    /// Whether it gives rows.
    pub returns_set: bool,
    /// How many of the arguments go in the one that stands for any number.
    pub variadic_count: usize,
    /// The type of the elements of that one, or the invalid identifier.
    pub variadic_type: Oid,
    /// The types it is declared with, in the order of the call, with those that take their default value at the end.
    pub declared: Vec<Oid>,
    /// The default values that are missing in the call.
    pub defaults: Vec<Node>,
}

/// What a name stands for in a call.
#[derive(Clone, Debug)]
pub enum FuncDetail {
    /// Nothing that takes the arguments: the `FGC_` bits say how far the search went.
    NotFound(u32),
    /// More than one, none better than the others.
    Multiple,
    /// The conversion of the only argument to a type.
    Coercion(Oid),
    /// A function.
    Found(Box<Found>),
}

/// How a call is written.
#[derive(Clone, Copy, Debug, Default)]
pub struct CallShape<'a> {
    /// The names of the last arguments.
    pub names: &'a [String],
    /// Whether the last argument is not marked `VARIADIC`.
    pub expand_variadic: bool,
    /// Whether arguments with a default value can be missing.
    pub expand_defaults: bool,
    /// Whether the arguments of output are in the call.
    pub include_out: bool,
}

/// Looks for the function of a call. The arguments are given to see whether it is the conversion of a constant, and to put
/// in those with a name their place; without them neither is done.
pub fn function_detail(
    s: &mut Session,
    name: &[Node],
    args: &mut [Node],
    types: &[Oid],
    shape: CallShape<'_>,
) -> SqlResult<FuncDetail> {
    let search = FunctionSearch {
        nargs: Some(types.len()),
        names: shape.names,
        expand_variadic: shape.expand_variadic,
        expand_defaults: shape.expand_defaults,
        include_out: shape.include_out,
        missing_ok: false,
    };
    let found = function_candidates(s, name, search)?;
    let exact = found.list.iter().position(|c| c.args[..types.len()] == *types);
    let best = match exact {
        Some(n) => found.list.into_iter().nth(n),
        None => {
            if let ([arg], [from], []) = (&*args, types, shape.names)
                && let Some(to) = conversion_type(s, name, arg, *from)?
            {
                return Ok(FuncDetail::Coercion(to));
            }
            let mut fit = match_argument_types(s, types, found.list)?;
            match fit.len() {
                0 | 1 => fit.pop(),
                _ => match select_candidate(s, types, fit)? {
                    None => return Ok(FuncDetail::Multiple),
                    best => best,
                },
            }
        }
    };
    let Some(best) = best else { return Ok(FuncDetail::NotFound(found.flags)) };
    if !best.oid.is_valid() {
        return Ok(FuncDetail::Multiple);
    }
    // `VARIADIC` with names has to be on the argument that stands for any number.
    if !shape.names.is_empty() && !shape.expand_variadic {
        let last = types.len() - 1;
        if best.numbers.as_ref().is_some_and(|n| n[last] != last) {
            return Ok(FuncDetail::NotFound(found.flags | FGC_VARIADIC_FAIL));
        }
    }
    if let Some(numbers) = &best.numbers {
        for (arg, number) in args.iter_mut().zip(numbers) {
            if let Node::NamedArgExpr(arg) = arg {
                arg.argnumber = i32::try_from(*number)
                    .map_err(|_| SqlError::internal("the number of an argument is out of range"))?;
            }
        }
    }
    let form = get_function(s, best.oid)?;
    let kind = match form.prokind {
        pg_proc::PROKIND_AGGREGATE => FuncKind::Aggregate,
        pg_proc::PROKIND_FUNCTION => FuncKind::Normal,
        pg_proc::PROKIND_PROCEDURE => FuncKind::Procedure,
        pg_proc::PROKIND_WINDOW => FuncKind::Window,
        other => {
            let message = format!("unrecognized prokind: {}", char::from(other));
            return Err(SqlError::internal(message));
        }
    };
    Ok(FuncDetail::Found(Box::new(Found {
        kind,
        oid: best.oid,
        result: form.prorettype,
        returns_set: form.proretset,
        variadic_count: best.variadic,
        variadic_type: form.provariadic,
        defaults: missing_defaults(&form, &best)?,
        declared: best.args,
    })))
}

/// The default values a call takes.
fn missing_defaults(form: &PgProc, best: &Candidate) -> SqlResult<Vec<Node>> {
    if best.defaults == 0 {
        return Ok(Vec::new());
    }
    let wrong = || SqlError::internal("not enough default arguments");
    let text = form.proargdefaults.as_ref().ok_or_else(wrong)?;
    let tree = from_text::<Node>(text)
        .map_err(|e| SqlError::internal(format!("the defaults of function {}: {e}", form.oid)))?;
    let Node::List(all) = tree else { return Err(wrong()) };
    let unused = all.len().checked_sub(best.defaults).ok_or_else(wrong)?;
    let Some(numbers) = &best.numbers else {
        return Ok(all.into_iter().skip(unused).collect());
    };
    // With names, the ones missing can be any of them.
    let taken = &numbers[numbers.len() - best.defaults..];
    let first = best.nominal.checked_sub(all.len()).ok_or_else(wrong)?;
    let missing = all.into_iter().enumerate().filter(|(n, _)| taken.contains(&(first + n)));
    Ok(missing.map(|(_, value)| value).collect())
}

/// The type a function of one argument is the conversion to, if it is one. The function of a cast is found by its name.
fn conversion_type(
    s: &mut Session,
    name: &[Node],
    arg: &Node,
    from: Oid,
) -> SqlResult<Option<Oid>> {
    let written =
        TypeName { names: name.to_vec(), typemod: -1, location: -1, ..TypeName::default() };
    // The types of the temporary schema do not count, so that a function that runs as its owner is safe.
    let Some((form, _)) = lookup_type_name(s, &written, false, false, None)? else {
        return Ok(None);
    };
    if !form.typisdefined || form.typrelid.is_valid() {
        return Ok(None);
    }
    let to = form.oid;
    if from == t::UNKNOWNOID && matches!(arg, Node::Const(_)) {
        return Ok(Some(to));
    }
    let is_one = match find_coercion_pathway(s, to, from, CoercionContext::CoercionExplicit)? {
        Some(CoercionPath::Relabel) => true,
        // A row is not made a text by mistake.
        Some(CoercionPath::ViaIo) => {
            let row = from == t::RECORDOID || is_complex(s, from)?;
            !(row && type_category(s, to)? == t::TYPCATEGORY_STRING)
        }
        _ => false,
    };
    Ok(is_one.then_some(to))
}

/// Converts the arguments of a call to the types it is declared with.
pub fn make_arguments(
    s: &mut Session,
    p: &mut ParseState<'_>,
    args: Vec<Node>,
    actual: &[Oid],
    declared: &[Oid],
) -> SqlResult<Vec<Node>> {
    let how = Coercion::unwritten(CoercionContext::CoercionImplicit, -1);
    let mut converted = Vec::with_capacity(args.len());
    for (arg, (from, to)) in args.into_iter().zip(actual.iter().zip(declared)) {
        converted.push(match arg {
            arg if from == to => arg,
            // The name stays above the conversion.
            Node::NamedArgExpr(mut named) => {
                let inner = named.arg.take();
                let inner = inner.ok_or_else(|| SqlError::internal("an argument has no value"))?;
                named.arg = Some(coerce_type(s, p, inner, *from, *to, how)?);
                Node::NamedArgExpr(named)
            }
            arg => coerce_type(s, p, arg, *from, *to, how)?,
        });
    }
    Ok(converted)
}

/// Gives each hypothetical argument of an aggregate the type of the column it is compared with, when it is declared `any`.
pub fn unify_hypothetical_args(
    s: &mut Session,
    p: &mut ParseState<'_>,
    args: &mut [Node],
    aggregated: usize,
    actual: &mut [Oid],
    declared: &[Oid],
) -> SqlResult<()> {
    let direct = args.len() - aggregated;
    let Some(first) = direct.checked_sub(aggregated) else {
        let message = "incorrect number of arguments to hypothetical-set aggregate";
        return Err(SqlError::internal(message));
    };
    let how = Coercion::unwritten(CoercionContext::CoercionImplicit, -1);
    for place in first..direct {
        let column = place + aggregated;
        if declared[place] != declared[column] {
            let message = "hypothetical-set aggregate has inconsistent declared argument types";
            return Err(SqlError::internal(message));
        }
        if declared[place] != t::ANYOID {
            continue;
        }
        // The type of the column counts more: it is better to convert one value than all of them.
        let pair = [args[column].clone(), args[place].clone()];
        let (common, _) = select_common_type(s, p, &pair, "WITHIN GROUP")?;
        let typmod = select_common_typmod(s, &pair, common)?;
        let [of_column, of_place] = pair;
        let how = Coercion { typmod, ..how };
        args[place] = coerce_type(s, p, of_place, actual[place], common, how)?;
        args[column] = coerce_type(s, p, of_column, actual[column], common, how)?;
        (actual[place], actual[column]) = (common, common);
    }
    Ok(())
}
