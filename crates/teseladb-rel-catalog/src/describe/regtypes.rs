//! Translated from utils/adt/regproc.c of the reference (see NOTICE).
//!
//! The types whose values are objects of the catalogs, written by their names.

use teseladb_rel_core::ids::{
    pg_class, pg_collation, pg_database, pg_operator, pg_proc, pg_ts_config, pg_ts_dict,
};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, Oid, PgFn, Session, SqlError, SqlResult, fmgr, states,
};
use teseladb_rel_nodes::Node;
use teseladb_rel_nodes::pipeline::Pipeline;

use crate::acl::{role_name_opt, role_oid};
use crate::forms::{Form, PgOperator, PgProc};
use crate::lsyscache::{
    format_type_be, format_type_be_qualified, get_database_name, get_namespace_name,
    get_namespace_name_or_temp, get_typisdefined, quote_identifier, quote_qualified_identifier,
};
use crate::namespace::{
    FunctionSearch, Lookup, by_name, function_candidates, get_namespace_oid, is_visible,
    lookup_explicit_namespace, name_list_to_string, operator_by_types, operator_candidates,
    qualified_name, range_var, range_var_relid, split_identifiers,
};
use crate::object::{oid_by_name, property};

/// How many arguments a function can have.
pub const FUNC_MAX_ARGS: usize = 100;

/// What was read, or the error of the text itself, which who asked not to fail does not get.
pub type Soft<T> = SqlResult<Result<T, SqlError>>;

/// The value, or leaves with the error of the text.
macro_rules! soft {
    ($read:expr) => {
        match $read? {
            Ok(value) => value,
            Err(error) => return Ok(Err(error)),
        }
    };
}

/// The types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Reg {
    Proc,
    Procedure,
    Oper,
    Operator,
    Class,
    Collation,
    Type,
    Config,
    Dictionary,
    Role,
    Namespace,
    Database,
}

fn refuse<T>(state: teseladb_rel_core::SqlState, text: impl Into<String>) -> Soft<T> {
    Ok(Err(SqlError::new(state, text.into())))
}

/// The parts of a name with dots.
pub fn string_to_names(text: &str) -> Soft<Vec<Node>> {
    match split_identifiers(text, '.') {
        Some(names) if !names.is_empty() => {
            Ok(Ok(names.iter().map(|n| Node::string(n.as_str())).collect()))
        }
        _ => refuse(states::INVALID_NAME, "invalid name syntax"),
    }
}

fn number(text: &str) -> Option<Soft<Oid>> {
    if text.is_empty() || !text.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let out_of_range = |_| {
        let text = format!("value \"{text}\" is out of range for type oid");
        SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, text)
    };
    Some(Ok(text.parse().map(Oid).map_err(out_of_range)))
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// The type a text names, with its modifier. A schema that is not there is an error of its own, unless who asks does not want
/// to fail: then it is the type that is not there.
pub fn parse_type_string(s: &mut Session, text: &str, soft: bool) -> Soft<(Oid, i32)> {
    let stages = *s.slot::<Pipeline>();
    let name = (stages.parse_type)(s, text)?;
    if name.setof {
        return refuse(states::SYNTAX_ERROR, format!("invalid type name \"{text}\""));
    }
    let lost = soft
        && match qualified_name(s, &name.names)?.schema {
            Some(schema) => !lookup_explicit_namespace(s, &schema, true)?.is_valid(),
            None => false,
        };
    let found = if lost { None } else { (stages.find_type)(s, &name)? };
    let Some((oid, typmod)) = found else {
        let text = format!("type \"{}\" does not exist", (stages.type_text)(&name));
        return refuse(states::UNDEFINED_OBJECT, text);
    };
    if !get_typisdefined(s, oid)? {
        let text = format!("type \"{}\" is only a shell", (stages.type_text)(&name));
        return refuse(states::UNDEFINED_OBJECT, text);
    }
    Ok(Ok((oid, typmod)))
}

