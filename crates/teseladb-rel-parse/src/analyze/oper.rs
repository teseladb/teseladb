//! Translated from parser/parse_oper.c of the reference (see NOTICE). The operator of an expression.

use teseladb_rel_catalog::forms::PgOperator;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_array_type, get_base_element_type, get_base_type, get_func_retset,
    get_operator,
};
use teseladb_rel_catalog::namespace::{
    Candidate, FGC_NAME_EXISTS, FGC_NAME_VISIBLE, FGC_SCHEMA_GIVEN, name_list_to_string,
    operator_by_types, operator_candidates,
};
use teseladb_rel_catalog::typcache::{self, is_binary_coercible};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{Node, ObjectWithArgs, OpExpr, ScalarArrayOpExpr, expr_location};

use super::coerce::{enforce_generic_type_consistency, is_polymorphic};
use super::func::{check_set_placement, make_arguments, match_argument_types, select_candidate};
use super::state::{ParseState, RowSource};
use super::type_name::lookup_type_name_oid;

/// `oprkind` of an operator of two operands and of one.
const BINARY: u8 = b'b';
const PREFIX: u8 = b'l';

/// An operator with the types of its operands, such as `integer + integer`.
pub fn operator_signature(
    s: &mut Session,
    name: &[Node],
    left: Oid,
    right: Oid,
) -> SqlResult<String> {
    let written = name_list_to_string(name);
    let right = format_type_be(s, right)?;
    if !left.is_valid() {
        return Ok(format!("{written} {right}"));
    }
    Ok(format!("{} {written} {right}", format_type_be(s, left)?))
}

/// The operator that takes exactly these types; the left one is not valid for one of one operand. The invalid identifier
/// when there is none and it may be missing.
pub fn lookup_operator(
    s: &mut Session,
    p: &ParseState<'_>,
    name: &[Node],
    (left, right): (Oid, Oid),
    missing_ok: bool,
    location: i32,
) -> SqlResult<Oid> {
    let oid = operator_by_types(s, name, left, right)?;
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    let error = if right.is_valid() {
        let signature = operator_signature(s, name, left, right)?;
        let message = format!("operator does not exist: {signature}");
        SqlError::new(states::UNDEFINED_FUNCTION, message)
    } else {
        SqlError::new(states::SYNTAX_ERROR, "postfix operators are not supported")
    };
    Err(p.at(error, location))
}

/// The operator a command names with the types of its operands.
pub fn lookup_operator_with_args(
    s: &mut Session,
    operator: &ObjectWithArgs,
    missing_ok: bool,
) -> SqlResult<Oid> {
    let mut types = [Oid::INVALID; 2];
    for (oid, arg) in types.iter_mut().zip(&operator.objargs) {
        // The one that is missing is written `NONE`.
        if let Node::TypeName(name) = arg {
            *oid = lookup_type_name_oid(s, name, missing_ok, None)?;
        }
    }
    let apart = ParseState::default();
    lookup_operator(s, &apart, &operator.objname, types.into(), missing_ok, -1)
}

/// The operators that order and group a type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SortOperators {
    /// `<`, or the invalid identifier.
    pub less: Oid,
    /// `=`, or the invalid identifier.
    pub equal: Oid,
    /// `>`, or the invalid identifier.
    pub greater: Oid,
    /// Whether the values can be hashed.
    pub hashable: bool,
}

