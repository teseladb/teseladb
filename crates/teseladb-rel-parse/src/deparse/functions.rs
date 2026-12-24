//! Translated from the functions of SQL of utils/adt/ruleutils.c of the reference (see NOTICE), by the names their rows of
//! `pg_proc` have in `prosrc`.

use teseladb_rel_catalog::dependency::{DependencyType, rows_on};
use teseladb_rel_catalog::describe::regtypes::string_to_names;
use teseladb_rel_catalog::forms::{Form, PgAuthid};
use teseladb_rel_catalog::lsyscache::{get_attnum, get_class, get_rel_relkind};
use teseladb_rel_catalog::namespace::{Lookup, range_var, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_class::{RELATION_RELATION_ID, RELKIND_SEQUENCE};
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnTable, Oid, PgFn, Session, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::{Node, RangeVar};

use super::constraint::constraint;
use super::index::{
    IndexParts, index, partition_condition_text, partition_key_text, statistics,
    statistics_expressions,
};
use super::objects::qualified_relation_name;
use super::trigger::trigger;
use super::view::{rule, view};
use super::{expression_text, routine};
use crate::analyze::utility::like::read_tree;
use crate::analyze::walk::{Step, look};
use crate::deparse::PrettyFlags;

type Answer = SqlResult<Option<Datum>>;

fn text(value: Option<String>) -> Answer {
    Ok(value.map(Datum::text))
}

fn ruledef(s: &mut Session, call: &mut FnCall) -> Answer {
    text(rule(s, call.arg_oid(0)?, PrettyFlags::INDENT)?)
}

fn ruledef_ext(s: &mut Session, call: &mut FnCall) -> Answer {
    text(rule(s, call.arg_oid(0)?, PrettyFlags::asked(call.arg_bool(1)?))?)
}

fn viewdef(s: &mut Session, call: &mut FnCall) -> Answer {
    text(view(s, call.arg_oid(0)?, PrettyFlags::INDENT, 0)?)
}

fn viewdef_ext(s: &mut Session, call: &mut FnCall) -> Answer {
    text(view(s, call.arg_oid(0)?, PrettyFlags::asked(call.arg_bool(1)?), 0)?)
}

fn viewdef_wrap(s: &mut Session, call: &mut FnCall) -> Answer {
    text(view(s, call.arg_oid(0)?, PrettyFlags::asked(true), call.arg_i32(1)?)?)
}

/// The table a text names, and that name.
fn named_table(s: &mut Session, name: &Datum) -> SqlResult<(Oid, RangeVar)> {
    let var = range_var(&string_to_names(name.as_str()?)??)?;
    let oid = range_var_relid(s, &var, Lookup::default(), None)?;
    Ok((oid, var))
}

fn viewdef_name(s: &mut Session, call: &mut FnCall) -> Answer {
    let (oid, _) = named_table(s, call.arg(0)?)?;
    text(view(s, oid, PrettyFlags::INDENT, 0)?)
}

fn viewdef_name_ext(s: &mut Session, call: &mut FnCall) -> Answer {
    let (oid, _) = named_table(s, call.arg(0)?)?;
    text(view(s, oid, PrettyFlags::asked(call.arg_bool(1)?), 0)?)
}

fn triggerdef(s: &mut Session, call: &mut FnCall) -> Answer {
    text(trigger(s, call.arg_oid(0)?, false)?)
}

fn triggerdef_ext(s: &mut Session, call: &mut FnCall) -> Answer {
    text(trigger(s, call.arg_oid(0)?, call.arg_bool(1)?)?)
}

fn indexdef(s: &mut Session, call: &mut FnCall) -> Answer {
    let parts = IndexParts { flags: PrettyFlags::INDENT, ..IndexParts::default() };
    text(index(s, call.arg_oid(0)?, parts)?)
}

fn indexdef_ext(s: &mut Session, call: &mut FnCall) -> Answer {
    let column = call.arg_i32(1)?;
    let flags = PrettyFlags::asked(call.arg_bool(2)?);
    let parts = IndexParts { column, columns: column != 0, flags, ..IndexParts::default() };
    text(index(s, call.arg_oid(0)?, parts)?)
}

fn statisticsobjdef(s: &mut Session, call: &mut FnCall) -> Answer {
    text(statistics(s, call.arg_oid(0)?, false)?)
}

fn statisticsobjdef_columns(s: &mut Session, call: &mut FnCall) -> Answer {
    text(statistics(s, call.arg_oid(0)?, true)?)
}

fn statisticsobjdef_expressions(s: &mut Session, call: &mut FnCall) -> Answer {
    let Some(texts) = statistics_expressions(s, call.arg_oid(0)?)? else { return Ok(None) };
    let layout = ElementLayout::builtin(TEXTOID)
        .ok_or_else(|| SqlError::internal("the layout of text is missing"))?;
    let texts = texts.into_iter().map(|t| Some(Datum::text(t))).collect();
    Array::vector(TEXTOID, texts).to_datum(layout).map(Some)
}

fn partkeydef(s: &mut Session, call: &mut FnCall) -> Answer {
    text(partition_key_text(s, call.arg_oid(0)?, PrettyFlags::INDENT, false)?)
}

fn partition_constraintdef(s: &mut Session, call: &mut FnCall) -> Answer {
    text(partition_condition_text(s, call.arg_oid(0)?)?)
}

fn constraintdef(s: &mut Session, call: &mut FnCall) -> Answer {
    text(constraint(s, call.arg_oid(0)?, false, PrettyFlags::INDENT)?)
}

fn constraintdef_ext(s: &mut Session, call: &mut FnCall) -> Answer {
    let flags = PrettyFlags::asked(call.arg_bool(1)?);
    text(constraint(s, call.arg_oid(0)?, false, flags)?)
}

/// `pg_get_expr_worker`.
fn expression(s: &mut Session, tree: &str, table: Oid, flags: PrettyFlags) -> Answer {
    let node = read_tree(tree)?;
    let mut first = &node;
    while let Node::List(list) = first {
        let Some(inner) = list.first() else { break };
        first = inner;
    }
    if matches!(first, Node::Query(_)) {
        let message = "input is a query, not an expression";
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    // Which tables have a column in it.
    let (mut any, mut other) = (false, false);
    look(&node, &mut |node, level| {
        let number = match node {
            Node::Var(var) if var.varlevelsup == level => var.varno,
            Node::CurrentOfExpr(current) if level == 0 => current.cvarno as i32,
            _ => return Step::Into,
        };
        any = true;
        other |= number != 1;
        Step::Over
    });
    let refused = match table.is_valid() {
        true if other => Some("expression contains variables of more than one relation"),
        false if any => Some("expression contains variables"),
        _ => None,
    };
    if let Some(message) = refused {
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    if !table.is_valid() {
        return text(Some(expression_text(s, &node, None, false, false, flags)?));
    }
    // It can have gone since the row was read.
    let Some(class) = get_class(s, table)? else { return Ok(None) };
    let of = Some((table, &*class.relname));
    text(Some(expression_text(s, &node, of, false, false, flags)?))
}

fn expr(s: &mut Session, call: &mut FnCall) -> Answer {
    expression(s, call.arg(0)?.as_str()?, call.arg_oid(1)?, PrettyFlags::INDENT)
}

fn expr_ext(s: &mut Session, call: &mut FnCall) -> Answer {
    let flags = PrettyFlags::asked(call.arg_bool(2)?);
    expression(s, call.arg(0)?.as_str()?, call.arg_oid(1)?, flags)
}

fn userbyid(s: &mut Session, call: &mut FnCall) -> Answer {
    let oid = call.arg_oid(0)?;
    let name = match s.lookup(CacheId::Authoid, &[oid.into()])? {
        Some(row) => PgAuthid::of(&row)?.rolname,
        None => format!("unknown (OID={oid})"),
    };
    text(Some(name))
}

fn serial_sequence(s: &mut Session, call: &mut FnCall) -> Answer {
    let (table, var) = named_table(s, call.arg(0)?)?;
    let column = call.arg(1)?.as_str()?;
    let number = get_attnum(s, table, column)?;
    if number == 0 {
        let relation = var.relname.as_deref().unwrap_or_default();
        let message = format!("column \"{column}\" of relation \"{relation}\" does not exist");
        return Err(SqlError::new(states::UNDEFINED_COLUMN, message));
    }
    let of = ObjectAddress { catalog: RELATION_RELATION_ID, object: table, sub: number.into() };
    for row in rows_on(s, of)? {
        let goes_with =
            [DependencyType::Auto as u8, DependencyType::Internal as u8].contains(&row.deptype);
        if row.classid == RELATION_RELATION_ID
            && row.objsubid == 0
            && goes_with
            && get_rel_relkind(s, row.objid)? == RELKIND_SEQUENCE
        {
            return text(Some(qualified_relation_name(s, row.objid)?));
        }
    }
    Ok(None)
}

fn functiondef(s: &mut Session, call: &mut FnCall) -> Answer {
    text(routine::definition(s, call.arg_oid(0)?)?)
}

fn function_arguments(s: &mut Session, call: &mut FnCall) -> Answer {
    text(routine::function_arguments(s, call.arg_oid(0)?, true)?)
}

fn function_identity_arguments(s: &mut Session, call: &mut FnCall) -> Answer {
    text(routine::function_arguments(s, call.arg_oid(0)?, false)?)
}

fn function_result(s: &mut Session, call: &mut FnCall) -> Answer {
    text(routine::function_result(s, call.arg_oid(0)?)?)
}

fn function_arg_default(s: &mut Session, call: &mut FnCall) -> Answer {
    text(routine::argument_default(s, call.arg_oid(0)?, call.arg_i32(1)?)?)
}

fn function_sqlbody(s: &mut Session, call: &mut FnCall) -> Answer {
    text(routine::body(s, call.arg_oid(0)?)?)
}

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_get_ruledef", ruledef),
    ("pg_get_ruledef_ext", ruledef_ext),
    ("pg_get_viewdef", viewdef),
    ("pg_get_viewdef_ext", viewdef_ext),
    ("pg_get_viewdef_wrap", viewdef_wrap),
    ("pg_get_viewdef_name", viewdef_name),
    ("pg_get_viewdef_name_ext", viewdef_name_ext),
    ("pg_get_triggerdef", triggerdef),
    ("pg_get_triggerdef_ext", triggerdef_ext),
    ("pg_get_indexdef", indexdef),
    ("pg_get_indexdef_ext", indexdef_ext),
    ("pg_get_statisticsobjdef", statisticsobjdef),
    ("pg_get_statisticsobjdef_columns", statisticsobjdef_columns),
    ("pg_get_statisticsobjdef_expressions", statisticsobjdef_expressions),
    ("pg_get_partkeydef", partkeydef),
    ("pg_get_partition_constraintdef", partition_constraintdef),
    ("pg_get_constraintdef", constraintdef),
    ("pg_get_constraintdef_ext", constraintdef_ext),
    ("pg_get_expr", expr),
    ("pg_get_expr_ext", expr_ext),
    ("pg_get_userbyid", userbyid),
    ("pg_get_serial_sequence", serial_sequence),
    ("pg_get_functiondef", functiondef),
    ("pg_get_function_arguments", function_arguments),
    ("pg_get_function_identity_arguments", function_identity_arguments),
    ("pg_get_function_result", function_result),
    ("pg_get_function_arg_default", function_arg_default),
    ("pg_get_function_sqlbody", function_sqlbody),
];

/// Registers the functions that write the definition of an object.
pub fn register(table: &mut FnTable) {
    table.add(FUNCTIONS);
}
