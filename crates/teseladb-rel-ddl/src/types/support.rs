//! Translated from the searches of the functions of a type of commands/typecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{format_type_be, func_volatile, get_func_rettype};
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::functions::F_ARRAY_SUBSCRIPT_HANDLER;
use teseladb_rel_core::ids::pg_proc::PROVOLATILE_VOLATILE;
use teseladb_rel_core::ids::pg_type::{
    BOOLOID, BYTEAOID, CSTRINGARRAYOID, CSTRINGOID, INT4OID, INTERNALOID, OIDOID,
};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::Node;
use teseladb_rel_parse::analyze::func::{function_signature, lookup_function};

use super::invalid;

/// What a type needs a function for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Use {
    Input,
    Output,
    Receive,
    Send,
    ModifierIn,
    ModifierOut,
    Analyze,
    Subscript,
}

impl Use {
    /// How the error of its result calls the function.
    fn noun(self) -> &'static str {
        match self {
            Use::Input => "type input",
            Use::Output => "type output",
            Use::Receive => "type receive",
            Use::Send => "type send",
            Use::ModifierIn => "typmod_in",
            Use::ModifierOut => "typmod_out",
            Use::Analyze => "type analyze",
            Use::Subscript => "type subscripting",
        }
    }

    /// How the warning of its volatility does. Nobody looks at that of some.
    fn stable_noun(self) -> Option<&'static str> {
        match self {
            Use::ModifierIn => Some("type modifier input"),
            Use::ModifierOut => Some("type modifier output"),
            Use::Analyze | Use::Subscript => None,
            other => Some(other.noun()),
        }
    }
}

pub(super) fn no_function(
    s: &mut Session,
    name: &[Node],
    arguments: &[Oid],
) -> SqlResult<SqlError> {
    let signature = function_signature(s, &name_list_to_string(name), &[], arguments)?;
    let text = format!("function {signature} does not exist");
    Ok(SqlError::new(states::UNDEFINED_FUNCTION, text))
}

/// The function with a name that a type can use for something.
pub(crate) fn find_function(
    s: &mut Session,
    how: Use,
    name: &[Node],
    type_oid: Oid,
) -> SqlResult<Oid> {
    let (argument, result) = match how {
        Use::Input => (CSTRINGOID, type_oid),
        Use::Output => (type_oid, CSTRINGOID),
        Use::Receive => (INTERNALOID, type_oid),
        Use::Send => (type_oid, BYTEAOID),
        Use::ModifierIn => (CSTRINGARRAYOID, INT4OID),
        Use::ModifierOut => (INT4OID, CSTRINGOID),
        Use::Analyze => (INTERNALOID, BOOLOID),
        Use::Subscript => (INTERNALOID, INTERNALOID),
    };
    let noun = how.noun();
    let written = name_list_to_string(name);
    let mut function = lookup_function(s, name, Some(&[argument]), true)?;
    if matches!(how, Use::Input | Use::Receive) {
        let long = lookup_function(s, name, Some(&[argument, OIDOID, INT4OID]), true)?;
        if function.is_valid() && long.is_valid() {
            let text = format!("{noun} function {written} has multiple matches");
            return Err(SqlError::new(states::AMBIGUOUS_FUNCTION, text));
        }
        if long.is_valid() {
            function = long;
        }
    }
    if !function.is_valid() {
        return Err(no_function(s, name, &[argument])?);
    }
    if get_func_rettype(s, function)? != result {
        let result = format_type_be(s, result)?;
        return Err(invalid(format!("{noun} function {written} must return type {result}")));
    }
    if how == Use::Subscript && function == F_ARRAY_SUBSCRIPT_HANDLER {
        let text = format!("user-defined types cannot use subscripting function {written}");
        return Err(invalid(text));
    }
    if let Some(noun) = how.stable_noun()
        && func_volatile(s, function)? == PROVOLATILE_VOLATILE
    {
        let text = format!("{noun} function {written} should not be volatile");
        s.notice(SqlError::message(Severity::Warning, states::INVALID_OBJECT_DEFINITION, text));
    }
    Ok(function)
}