/// The operators that order and group a type, with an error when one that is needed is missing: the ordering ones or the
/// equality.
pub fn sort_group_operators(
    s: &mut Session,
    type_oid: Oid,
    needs_order: bool,
    needs_equality: bool,
) -> SqlResult<SortOperators> {
    let entry = typcache::lookup(s, type_oid)?;
    let missing = |s: &mut Session, what: &str| -> SqlResult<SqlError> {
        let name = format_type_be(s, type_oid)?;
        let message = format!("could not identify an {what} operator for type {name}");
        Ok(SqlError::new(states::UNDEFINED_FUNCTION, message))
    };
    if needs_order && !(entry.lt_opr.is_valid() && entry.gt_opr.is_valid()) {
        let hint = "Use an explicit ordering operator or modify the query.";
        return Err(missing(s, "ordering")?.hint(hint));
    }
    if needs_equality && !entry.eq_opr.is_valid() {
        return Err(missing(s, "equality")?);
    }
    Ok(SortOperators {
        less: entry.lt_opr,
        equal: entry.eq_opr,
        greater: entry.gt_opr,
        hashable: entry.hash_proc.is_valid(),
    })
}

/// The operator of exactly the types, a constant without a type taken as of that of the other operand.
fn exact_binary(s: &mut Session, name: &[Node], left: Oid, right: Oid) -> SqlResult<Oid> {
    let shared = match (left, right) {
        (t::UNKNOWNOID, other) | (other, t::UNKNOWNOID) if other.is_valid() => other,
        _ => return operator_by_types(s, name, left, right),
    };
    let found = operator_by_types(s, name, shared, shared)?;
    if found.is_valid() {
        return Ok(found);
    }
    let base = get_base_type(s, shared)?;
    if base == shared { Ok(found) } else { operator_by_types(s, name, base, base) }
}

/// Which of several operators is taken.
enum Choice {
    One(Oid),
    None,
    Many,
}

fn choose(s: &mut Session, types: &[Oid], all: Vec<Candidate>) -> SqlResult<Choice> {
    let fit = match_argument_types(s, types, all)?;
    Ok(match &fit[..] {
        [] => Choice::None,
        [one] => Choice::One(one.oid),
        _ => select_candidate(s, types, fit)?.map_or(Choice::Many, |one| Choice::One(one.oid)),
    })
}

/// Looks for the operator of two operands, which can need converting them; `None` when there is none and it may be
/// missing.
pub fn binary_operator(
    s: &mut Session,
    p: &ParseState<'_>,
    name: &[Node],
    (mut left, mut right): (Oid, Oid),
    missing_ok: bool,
    location: i32,
) -> SqlResult<Option<PgOperator>> {
    let mut found = exact_binary(s, name, left, right)?;
    let (mut flags, mut many) = (0, false);
    if !found.is_valid() {
        let candidates =
            operator_candidates(s, name, BINARY, false).map_err(|e| p.called_at(e, location))?;
        flags = candidates.flags;
        if !candidates.list.is_empty() {
            if !right.is_valid() {
                right = left;
            } else if !left.is_valid() {
                left = right;
            }
            match choose(s, &[left, right], candidates.list)? {
                Choice::One(oid) => found = oid,
                Choice::None => {}
                Choice::Many => many = true,
            }
        }
    }
    finish(s, p, name, (left, right), (found, flags, many), missing_ok, location)
}

/// Looks for the operator of one operand.
pub fn prefix_operator(
    s: &mut Session,
    p: &ParseState<'_>,
    name: &[Node],
    arg: Oid,
    missing_ok: bool,
    location: i32,
) -> SqlResult<Option<PgOperator>> {
    let mut found = operator_by_types(s, name, Oid::INVALID, arg)?;
    let (mut flags, mut many) = (0, false);
    if !found.is_valid() {
        let mut candidates =
            operator_candidates(s, name, PREFIX, false).map_err(|e| p.called_at(e, location))?;
        flags = candidates.flags;
        for candidate in &mut candidates.list {
            candidate.args.remove(0);
        }
        match choose(s, &[arg], candidates.list)? {
            Choice::One(oid) => found = oid,
            Choice::None => {}
            Choice::Many => many = true,
        }
    }
    finish(s, p, name, (Oid::INVALID, arg), (found, flags, many), missing_ok, location)
}