/// The first place where `found` holds outside the quotes.
fn unquoted(text: &str, mut found: impl FnMut(char) -> bool) -> Option<usize> {
    let mut quoted = false;
    text.char_indices().find_map(|(at, c)| {
        quoted ^= c == '"';
        (c != '"' && !quoted && found(c)).then_some(at)
    })
}

/// The name and the types of the arguments of `name(type, …)`.
fn name_and_types(
    s: &mut Session,
    text: &str,
    none: bool,
    soft: bool,
) -> Soft<(Vec<Node>, Vec<Oid>)> {
    let malformed = |t: &str| refuse(states::INVALID_TEXT_REPRESENTATION, t);
    let Some(open) = unquoted(text, |c| c == '(') else {
        return malformed("expected a left parenthesis");
    };
    let names = soft!(string_to_names(&text[..open]));
    let Some(mut rest) = text[open + 1..].trim_end_matches(is_space).strip_suffix(')') else {
        return malformed("expected a right parenthesis");
    };
    let mut types = Vec::new();
    let mut comma = false;
    loop {
        rest = rest.trim_start_matches(is_space);
        if rest.is_empty() {
            return if comma { malformed("expected a type name") } else { Ok(Ok((names, types))) };
        }
        let mut depth = 0i32;
        let end = unquoted(rest, |c| {
            depth += match c {
                '(' | '[' => 1,
                ')' | ']' => -1,
                _ => 0,
            };
            c == ',' && depth == 0
        });
        let (name, after) = end.map_or((rest, ""), |at| (&rest[..at], &rest[at + 1..]));
        if end.is_none() && (depth != 0 || name.matches('"').count() % 2 != 0) {
            return malformed("improper type name");
        }
        comma = end.is_some();
        rest = after;
        let name = name.trim_end_matches(is_space);
        let found = if none && name.eq_ignore_ascii_case("none") {
            Oid::INVALID
        } else {
            soft!(parse_type_string(s, name, soft)).0
        };
        if types.len() >= FUNC_MAX_ARGS {
            return refuse(states::TOO_MANY_ARGUMENTS, "too many arguments");
        }
        types.push(found);
    }
}

fn read_function(s: &mut Session, text: &str) -> Soft<Oid> {
    let names = soft!(string_to_names(text));
    let search = FunctionSearch { missing_ok: true, ..FunctionSearch::default() };
    match &function_candidates(s, &names, search)?.list[..] {
        [] => refuse(states::UNDEFINED_FUNCTION, format!("function \"{text}\" does not exist")),
        [one] => Ok(Ok(one.oid)),
        _ => {
            let text = format!("more than one function named \"{text}\"");
            refuse(states::AMBIGUOUS_FUNCTION, text)
        }
    }
}

fn read_signature(s: &mut Session, text: &str, soft: bool) -> Soft<Oid> {
    let (names, types) = soft!(name_and_types(s, text, false, soft));
    let nargs = Some(types.len());
    let search = FunctionSearch { nargs, missing_ok: true, ..FunctionSearch::default() };
    let found = function_candidates(s, &names, search)?;
    match found.list.iter().find(|c| c.args == types) {
        Some(one) => Ok(Ok(one.oid)),
        None => refuse(states::UNDEFINED_FUNCTION, format!("function \"{text}\" does not exist")),
    }
}

fn read_operator(s: &mut Session, text: &str) -> Soft<Oid> {
    let names = soft!(string_to_names(text));
    match &operator_candidates(s, &names, 0, true)?.list[..] {
        [] => refuse(states::UNDEFINED_FUNCTION, format!("operator does not exist: {text}")),
        [one] => Ok(Ok(one.oid)),
        _ => refuse(states::AMBIGUOUS_FUNCTION, format!("more than one operator named {text}")),
    }
}

