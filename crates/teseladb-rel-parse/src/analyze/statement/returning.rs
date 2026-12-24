//! Translated from transformReturningClause of parser/analyze.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    Alias, Node, Query, ReturningClause, ReturningOptionKind, VarReturningType, expr_location,
};

use super::columns;
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::{add_item, item_of_name};
use crate::analyze::state::{NsColumn, NsItem, ParseState};
use crate::analyze::target_list::{mark_origins, resolve_unknowns, transform_target_list};

/// Lets the old or the new row of the table be used by a name.
fn add_row(p: &mut ParseState<'_>, name: &str, returning: VarReturningType) -> SqlResult<()> {
    let target = p.top.target_item.clone().unwrap_or_default();
    let eref = p.top.entry(target.rtindex)?.eref.as_deref();
    let colnames = eref.map(|a| a.colnames.clone()).unwrap_or_default();
    let column = |c: &NsColumn| NsColumn { returning, ..c.clone() };
    let item = NsItem {
        names: Rc::new(Alias { aliasname: Some(name.to_owned()), colnames }),
        columns: target.columns.iter().map(column).collect(),
        returning,
        ..target
    };
    add_item(p, &item, false, true, false);
    Ok(())
}

/// Whether the query itself has an entry of a name; those of the queries around do not count.
fn is_used(p: &ParseState<'_>, name: &str) -> SqlResult<bool> {
    Ok(item_of_name(p, 0, name, -1)?.is_some())
}

/// The analysis of `RETURNING`, if there is one.
pub(super) fn transform_returning(
    s: &mut Session,
    p: &mut ParseState<'_>,
    query: &mut Query,
    clause: Option<Box<ReturningClause>>,
    kind: ExprKind,
) -> SqlResult<()> {
    let Some(clause) = clause else { return Ok(()) };
    let visible = p.top.namespace.len();
    for option in clause.options {
        let Node::ReturningOption(option) = option else {
            return Err(SqlError::internal("an option of RETURNING is not one"));
        };
        let name = option.value.unwrap_or_default();
        let (alias, what, row) = match option.option {
            ReturningOptionKind::ReturningOptionOld => {
                (&mut query.returning_old_alias, "OLD", VarReturningType::VarReturningOld)
            }
            ReturningOptionKind::ReturningOptionNew => {
                (&mut query.returning_new_alias, "NEW", VarReturningType::VarReturningNew)
            }
        };
        if alias.is_some() {
            let message = format!("{what} cannot be specified multiple times");
            return Err(p.error(states::SYNTAX_ERROR, message, option.location));
        }
        *alias = Some(name.clone());
        if is_used(p, &name)? {
            let message = format!("table name \"{name}\" specified more than once");
            return Err(p.error(states::DUPLICATE_ALIAS, message, option.location));
        }
        add_row(p, &name, row)?;
    }
    for (alias, name, row) in [
        (&mut query.returning_old_alias, "old", VarReturningType::VarReturningOld),
        (&mut query.returning_new_alias, "new", VarReturningType::VarReturningNew),
    ] {
        if alias.is_none() && !is_used(p, name)? {
            *alias = Some(name.to_owned());
            add_row(p, name, row)?;
        }
    }
    // Its columns have their own numbers.
    let next = std::mem::replace(&mut p.top.next_resno, 1);
    let location = clause.exprs.first().map_or(-1, expr_location);
    let mut list = transform_target_list(s, p, clause.exprs, kind)?;
    if list.is_empty() {
        let message = "RETURNING must have at least one column";
        return Err(p.error(states::SYNTAX_ERROR, message, location));
    }
    mark_origins(p, &mut list)?;
    if p.top.resolve_unknowns {
        resolve_unknowns(s, p, &mut list)?;
    }
    query.returning_list = columns(list);
    p.top.namespace.drain(visible..);
    p.top.next_resno = next;
    Ok(())
}