fn finish(
    s: &mut Session,
    p: &ParseState<'_>,
    name: &[Node],
    (left, right): (Oid, Oid),
    (found, flags, many): (Oid, u32, bool),
    missing_ok: bool,
    location: i32,
) -> SqlResult<Option<PgOperator>> {
    if found.is_valid()
        && let Some(operator) = get_operator(s, found)?
    {
        return Ok(Some(operator));
    }
    if missing_ok {
        return Ok(None);
    }
    let signature = operator_signature(s, name, left, right)?;
    let error = if many {
        let message = format!("operator is not unique: {signature}");
        SqlError::new(states::AMBIGUOUS_FUNCTION, message)
            .detail("Could not choose a best candidate operator.")
            .hint("You might need to add explicit type casts.")
    } else {
        let message = format!("operator does not exist: {signature}");
        let error = SqlError::new(states::UNDEFINED_FUNCTION, message);
        not_found(flags, !left.is_valid() || !right.is_valid(), error)
    };
    Err(p.at(error, location))
}

fn not_found(flags: u32, prefix: bool, error: SqlError) -> SqlError {
    let has = |bit: u32| flags & bit != 0;
    if !has(FGC_NAME_VISIBLE) {
        return match (has(FGC_SCHEMA_GIVEN), has(FGC_NAME_EXISTS)) {
            (true, _) => error,
            (false, false) => error.detail("There is no operator of that name."),
            (false, true) => {
                error.detail("An operator of that name exists, but it is not in the search_path.")
            }
        };
    }
    match prefix {
        true => error
            .detail("No operator of that name accepts the given argument type.")
            .hint("You might need to add an explicit type cast."),
        false => error
            .detail("No operator of that name accepts the given argument types.")
            .hint("You might need to add explicit type casts."),
    }
}

/// Looks for an operator that takes the values as they are, without converting them.
pub fn compatible_operator(
    s: &mut Session,
    p: &ParseState<'_>,
    name: &[Node],
    (left, right): (Oid, Oid),
    missing_ok: bool,
    location: i32,
) -> SqlResult<Option<PgOperator>> {
    let found = binary_operator(s, p, name, (left, right), missing_ok, location)?;
    let Some(operator) = found else { return Ok(None) };
    if is_binary_coercible(s, left, operator.oprleft)?
        && is_binary_coercible(s, right, operator.oprright)?
    {
        return Ok(Some(operator));
    }
    if missing_ok {
        return Ok(None);
    }
    let signature = operator_signature(s, name, left, right)?;
    let message = format!("operator requires run-time type coercion: {signature}");
    Err(p.at(SqlError::new(states::UNDEFINED_FUNCTION, message), location))
}

fn check_not_shell(
    s: &mut Session,
    p: &ParseState<'_>,
    name: &[Node],
    operator: &PgOperator,
    location: i32,
) -> SqlResult<()> {
    if operator.oprcode.is_valid() {
        return Ok(());
    }
    let signature = operator_signature(s, name, operator.oprleft, operator.oprright)?;
    let message = format!("operator is only a shell: {signature}");
    Err(p.at(SqlError::new(states::UNDEFINED_FUNCTION, message), location))
}

/// A function that takes or gives `internal` is not called from a statement.
pub(crate) fn check_not_internal(
    p: &ParseState<'_>,
    declared: &[Oid],
    result: Oid,
    location: i32,
) -> SqlResult<()> {
    let what = if declared.contains(&t::INTERNALOID) {
        "accepting"
    } else if result == t::INTERNALOID {
        "returning"
    } else {
        return Ok(());
    };
    let message = format!("functions {what} type \"internal\" cannot be called explicitly");
    Err(p.at(SqlError::new(states::FEATURE_NOT_SUPPORTED, message), location))
}