fn read_operator_signature(s: &mut Session, text: &str, soft: bool) -> Soft<Oid> {
    let (names, types) = soft!(name_and_types(s, text, true, soft));
    let hinted = |state, text, hint| Ok(Err(SqlError::new(state, text).hint(hint)));
    let (left, right) = match types[..] {
        [left, right] => (left, right),
        [_] => {
            let hint = "Use NONE to denote the missing argument of a unary operator.";
            return hinted(states::UNDEFINED_PARAMETER, "missing argument", hint);
        }
        _ => {
            let hint = "Provide two argument types for operator.";
            return hinted(states::TOO_MANY_ARGUMENTS, "too many arguments", hint);
        }
    };
    let found = operator_by_types(s, &names, left, right)?;
    if found.is_valid() {
        return Ok(Ok(found));
    }
    refuse(states::UNDEFINED_FUNCTION, format!("operator does not exist: {text}"))
}

fn read_relation(s: &mut Session, text: &str) -> Soft<Oid> {
    let names = soft!(string_to_names(text));
    let how = Lookup { lock: 0, missing_ok: true, wait: WaitPolicy::Block };
    let found = range_var_relid(s, &range_var(&names)?, how, None)?;
    if found.is_valid() {
        return Ok(Ok(found));
    }
    let text = format!("relation \"{}\" does not exist", name_list_to_string(&names));
    refuse(states::UNDEFINED_TABLE, text)
}

/// An object that is found by its name and its schema.
fn read_named(s: &mut Session, catalog: Oid, text: &str) -> Soft<Oid> {
    let names = soft!(string_to_names(text));
    let found = by_name(s, catalog, &names, true)?;
    if found.is_valid() {
        return Ok(Ok(found));
    }
    let name = name_list_to_string(&names);
    let text = match catalog {
        pg_collation::COLLATION_RELATION_ID => {
            format!("collation \"{name}\" for encoding \"UTF8\" does not exist")
        }
        _ => {
            let noun = property(catalog).map_or("object", |p| p.name);
            format!("{noun} \"{name}\" does not exist")
        }
    };
    refuse(states::UNDEFINED_OBJECT, text)
}

/// An object without a schema.
fn read_single(s: &mut Session, kind: Reg, text: &str) -> Soft<Oid> {
    let names = soft!(string_to_names(text));
    let [name] = &names[..] else {
        return refuse(states::INVALID_NAME, "invalid name syntax");
    };
    let name = name.as_string().unwrap_or_default();
    let (found, noun, state) = match kind {
        Reg::Role => (role_oid(s, name, true)?, "role", states::UNDEFINED_OBJECT),
        Reg::Namespace => (get_namespace_oid(s, name, true)?, "schema", states::UNDEFINED_SCHEMA),
        _ => (
            oid_by_name(s, pg_database::DATABASE_RELATION_ID, name, true)?,
            "database",
            states::UNDEFINED_OBJECT,
        ),
    };
    if found.is_valid() {
        return Ok(Ok(found));
    }
    refuse(state, format!("{noun} \"{name}\" does not exist"))
}

/// Reads a value of one of the types. `soft` is for who does not want to fail.
pub fn read(s: &mut Session, kind: Reg, text: &str, soft: bool) -> Soft<Oid> {
    if text == "-" && !matches!(kind, Reg::Oper | Reg::Operator) {
        return Ok(Ok(Oid::INVALID));
    }
    if let Some(found) = number(text) {
        return found;
    }
    match kind {
        Reg::Proc => read_function(s, text),
        Reg::Procedure => read_signature(s, text, soft),
        Reg::Oper => read_operator(s, text),
        Reg::Operator => read_operator_signature(s, text, soft),
        Reg::Class => read_relation(s, text),
        Reg::Collation => read_named(s, pg_collation::COLLATION_RELATION_ID, text),
        Reg::Type => parse_type_string(s, text, soft).map(|t| t.map(|t| t.0)),
        Reg::Config => read_named(s, pg_ts_config::TSCONFIG_RELATION_ID, text),
        Reg::Dictionary => read_named(s, pg_ts_dict::TSDICTIONARY_RELATION_ID, text),
        Reg::Role | Reg::Namespace | Reg::Database => read_single(s, kind, text),
    }
}

