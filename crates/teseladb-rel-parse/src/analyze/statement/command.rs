//! Translated from parser/analyze.c of the reference (see NOTICE): the commands that hold a query or a call.

use teseladb_rel_catalog::lsyscache::get_function;
use teseladb_rel_core::ids::{pg_class, pg_proc};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::ParamTypes;
use teseladb_rel_nodes::{
    CURSOR_OPT_ASENSITIVE, CURSOR_OPT_HOLD, CURSOR_OPT_INSENSITIVE, CURSOR_OPT_NO_SCROLL,
    CURSOR_OPT_SCROLL, CallStmt, CmdType, CreateTableAsStmt, DeclareCursorStmt, DefElem,
    ExplainStmt, Node, ObjectType, ParamKind, Query,
};

use super::{lock_name, transform, transform_top, utility};
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::expr::{needed, transform_expr};
use crate::analyze::func::{How, expand_arguments, parse_call};
use crate::analyze::kind::ExprKind;
use crate::analyze::param::check_variable_parameters;
use crate::analyze::state::ParseState;
use crate::analyze::walk::{Step, look_query};

fn unsupported(message: impl Into<String>) -> SqlError {
    SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
}

pub(super) fn transform_cursor(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut stmt: DeclareCursorStmt,
) -> SqlResult<Query> {
    let has = |option: i32| stmt.options & option != 0;
    let invalid = |message: String| SqlError::new(states::INVALID_CURSOR_DEFINITION, message);
    for (one, other, names) in [
        (CURSOR_OPT_SCROLL, CURSOR_OPT_NO_SCROLL, "SCROLL and NO SCROLL"),
        (CURSOR_OPT_ASENSITIVE, CURSOR_OPT_INSENSITIVE, "ASENSITIVE and INSENSITIVE"),
    ] {
        if has(one) && has(other) {
            return Err(invalid(format!("cannot specify both {names}")));
        }
    }
    let query = transform(s, p, needed(stmt.query.take())?)?;
    if query.command_type != CmdType::CmdSelect {
        return Err(SqlError::internal("unexpected non-SELECT command in DECLARE CURSOR"));
    }
    if query.has_modifying_cte {
        let message = "DECLARE CURSOR must not contain data-modifying statements in WITH";
        return Err(unsupported(message));
    }
    if let Some(Node::RowMarkClause(mark)) = query.row_marks.first() {
        let lock = lock_name(mark.strength);
        if has(CURSOR_OPT_HOLD) {
            let message = format!("DECLARE CURSOR WITH HOLD ... {lock} is not supported");
            return Err(unsupported(message).detail("Holdable cursors must be READ ONLY."));
        }
        if has(CURSOR_OPT_SCROLL) {
            let message = format!("DECLARE SCROLL CURSOR ... {lock} is not supported");
            return Err(unsupported(message).detail("Scrollable cursors must be READ ONLY."));
        }
        if has(CURSOR_OPT_INSENSITIVE) {
            let message = format!("DECLARE INSENSITIVE CURSOR ... {lock} is not valid");
            return Err(invalid(message).detail("Insensitive cursors must be READ ONLY."));
        }
    }
    stmt.query = Some(query.into());
    Ok(utility(stmt.into()))
}

/// The value of an option that is a boolean.
fn option_is_on(option: &DefElem) -> SqlResult<bool> {
    let name = option.defname.as_deref().unwrap_or_default();
    let on = match &option.arg {
        None | Some(Node::Integer(1)) => Some(true),
        Some(Node::Integer(0)) => Some(false),
        Some(Node::Boolean(value)) => Some(*value),
        Some(value) => match value.as_string().map(str::to_ascii_lowercase).as_deref() {
            Some("true" | "on") => Some(true),
            Some("false" | "off") => Some(false),
            _ => None,
        },
    };
    on.ok_or_else(|| {
        SqlError::new(states::SYNTAX_ERROR, format!("{name} requires a Boolean value"))
    })
}