/// The expression of an operator over its operands, converted as it needs. `before` is the last function that gave rows
/// before them.
pub fn make_operator(
    s: &mut Session,
    p: &mut ParseState<'_>,
    name: &[Node],
    left: Option<Node>,
    right: Option<Node>,
    before: Option<RowSource>,
    location: i32,
) -> SqlResult<Node> {
    let Some(right) = right else {
        return Err(SqlError::new(states::SYNTAX_ERROR, "postfix operators are not supported"));
    };
    let of_right = expr_type(s, &right)?;
    let (operator, args, actual, mut declared) = match left {
        None => {
            let found = prefix_operator(s, p, name, of_right, false, location)?;
            let operator = found.ok_or_else(|| SqlError::internal("an operator is missing"))?;
            let declared = vec![operator.oprright];
            (operator, vec![right], vec![of_right], declared)
        }
        Some(left) => {
            let of_left = expr_type(s, &left)?;
            let found = binary_operator(s, p, name, (of_left, of_right), false, location)?;
            let operator = found.ok_or_else(|| SqlError::internal("an operator is missing"))?;
            let declared = vec![operator.oprleft, operator.oprright];
            (operator, vec![left, right], vec![of_left, of_right], declared)
        }
    };
    check_not_shell(s, p, name, &operator, location)?;
    let result =
        enforce_generic_type_consistency(s, &actual, &mut declared, operator.oprresult, false)?;
    check_not_internal(p, &declared, result, location)?;
    let args = make_arguments(s, p, args, &actual, &declared)?;
    let opretset = get_func_retset(s, operator.oprcode)?;
    if opretset {
        check_set_placement(p, before, location)?;
    }
    let made = OpExpr {
        opno: operator.oid,
        opfuncid: operator.oprcode,
        opresulttype: result,
        opretset,
        args,
        location,
        ..OpExpr::default()
    }
    .into();
    if opretset {
        p.found_set(expr_location(&made));
    }
    Ok(made)
}

/// The expression `value operator ANY (array)`, or with `ALL`.
pub fn make_array_operator(
    s: &mut Session,
    p: &mut ParseState<'_>,
    name: &[Node],
    use_or: bool,
    (left, right): (Node, Node),
    location: i32,
) -> SqlResult<Node> {
    let of_left = expr_type(s, &left)?;
    let of_array = expr_type(s, &right)?;
    let wrong = |p: &ParseState<'_>, message: &str| {
        p.at(SqlError::new(states::WRONG_OBJECT_TYPE, message), location)
    };
    let of_right = match of_array {
        t::UNKNOWNOID => of_array,
        _ => get_base_element_type(s, of_array)?,
    };
    if !of_right.is_valid() {
        return Err(wrong(p, "op ANY/ALL (array) requires array on right side"));
    }
    let found = binary_operator(s, p, name, (of_left, of_right), false, location)?;
    let operator = found.ok_or_else(|| SqlError::internal("an operator is missing"))?;
    check_not_shell(s, p, name, &operator, location)?;
    let actual = [of_left, of_right];
    let mut declared = [operator.oprleft, operator.oprright];
    let result =
        enforce_generic_type_consistency(s, &actual, &mut declared, operator.oprresult, false)?;
    if result != t::BOOLOID {
        return Err(wrong(p, "op ANY/ALL (array) requires operator to yield boolean"));
    }
    if get_func_retset(s, operator.oprcode)? {
        return Err(wrong(p, "op ANY/ALL (array) requires operator not to return a set"));
    }
    // From the element back to the array.
    let element = declared[1];
    declared[1] = if is_polymorphic(element) { of_array } else { get_array_type(s, element)? };
    if !declared[1].is_valid() {
        let element = format_type_be(s, element)?;
        let message = format!("could not find array type for data type {element}");
        return Err(p.at(SqlError::new(states::UNDEFINED_OBJECT, message), location));
    }
    let args = make_arguments(s, p, vec![left, right], &[of_left, of_array], &declared)?;
    Ok(ScalarArrayOpExpr {
        opno: operator.oid,
        opfuncid: operator.oprcode,
        use_or,
        args,
        location,
        ..ScalarArrayOpExpr::default()
    }
    .into())
}