/// A function with the types of its arguments, or `None` when there is no such function. Everything has its schema when
/// `qualify`; otherwise only what its name does not find.
pub fn format_procedure_extended(
    s: &mut Session,
    function: Oid,
    qualify: bool,
) -> SqlResult<Option<String>> {
    let Some(row) = s.lookup(CacheId::Procoid, &[function.into()])? else { return Ok(None) };
    let proc = PgProc::of(&row)?;
    let hidden = qualify || !is_visible(s, pg_proc::PROCEDURE_RELATION_ID, function)?;
    let schema = if hidden { get_namespace_name(s, proc.pronamespace)? } else { None };
    let mut types = Vec::new();
    for of in proc.proargtypes.0 {
        types.push(type_name(s, of, qualify)?);
    }
    let name = quote_qualified_identifier(s, schema.as_deref(), &proc.proname);
    Ok(Some(format!("{name}({})", types.join(","))))
}

/// The same, with the number of what is not there.
pub fn format_procedure(s: &mut Session, function: Oid) -> SqlResult<String> {
    Ok(format_procedure_extended(s, function, false)?.unwrap_or_else(|| function.to_string()))
}

fn type_name(s: &mut Session, of: Oid, qualify: bool) -> SqlResult<String> {
    if qualify { format_type_be_qualified(s, of) } else { format_type_be(s, of) }
}

/// The schema and the name of a function, and the types of its arguments, as `pg_get_object_address` takes them.
pub fn format_procedure_parts(
    s: &mut Session,
    function: Oid,
    missing_ok: bool,
) -> SqlResult<Option<(Vec<String>, Vec<String>)>> {
    let Some(row) = s.lookup(CacheId::Procoid, &[function.into()])? else {
        if missing_ok {
            return Ok(None);
        }
        let text = format!("cache lookup failed for procedure with OID {function}");
        return Err(SqlError::internal(text));
    };
    let proc = PgProc::of(&row)?;
    let schema = get_namespace_name_or_temp(s, proc.pronamespace)?.unwrap_or_default();
    let mut args = Vec::new();
    for of in proc.proargtypes.0 {
        args.push(format_type_be_qualified(s, of)?);
    }
    Ok(Some((vec![schema, proc.proname], args)))
}

/// An operator with the types of its arguments, or `None` when there is no such operator.
pub fn format_operator_extended(
    s: &mut Session,
    operator: Oid,
    qualify: bool,
) -> SqlResult<Option<String>> {
    let Some(row) = s.lookup(CacheId::Operoid, &[operator.into()])? else { return Ok(None) };
    let form = PgOperator::of(&row)?;
    let mut out = String::new();
    if qualify || !is_visible(s, pg_operator::OPERATOR_RELATION_ID, operator)? {
        let schema = get_namespace_name(s, form.oprnamespace)?.unwrap_or_default();
        out = format!("{}.", quote_identifier(s, &schema));
    }
    let mut side = |of: Oid| {
        if of.is_valid() { type_name(s, of, qualify) } else { Ok("NONE".to_owned()) }
    };
    let (left, right) = (side(form.oprleft)?, side(form.oprright)?);
    Ok(Some(format!("{out}{}({left},{right})", form.oprname)))
}

/// The same, with the number of what is not there.
pub fn format_operator(s: &mut Session, operator: Oid) -> SqlResult<String> {
    Ok(format_operator_extended(s, operator, false)?.unwrap_or_else(|| operator.to_string()))
}

/// The schema and the name of an operator, and the types of its arguments.
pub fn format_operator_parts(
    s: &mut Session,
    operator: Oid,
    missing_ok: bool,
) -> SqlResult<Option<(Vec<String>, Vec<String>)>> {
    let Some(row) = s.lookup(CacheId::Operoid, &[operator.into()])? else {
        if missing_ok {
            return Ok(None);
        }
        let text = format!("cache lookup failed for operator with OID {operator}");
        return Err(SqlError::internal(text));
    };
    let form = PgOperator::of(&row)?;
    let schema = get_namespace_name_or_temp(s, form.oprnamespace)?.unwrap_or_default();
    let mut args = Vec::new();
    for of in [form.oprleft, form.oprright].into_iter().filter(|o| o.is_valid()) {
        args.push(format_type_be_qualified(s, of)?);
    }
    Ok(Some((vec![schema, form.oprname], args)))
}

