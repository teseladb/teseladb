//! Translated from LookupFuncName, LookupFuncWithArgs and the messages of parser/parse_func.c of the reference (see
//! NOTICE). The function a command names.

use teseladb_rel_catalog::describe::regtypes::FUNC_MAX_ARGS;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_func_prokind};
use teseladb_rel_catalog::namespace::{
    FGC_ARGCOUNT_MATCH, FGC_ARGNAMES_ALL, FGC_ARGNAMES_MATCH, FGC_ARGNAMES_NONDUP,
    FGC_ARGNAMES_VALID, FGC_NAME_EXISTS, FGC_NAME_VISIBLE, FGC_SCHEMA_GIVEN, FGC_VARIADIC_FAIL,
    FunctionSearch, function_candidates, name_list_to_string,
};
use teseladb_rel_core::ids::pg_proc::{PROKIND_AGGREGATE, PROKIND_PROCEDURE};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{FunctionParameterMode, Node, ObjectType, ObjectWithArgs};

use crate::analyze::type_name::lookup_type_name_oid;

/// A function with the types of its arguments, such as `f(integer, name => text)`.
pub fn function_signature(
    s: &mut Session,
    name: &str,
    names: &[String],
    types: &[Oid],
) -> SqlResult<String> {
    let positional = types.len() - names.len();
    let mut args = Vec::with_capacity(types.len());
    for (n, oid) in types.iter().enumerate() {
        let own = format_type_be(s, *oid)?;
        args.push(match n.checked_sub(positional) {
            Some(n) => format!("{} => {own}", names[n]),
            None => own,
        });
    }
    Ok(format!("{name}({})", args.join(", ")))
}

/// The error of a call for which nothing was found, with what the search said.
pub fn not_found(flags: u32, named: bool, procedure: bool, error: SqlError) -> SqlError {
    let has = |bit: u32| flags & bit != 0;
    let (none, no, one) = match procedure {
        true => ("There is no procedure", "No procedure", "A procedure"),
        false => ("There is no function", "No function", "A function"),
    };
    if !has(FGC_NAME_VISIBLE) {
        return match (has(FGC_SCHEMA_GIVEN), has(FGC_NAME_EXISTS)) {
            (true, _) => error,
            (false, false) => error.detail(format!("{none} of that name.")),
            (false, true) => error
                .detail(format!("{one} of that name exists, but it is not in the search_path.")),
        };
    }
    if !has(FGC_ARGCOUNT_MATCH) {
        return error.detail(format!("{no} of that name accepts the given number of arguments."));
    }
    if named && !has(FGC_ARGNAMES_MATCH) {
        return error.detail(format!("{no} of that name accepts the given argument names."));
    }
    if named && !has(FGC_ARGNAMES_NONDUP) {
        return error.detail(
            "In the closest available match, an argument was specified both positionally and by name.",
        );
    }
    if named && !has(FGC_ARGNAMES_ALL) {
        return error
            .detail("In the closest available match, not all required arguments were supplied.");
    }
    if named && !has(FGC_ARGNAMES_VALID) {
        return error.hint(
            "This call would be correct if the variadic array were labeled VARIADIC and placed last.",
        );
    }
    if has(FGC_VARIADIC_FAIL) {
        return error
            .hint("The VARIADIC parameter must be placed last, even when using argument names.");
    }
    error
        .detail(format!("{no} of that name accepts the given argument types."))
        .hint("You might need to add explicit type casts.")
}

/// Why a name gave no function.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Failure {
    NoSuch,
    Ambiguous,
}

/// The function of a kind with a name and, unless they are not known, the types of its arguments.
fn find(
    s: &mut Session,
    kind: ObjectType,
    name: &[Node],
    types: Option<&[Oid]>,
    include_out: bool,
    missing_ok: bool,
) -> SqlResult<Result<Oid, Failure>> {
    let nargs = types.map(<[Oid]>::len);
    let search = FunctionSearch { nargs, include_out, missing_ok, ..FunctionSearch::default() };
    let mut result = Err(Failure::NoSuch);
    for candidate in function_candidates(s, name, search)?.list {
        if types.is_some_and(|types| types != candidate.args) {
            continue;
        }
        if !candidate.oid.is_valid() {
            return Ok(Err(Failure::Ambiguous));
        }
        let counts = match kind {
            ObjectType::ObjectRoutine => true,
            ObjectType::ObjectProcedure => get_func_prokind(s, candidate.oid)? == PROKIND_PROCEDURE,
            _ => get_func_prokind(s, candidate.oid)? != PROKIND_PROCEDURE,
        };
        if !counts {
            continue;
        }
        if result.is_ok() {
            return Ok(Err(Failure::Ambiguous));
        }
        result = Ok(candidate.oid);
    }
    Ok(result)
}

/// The function with a name and the types of its arguments, or `None` for whatever they are. Procedures do not count. The
/// invalid identifier when there is none and it may be missing.
pub fn lookup_function(
    s: &mut Session,
    name: &[Node],
    types: Option<&[Oid]>,
    missing_ok: bool,
) -> SqlResult<Oid> {
    match find(s, ObjectType::ObjectFunction, name, types, false, missing_ok)? {
        Ok(oid) => Ok(oid),
        Err(Failure::NoSuch) if missing_ok => Ok(Oid::INVALID),
        Err(Failure::NoSuch) => {
            let written = name_list_to_string(name);
            let message = match types {
                None => format!("could not find a function named \"{written}\""),
                Some(types) => {
                    format!(
                        "function {} does not exist",
                        function_signature(s, &written, &[], types)?
                    )
                }
            };
            Err(SqlError::new(states::UNDEFINED_FUNCTION, message))
        }
        Err(Failure::Ambiguous) => {
            Err(ambiguous(ObjectType::ObjectFunction, &name_list_to_string(name), true))
        }
    }
}

