//! Translated from the definitions of the functions of utils/adt/ruleutils.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgAggregate, PgProc};
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_language_name, get_namespace_name_or_temp,
};
use teseladb_rel_core::ids::pg_aggregate::AGGKIND_NORMAL;
use teseladb_rel_core::ids::pg_proc as p;
use teseladb_rel_core::ids::pg_type::INTERNALOID;
use teseladb_rel_core::quote::{quote_identifier, quote_qualified_identifier};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::Node;
use teseladb_rel_types::float::percent_g;

use super::constant::literal;
use super::objects::{CalledFunction, function_name, missing};
use super::space::{Arguments, Space};
use super::writer::{PrettyFlags, Writer, internal};
use super::{expression_text, index::trees, prepared_query};
use crate::analyze::utility::like::read_tree;

const INTERNAL_LANGUAGE: Oid = Oid(12);
const C_LANGUAGE: Oid = Oid(13);
const SQL_LANGUAGE: Oid = Oid(14);
/// What a function of another language costs if it does not say it.
const USUAL_COST: f32 = 100.0;
/// How many rows a function gives if it does not say it.
const USUAL_ROWS: f32 = 1000.0;
/// The significant digits of a number in a text.
const DIGITS: usize = 6;
/// The settings that are a list of names, each of which has its own quotes.
const LISTS: [&str; 8] = [
    "local_preload_libraries",
    "oauth_validator_libraries",
    "output_plugin_libraries",
    "search_path",
    "session_preload_libraries",
    "shared_preload_libraries",
    "temp_tablespaces",
    "unix_socket_directories",
];

fn form(s: &mut Session, oid: Oid) -> SqlResult<Option<PgProc>> {
    let row = s.lookup(CacheId::Procoid, &[oid.into()])?;
    row.map(|row| PgProc::of(&row)).transpose()
}

/// `get_func_arg_info`: the type, the name and the mode of each argument.
fn arguments_of(form: &PgProc) -> Vec<(Oid, Option<&str>, u8)> {
    let types = form.proallargtypes.as_deref().unwrap_or(&form.proargtypes.0);
    let of = |(place, oid): (usize, &Oid)| {
        let name = form.proargnames.as_ref().and_then(|names| names.get(place));
        let mode = form.proargmodes.as_ref().and_then(|modes| modes.get(place));
        let name = name.map(String::as_str).filter(|name| !name.is_empty());
        (*oid, name, mode.copied().unwrap_or(p::PROARGMODE_IN))
    };
    types.iter().enumerate().map(of).collect()
}

fn is_input(mode: u8) -> bool {
    matches!(mode, p::PROARGMODE_IN | p::PROARGMODE_INOUT | p::PROARGMODE_VARIADIC)
}

/// How many of the arguments of an aggregate of an ordered set go before its `ORDER BY`.
fn direct_arguments(s: &mut Session, form: &PgProc) -> SqlResult<Option<usize>> {
    if form.prokind != p::PROKIND_AGGREGATE {
        return Ok(None);
    }
    let row = s.lookup(CacheId::Aggfnoid, &[form.oid.into()])?;
    let aggregate = PgAggregate::of(&*row.ok_or_else(|| missing("aggregate", form.oid))?)?;
    let ordered = aggregate.aggkind != AGGKIND_NORMAL;
    Ok(ordered.then_some(aggregate.aggnumdirectargs as usize))
}