fn write_function(s: &mut Session, oid: Oid) -> SqlResult<Option<String>> {
    let Some(row) = s.lookup(CacheId::Procoid, &[oid.into()])? else { return Ok(None) };
    let proc = PgProc::of(&row)?;
    let names = [Node::string(proc.proname.as_str())];
    // The schema goes when the name alone is not of this one, or is of more than one.
    let found = function_candidates(s, &names, FunctionSearch::default())?.list;
    let alone = matches!(&found[..], [one] if one.oid == oid);
    let schema = if alone { None } else { get_namespace_name(s, proc.pronamespace)? };
    Ok(Some(quote_qualified_identifier(s, schema.as_deref(), &proc.proname)))
}

fn write_operator(s: &mut Session, oid: Oid) -> SqlResult<Option<String>> {
    let Some(row) = s.lookup(CacheId::Operoid, &[oid.into()])? else { return Ok(None) };
    let form = PgOperator::of(&row)?;
    let names = [Node::string(form.oprname.as_str())];
    let found = operator_candidates(s, &names, 0, false)?.list;
    if matches!(&found[..], [one] if one.oid == oid) {
        return Ok(Some(form.oprname));
    }
    let schema = get_namespace_name(s, form.oprnamespace)?.unwrap_or_default();
    Ok(Some(format!("{}.{}", quote_identifier(s, &schema), form.oprname)))
}

/// The name of an object, with its schema when the name alone does not find it.
pub fn visible_name(s: &mut Session, catalog: Oid, oid: Oid) -> SqlResult<Option<String>> {
    let Some(row) = crate::syscache::object_row(s, catalog, oid)? else { return Ok(None) };
    let of = property(catalog).and_then(|p| Some((p.name_column()?, p.namespace_column()?)));
    let (name, schema) = of.ok_or_else(|| {
        SqlError::internal(format!("the catalog {catalog} has no names in a schema"))
    })?;
    let (name, schema) = (row.str(name)?.to_owned(), row.oid(schema)?);
    let visible = is_visible(s, catalog, oid)?;
    let schema = if visible { None } else { get_namespace_name(s, schema)? };
    Ok(Some(quote_qualified_identifier(s, schema.as_deref(), &name)))
}

/// Writes a value of one of the types: its number when there is no such object.
pub fn write(s: &mut Session, kind: Reg, oid: Oid) -> SqlResult<String> {
    if !oid.is_valid() {
        return Ok(if matches!(kind, Reg::Oper | Reg::Operator) { "0" } else { "-" }.to_owned());
    }
    let single = |s: &Session, name: Option<String>| name.map(|n| quote_identifier(s, &n));
    let found = match kind {
        Reg::Proc => write_function(s, oid)?,
        Reg::Procedure => format_procedure_extended(s, oid, false)?,
        Reg::Oper => write_operator(s, oid)?,
        Reg::Operator => format_operator_extended(s, oid, false)?,
        Reg::Class => visible_name(s, pg_class::RELATION_RELATION_ID, oid)?,
        Reg::Collation => visible_name(s, pg_collation::COLLATION_RELATION_ID, oid)?,
        Reg::Type => crate::lsyscache::format_type_extended(s, oid, None, false)?,
        Reg::Config => visible_name(s, pg_ts_config::TSCONFIG_RELATION_ID, oid)?,
        Reg::Dictionary => visible_name(s, pg_ts_dict::TSDICTIONARY_RELATION_ID, oid)?,
        Reg::Role => {
            let name = role_name_opt(s, oid)?;
            single(s, name)
        }
        Reg::Namespace => {
            let name = get_namespace_name(s, oid)?;
            single(s, name)
        }
        Reg::Database => {
            let name = get_database_name(s, oid)?;
            single(s, name)
        }
    };
    Ok(found.unwrap_or_else(|| oid.to_string()))
}