fn kind_name(kind: ObjectType) -> &'static str {
    match kind {
        ObjectType::ObjectProcedure => "procedure",
        ObjectType::ObjectAggregate => "aggregate",
        ObjectType::ObjectRoutine => "routine",
        _ => "function",
    }
}

fn ambiguous(kind: ObjectType, name: &str, unspecified: bool) -> SqlError {
    let what = kind_name(kind);
    let message = format!("{what} name \"{name}\" is not unique");
    let error = SqlError::new(states::AMBIGUOUS_FUNCTION, message);
    match unspecified {
        true => {
            error.hint(format!("Specify the argument list to select the {what} unambiguously."))
        }
        false => error,
    }
}

/// The function, procedure or aggregate a command names, with the types of its arguments if they are written. The invalid
/// identifier when there is none and it may be missing.
pub fn lookup_function_with_args(
    s: &mut Session,
    kind: ObjectType,
    function: &ObjectWithArgs,
    missing_ok: bool,
) -> SqlResult<Oid> {
    if function.objargs.len() > FUNC_MAX_ARGS {
        let what = if kind == ObjectType::ObjectProcedure { "procedures" } else { "functions" };
        let message = format!("{what} cannot have more than {FUNC_MAX_ARGS} arguments");
        return Err(SqlError::new(states::TOO_MANY_ARGUMENTS, message));
    }
    let mut types = Vec::with_capacity(function.objargs.len());
    for arg in &function.objargs {
        let Node::TypeName(name) = arg else {
            return Err(SqlError::internal("an argument of a function has no type"));
        };
        let oid = lookup_type_name_oid(s, name, missing_ok, None)?;
        if !oid.is_valid() {
            return Ok(Oid::INVALID);
        }
        types.push(oid);
    }
    let name = &function.objname;
    let unspecified = function.args_unspecified;
    let mut found = match unspecified {
        true => find(s, kind, name, None, false, missing_ok)?,
        // With the arguments, a function of another kind has its own error.
        false => find(s, ObjectType::ObjectRoutine, name, Some(&types), false, missing_ok)?,
    };
    let with_out = matches!(kind, ObjectType::ObjectProcedure | ObjectType::ObjectRoutine)
        && !function.objfuncargs.is_empty()
        && found != Err(Failure::Ambiguous)
        && function.objfuncargs.iter().all(|arg| {
            matches!(arg, Node::FunctionParameter(p)
                if p.mode == FunctionParameterMode::FuncParamDefault)
        });
    if with_out {
        // Without marks, the types can be of all the arguments, those of output too.
        let all = find(s, kind, name, Some(&types), true, missing_ok)?;
        found = match (found, all) {
            (Ok(one), Ok(other)) if one != other => Err(Failure::Ambiguous),
            (_, Ok(other)) => Ok(other),
            (_, Err(Failure::Ambiguous)) => Err(Failure::Ambiguous),
            (found, Err(Failure::NoSuch)) => found,
        };
    }
    let written = name_list_to_string(name);
    let oid = match found {
        Ok(oid) => oid,
        Err(Failure::Ambiguous) => return Err(ambiguous(kind, &written, unspecified)),
        Err(Failure::NoSuch) if missing_ok => return Ok(Oid::INVALID),
        Err(Failure::NoSuch) => return Err(no_such(s, kind, &written, &types, unspecified)?),
    };
    let own = get_func_prokind(s, oid)?;
    let wrong = match kind {
        ObjectType::ObjectFunction => own == PROKIND_PROCEDURE,
        ObjectType::ObjectProcedure => own != PROKIND_PROCEDURE,
        ObjectType::ObjectAggregate => own != PROKIND_AGGREGATE,
        _ => false,
    };
    if !wrong {
        return Ok(oid);
    }
    let signature = function_signature(s, &written, &[], &types)?;
    let message = match kind {
        ObjectType::ObjectAggregate => format!("function {signature} is not an aggregate"),
        _ => format!("{signature} is not a {}", kind_name(kind)),
    };
    Err(SqlError::new(states::WRONG_OBJECT_TYPE, message))
}

fn no_such(
    s: &mut Session,
    kind: ObjectType,
    name: &str,
    types: &[Oid],
    unspecified: bool,
) -> SqlResult<SqlError> {
    let (article, what) = match kind {
        ObjectType::ObjectProcedure => ("a", "procedure"),
        ObjectType::ObjectAggregate => ("an", "aggregate"),
        _ => ("a", "function"),
    };
    let message = if unspecified {
        format!("could not find {article} {what} named \"{name}\"")
    } else if kind == ObjectType::ObjectAggregate && types.is_empty() {
        format!("aggregate {name}(*) does not exist")
    } else {
        format!("{what} {} does not exist", function_signature(s, name, &[], types)?)
    };
    Ok(SqlError::new(states::UNDEFINED_FUNCTION, message))
}