/// `print_function_arguments`: how many were written goes with the text.
fn arguments(
    s: &mut Session,
    form: &PgProc,
    of_table: bool,
    with_defaults: bool,
) -> SqlResult<(String, usize)> {
    let args = arguments_of(form);
    let defaults = match with_defaults && form.pronargdefaults > 0 {
        true => trees(&form.proargdefaults)?,
        false => Vec::new(),
    };
    let without = (form.pronargs as usize).saturating_sub(defaults.len());
    let mut defaults = defaults.into_iter();
    let order_at = direct_arguments(s, form)?;
    let (mut out, mut written, mut inputs) = (String::new(), 0, 0);
    let last = args.last().copied();
    let mut args = args.into_iter();
    let mut repeated = false;
    while let Some((of, name, mode)) = args.next().or_else(|| {
        // The last one is written again when it is direct and aggregated.
        let again = !repeated && order_at.is_some_and(|at| at > 0 && at == written);
        repeated = true;
        last.filter(|_| again)
    }) {
        let mode_name = match mode {
            p::PROARGMODE_IN if form.prokind == p::PROKIND_PROCEDURE => "IN ",
            p::PROARGMODE_IN | p::PROARGMODE_TABLE => "",
            p::PROARGMODE_INOUT => "INOUT ",
            p::PROARGMODE_OUT => "OUT ",
            p::PROARGMODE_VARIADIC => "VARIADIC ",
            other => {
                let mode = char::from(other);
                return internal(format!("invalid parameter mode '{mode}'"));
            }
        };
        inputs += usize::from(is_input(mode));
        if of_table != (mode == p::PROARGMODE_TABLE) {
            continue;
        }
        if order_at == Some(written) {
            out.push_str(if written > 0 { " ORDER BY " } else { "ORDER BY " });
        } else if written > 0 {
            out.push_str(", ");
        }
        out.push_str(mode_name);
        if let Some(name) = name {
            out.push_str(&quote_identifier(s, name));
            out.push(' ');
        }
        out.push_str(&format_type_be(s, of)?);
        if is_input(mode)
            && inputs > without
            && !repeated
            && let Some(expr) = defaults.next()
        {
            let flags = PrettyFlags::default();
            let text = expression_text(s, &expr, None, false, false, flags)?;
            out.push_str(&format!(" DEFAULT {text}"));
        }
        written += 1;
    }
    Ok((out, written))
}

/// `pg_get_function_arguments`, and without the defaults `pg_get_function_identity_arguments`.
pub(super) fn function_arguments(
    s: &mut Session,
    oid: Oid,
    with_defaults: bool,
) -> SqlResult<Option<String>> {
    let Some(form) = form(s, oid)? else { return Ok(None) };
    arguments(s, &form, false, with_defaults).map(|(text, _)| Some(text))
}

/// `print_function_rettype`.
fn result(s: &mut Session, form: &PgProc) -> SqlResult<String> {
    if form.proretset {
        let (columns, count) = arguments(s, form, true, false)?;
        if count > 0 {
            return Ok(format!("TABLE({columns})"));
        }
    }
    let set = if form.proretset { "SETOF " } else { "" };
    Ok(format!("{set}{}", format_type_be(s, form.prorettype)?))
}

/// `pg_get_function_result`: what a function gives; nothing for a procedure.
pub(super) fn function_result(s: &mut Session, oid: Oid) -> SqlResult<Option<String>> {
    match form(s, oid)? {
        Some(form) if form.prokind != p::PROKIND_PROCEDURE => result(s, &form).map(Some),
        _ => Ok(None),
    }
}

/// `pg_get_function_arg_default`: the default of an argument, by its number among all of them.
pub(super) fn argument_default(
    s: &mut Session,
    oid: Oid,
    number: i32,
) -> SqlResult<Option<String>> {
    let Some(form) = form(s, oid)? else { return Ok(None) };
    let args = arguments_of(&form);
    let Some(place) = usize::try_from(number).ok().and_then(|n| n.checked_sub(1)) else {
        return Ok(None);
    };
    if !args.get(place).is_some_and(|(_, _, mode)| is_input(*mode)) {
        return Ok(None);
    }
    let before = args[..place].iter().filter(|(_, _, mode)| is_input(*mode)).count();
    let without = (form.pronargs - form.pronargdefaults).max(0) as usize;
    let defaults = trees(&form.proargdefaults)?;
    let Some(expr) = before.checked_sub(without).and_then(|n| defaults.get(n)) else {
        return Ok(None);
    };
    expression_text(s, expr, None, false, false, PrettyFlags::default()).map(Some)
}

/// `pg_get_function_sqlbody`: the body of a function that is kept as a tree.
pub(super) fn body(s: &mut Session, oid: Oid) -> SqlResult<Option<String>> {
    match form(s, oid)? {
        Some(form) if form.prosqlbody.is_some() => body_text(s, &form).map(Some),
        _ => Ok(None),
    }
}