pub(super) fn transform_explain(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut stmt: ExplainStmt,
) -> SqlResult<Query> {
    let mut generic = false;
    // Without parameters of the client, a generic plan can have them.
    if p.params.is_none() && p.hooks.is_none() {
        for option in &stmt.options {
            if let Node::DefElem(option) = option
                && option.defname.as_deref() == Some("generic_plan")
            {
                generic = option_is_on(option)?;
            }
        }
    }
    let inner = needed(stmt.query.take())?;
    let query = if generic {
        let mut types = ParamTypes::default();
        let mut state =
            ParseState { text: p.text, params: Some(&mut types), ..ParseState::default() };
        let query = transform_top(s, &mut state, inner)?;
        check_variable_parameters(&state, &query)?;
        query
    } else {
        transform_top(s, p, inner)?
    };
    stmt.query = Some(query.into());
    Ok(utility(stmt.into()))
}

fn has_client_parameters(query: &Query) -> bool {
    look_query(query, &mut |node, _| match node {
        Node::Param(param) if param.paramkind == ParamKind::ParamExtern => Step::Stop,
        _ => Step::Into,
    })
}

pub(super) fn transform_create_as(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut stmt: CreateTableAsStmt,
) -> SqlResult<Query> {
    let query = transform(s, p, needed(stmt.query.take())?)?;
    if stmt.objtype == ObjectType::ObjectMatview {
        if query.has_modifying_cte {
            let message = "materialized views must not use data-modifying statements in WITH";
            return Err(unsupported(message));
        }
        if let Some(object) = super::temporary::temporary_object(s, &query)? {
            let message = "materialized views must not use temporary objects";
            let detail = format!("This view depends on temporary {object}.");
            return Err(unsupported(message).detail(detail));
        }
        if has_client_parameters(&query) {
            let message = "materialized views may not be defined using bound parameters";
            return Err(unsupported(message));
        }
        let into = stmt.into.as_mut();
        let into = into.ok_or_else(|| SqlError::internal("a materialized view has no name"))?;
        let is_unlogged = |rel: &teseladb_rel_nodes::RangeVar| {
            rel.relpersistence == pg_class::RELPERSISTENCE_UNLOGGED
        };
        if into.rel.as_deref().is_some_and(is_unlogged) {
            return Err(unsupported("materialized views cannot be unlogged"));
        }
        into.view_query = Some(Box::new(query.clone()));
    }
    stmt.query = Some(query.into());
    Ok(utility(stmt.into()))
}

pub(super) fn transform_call_statement(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut stmt: CallStmt,
) -> SqlResult<Query> {
    let written = stmt.funccall.as_deref().cloned();
    let mut call = written.ok_or_else(|| SqlError::internal("a CALL has no procedure"))?;
    let mut args = Vec::with_capacity(call.args.len());
    for arg in std::mem::take(&mut call.args) {
        args.push(transform_expr(s, p, arg, ExprKind::CallArgument)?);
    }
    let name = std::mem::take(&mut call.funcname);
    let before = p.top.last_set;
    let mut made = needed(parse_call(s, p, &name, args, before, How::Procedure(call))?)?;
    assign_expr_collations(s, p, &mut made)?;
    let Node::FuncExpr(mut made) = made else {
        return Err(SqlError::internal("a CALL is not of a function"));
    };
    let function = get_function(s, made.funcid)?;
    let args = std::mem::take(&mut made.args);
    let args = expand_arguments(s, args, true, made.funcresulttype, &function)?;
    if let Some(modes) = &function.proargmodes {
        if modes.len() != args.len() {
            let message = format!(
                "proargmodes is not a 1-D char array of length {} or it contains nulls",
                args.len()
            );
            return Err(SqlError::internal(message));
        }
        for (arg, mode) in args.into_iter().zip(modes) {
            match *mode {
                pg_proc::PROARGMODE_IN | pg_proc::PROARGMODE_VARIADIC => made.args.push(arg),
                pg_proc::PROARGMODE_OUT => stmt.outargs.push(arg),
                pg_proc::PROARGMODE_INOUT => {
                    made.args.push(arg.clone());
                    stmt.outargs.push(arg);
                }
                mode => {
                    let mode = char::from(mode);
                    let message = format!("invalid argmode {mode} for procedure");
                    return Err(SqlError::internal(message));
                }
            }
        }
    } else {
        made.args = args;
    }
    stmt.funcexpr = Some(made);
    Ok(utility(stmt.into()))
}