fn input(s: &mut Session, call: &mut FnCall, kind: Reg) -> SqlResult<Option<Datum>> {
    let soft = call.state.soft_error.is_some();
    match read(s, kind, call.arg_str(0)?, soft)? {
        Ok(oid) => Ok(Some(oid.into())),
        Err(error) => call.soft_fail(error),
    }
}

fn output(s: &mut Session, call: &mut FnCall, kind: Reg) -> SqlResult<Option<Datum>> {
    let text = write(s, kind, call.arg_oid(0)?)?;
    Ok(Some(text.as_str().into()))
}

/// `to_reg…`: null instead of an error of the text.
fn lookup(s: &mut Session, call: &mut FnCall, kind: Reg) -> SqlResult<Option<Datum>> {
    Ok(read(s, kind, call.arg_str(0)?, true)?.ok().map(Datum::from))
}

/// The binary form is that of an identifier.
fn as_oid(s: &mut Session, call: &mut FnCall, name: &str) -> SqlResult<Option<Datum>> {
    let function = s.functions().get(name).ok_or_else(|| fmgr::missing(call.info))?;
    function(s, call)
}

fn to_regtypemod(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    Ok(parse_type_string(s, call.arg_str(0)?, true)?.ok().map(|(_, typmod)| typmod.into()))
}

fn text_regclass(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    table_oid(s, call.arg_str(0)?).map(|oid| Some(oid.into()))
}

/// The relation a text names, which has to be there.
pub fn table_oid(s: &mut Session, text: &str) -> SqlResult<Oid> {
    let names = string_to_names(text)??;
    let how = Lookup { lock: 0, missing_ok: false, wait: WaitPolicy::Block };
    range_var_relid(s, &range_var(&names)?, how, None)
}

macro_rules! functions {
    ($($kind:ident $in:literal $out:literal $recv:literal $send:literal $($to:literal)?;)*) => {
        const FUNCTIONS: &[(&str, PgFn)] = &[
            $(
                ($in, |s, call| input(s, call, Reg::$kind)),
                ($out, |s, call| output(s, call, Reg::$kind)),
                ($recv, |s, call| as_oid(s, call, "oidrecv")),
                ($send, |s, call| as_oid(s, call, "oidsend")),
                $(($to, |s, call| lookup(s, call, Reg::$kind)),)?
            )*
            ("to_regtypemod", to_regtypemod),
            ("text_regclass", text_regclass),
        ];
    };
}

functions! {
    Proc "regprocin" "regprocout" "regprocrecv" "regprocsend" "to_regproc";
    Procedure "regprocedurein" "regprocedureout" "regprocedurerecv" "regproceduresend" "to_regprocedure";
    Oper "regoperin" "regoperout" "regoperrecv" "regopersend" "to_regoper";
    Operator "regoperatorin" "regoperatorout" "regoperatorrecv" "regoperatorsend" "to_regoperator";
    Class "regclassin" "regclassout" "regclassrecv" "regclasssend" "to_regclass";
    Collation "regcollationin" "regcollationout" "regcollationrecv" "regcollationsend" "to_regcollation";
    Type "regtypein" "regtypeout" "regtyperecv" "regtypesend" "to_regtype";
    Config "regconfigin" "regconfigout" "regconfigrecv" "regconfigsend";
    Dictionary "regdictionaryin" "regdictionaryout" "regdictionaryrecv" "regdictionarysend";
    Role "regrolein" "regroleout" "regrolerecv" "regrolesend" "to_regrole";
    Namespace "regnamespacein" "regnamespaceout" "regnamespacerecv" "regnamespacesend" "to_regnamespace";
    Database "regdatabasein" "regdatabaseout" "regdatabaserecv" "regdatabasesend" "to_regdatabase";
}

/// The functions of this module.
pub(super) fn functions() -> &'static [(&'static str, PgFn)] {
    FUNCTIONS
}