/// `print_function_sqlbody`.
fn body_text(s: &mut Session, form: &PgProc) -> SqlResult<String> {
    let names = arguments_of(form).into_iter().filter(|(_, _, mode)| is_input(*mode));
    let names = names.map(|(_, name, _)| name.map(str::to_owned)).collect();
    let around = Rc::new(Arguments { function: form.proname.clone(), names });
    let tree = read_tree(form.prosqlbody.as_deref().unwrap_or_default())?;
    let queries = match tree {
        Node::Query(query) => {
            return body_query(s, &query, &around, PrettyFlags::default(), 0);
        }
        Node::List(mut list) if !list.is_empty() => match list.swap_remove(0) {
            Node::List(queries) => queries,
            Node::Null => Vec::new(),
            other => return internal(format!("unrecognized node type: {}", other.tag())),
        },
        other => return internal(format!("unrecognized node type: {}", other.tag())),
    };
    let mut out = String::from("BEGIN ATOMIC\n");
    for node in &queries {
        let Node::Query(query) = node else {
            return internal(format!("unrecognized node type: {}", node.tag()));
        };
        out.push_str(&body_query(s, query, &around, PrettyFlags::INDENT, 1)?);
        out.push_str(";\n");
    }
    out.push_str("END");
    Ok(out)
}

/// A query of the body of a function, whose parameters are the arguments.
pub(super) fn body_query(
    s: &mut Session,
    query: &teseladb_rel_nodes::Query,
    around: &Rc<Arguments>,
    flags: PrettyFlags,
    indent: i32,
) -> SqlResult<String> {
    let query = prepared_query(s, query)?;
    let space = Space { arguments: Some(around.clone()), ..Space::default() };
    let mut writer = Writer::new(s, vec![Rc::new(space)]);
    writer.at.flags = flags;
    writer.at.indent = indent;
    writer.query(&query, None, false, true)?;
    Ok(writer.out)
}

/// The names of a setting that is a list, as they were written.
fn split_list(text: &str) -> SqlResult<Vec<String>> {
    let invalid = || SqlError::internal("invalid list syntax in proconfig item");
    let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c');
    let mut rest = text.trim_start_matches(space);
    let mut names = Vec::new();
    while !rest.is_empty() || !names.is_empty() {
        let mut name = String::new();
        if let Some(mut inside) = rest.strip_prefix('"') {
            loop {
                let end = inside.find('"').ok_or_else(invalid)?;
                name.push_str(&inside[..end]);
                rest = &inside[end + 1..];
                let Some(more) = rest.strip_prefix('"') else { break };
                name.push('"');
                inside = more;
            }
        } else {
            let end = rest.find(|c| c == ',' || space(c)).unwrap_or(rest.len());
            name.push_str(&rest[..end]);
            rest = &rest[end..];
            if name.is_empty() {
                return Err(invalid());
            }
        }
        names.push(name);
        rest = rest.trim_start_matches(space);
        if rest.is_empty() {
            break;
        }
        rest = rest.strip_prefix(',').ok_or_else(invalid)?.trim_start_matches(space);
    }
    Ok(names)
}

/// A setting of a function, in its own line.
fn setting(s: &Session, item: &str) -> SqlResult<String> {
    let Some((name, value)) = item.split_once('=') else { return Ok(String::new()) };
    let written = if LISTS.contains(&name.to_ascii_lowercase().as_str()) {
        let names = split_list(value)?;
        match names.is_empty() {
            true => "NULL".to_owned(),
            false => names.iter().map(|n| literal(n)).collect::<Vec<_>>().join(", "),
        }
    } else {
        literal(value)
    };
    Ok(format!(" SET {} TO {written}\n", quote_identifier(s, name)))
}

/// The line with what a function is like, when it is not as usual.
fn properties(s: &mut Session, form: &PgProc) -> SqlResult<String> {
    let mut out = String::new();
    out.push_str(if form.prokind == p::PROKIND_WINDOW { " WINDOW" } else { "" });
    out.push_str(match form.provolatile {
        p::PROVOLATILE_IMMUTABLE => " IMMUTABLE",
        p::PROVOLATILE_STABLE => " STABLE",
        _ => "",
    });
    out.push_str(match form.proparallel {
        p::PROPARALLEL_SAFE => " PARALLEL SAFE",
        p::PROPARALLEL_RESTRICTED => " PARALLEL RESTRICTED",
        _ => "",
    });
    out.push_str(if form.proisstrict { " STRICT" } else { "" });
    out.push_str(if form.prosecdef { " SECURITY DEFINER" } else { "" });
    out.push_str(if form.proleakproof { " LEAKPROOF" } else { "" });
    let is_compiled = matches!(form.prolang, INTERNAL_LANGUAGE | C_LANGUAGE);
    if form.procost != if is_compiled { 1.0 } else { USUAL_COST } {
        out.push_str(&format!(" COST {}", percent_g(f64::from(form.procost), DIGITS)));
    }
    if form.prorows > 0.0 && form.prorows != USUAL_ROWS {
        out.push_str(&format!(" ROWS {}", percent_g(f64::from(form.prorows), DIGITS)));
    }
    if form.prosupport.is_valid() {
        let types = [INTERNALOID];
        let called = CalledFunction { types: &types, ..CalledFunction::of(form.prosupport) };
        out.push_str(&format!(" SUPPORT {}", function_name(s, called)?));
    }
    Ok(if out.is_empty() { out } else { out + "\n" })
}

/// `pg_get_functiondef`: the command that makes a function or a procedure.
pub(super) fn definition(s: &mut Session, oid: Oid) -> SqlResult<Option<String>> {
    let Some(form) = form(s, oid)? else { return Ok(None) };
    if form.prokind == p::PROKIND_AGGREGATE {
        let message = format!("\"{}\" is an aggregate function", form.proname);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
    }
    let is_function = form.prokind != p::PROKIND_PROCEDURE;
    let schema = get_namespace_name_or_temp(s, form.pronamespace)?;
    let name = quote_qualified_identifier(s, schema.as_deref(), &form.proname);
    let kind = if is_function { "FUNCTION" } else { "PROCEDURE" };
    let (args, _) = arguments(s, &form, false, true)?;
    let mut out = format!("CREATE OR REPLACE {kind} {name}({args})\n");
    if is_function {
        out.push_str(&format!(" RETURNS {}\n", result(s, &form)?));
    }
    let transformed = form.protrftypes.as_deref().unwrap_or_default();
    for (place, of) in transformed.iter().enumerate() {
        out.push_str(if place > 0 { ", " } else { " TRANSFORM " });
        out.push_str(&format!("FOR TYPE {}", format_type_be(s, *of)?));
    }
    out.push_str(if transformed.is_empty() { "" } else { "\n" });
    let language = get_language_name(s, form.prolang)?;
    let language = language.ok_or_else(|| missing("language", form.prolang))?;
    out.push_str(&format!(" LANGUAGE {}\n", quote_identifier(s, &language)));
    out.push_str(&properties(s, &form)?);
    for item in form.proconfig.iter().flatten() {
        out.push_str(&setting(s, item)?);
    }
    if form.prolang == SQL_LANGUAGE && form.prosqlbody.is_some() {
        out.push_str(&body_text(s, &form)?);
    } else {
        out.push_str("AS ");
        if let Some(library) = &form.probin {
            out.push_str(&format!("{}, ", literal(library)));
        }
        // A mark that is not inside the text.
        let mut mark = format!("${}", if is_function { "function" } else { "procedure" });
        while form.prosrc.contains(&mark) {
            mark.push('x');
        }
        out.push_str(&format!("{mark}${}{mark}$", form.prosrc));
    }
    out.push('\n');
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::split_list;

    #[test]
    fn the_names_of_a_setting_keep_their_letters() {
        assert_eq!(split_list(r#"Mixed , "a ""b", c"#).unwrap(), ["Mixed", "a \"b", "c"]);
        assert_eq!(split_list("  ").unwrap(), [""; 0]);
        assert_eq!(split_list(r#""""#).unwrap(), [""]);
        for wrong in ["a,", ",a", "a b", "\"a"] {
            assert!(split_list(wrong).is_err(), "{wrong}");
        }
    }
}
