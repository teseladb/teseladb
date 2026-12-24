//! `WHERE CURRENT OF`: the row where a cursor is. Translated from executor/execCurrent.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::services::RowId;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::kept::CursorRow;
use teseladb_rel_nodes::pipeline::Params;
use teseladb_rel_nodes::{CurrentOfExpr, Node};

use crate::modify::lock_of;
use crate::node::PlanNode;
use crate::state::EState;

/// The row of a table the cursor of the expression is on; `None` when its row comes from another table.
pub(crate) fn current_of(
    s: &mut Session,
    es: &EState,
    of: &CurrentOfExpr,
    table: Oid,
) -> SqlResult<Option<RowId>> {
    let from_param;
    let name = match &of.cursor_name {
        Some(name) => name,
        None => {
            from_param = cursor_param(s, &es.params, of.cursor_param)?;
            &from_param
        }
    };
    let CursorRow(row) = *s.slot::<CursorRow>();
    row(s, name, table)
}

/// The name of the cursor in a parameter (`fetch_cursor_param_value`).
fn cursor_param(s: &mut Session, params: &Params, number: i32) -> SqlResult<String> {
    let param = usize::try_from(number).ok().and_then(|n| params.get(n.checked_sub(1)?));
    let Some((kind, Some(value))) = param.filter(|(kind, _)| kind.is_valid()) else {
        let message = format!("no value found for parameter {number}");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, message));
    };
    if *kind != pg_type::REFCURSOROID {
        let given = teseladb_rel_catalog::lsyscache::format_type_be(s, *kind)?;
        let message = format!(
            "type of parameter {number} ({given}) does not match that when preparing the plan (refcursor)"
        );
        return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
    }
    Ok(value.as_str()?.to_owned())
}

/// The row of a table that the last row of a plan comes from. `cursor` is its name and whether it is on a row.
pub(crate) fn current_row(
    s: &mut Session,
    es: &Rc<EState>,
    plan: &PlanNode,
    (cursor, on_row): (&str, bool),
    table: Oid,
) -> SqlResult<Option<RowId>> {
    let name = &s.relation(table)?.name.clone();
    let fail = |message: String| Err(SqlError::new(states::INVALID_CURSOR_STATE, message));
    let place = if es.stmt.row_marks.is_empty() {
        let Some(place) = plan.place_in(es, table) else {
            return fail(format!(
                "cursor \"{cursor}\" is not a simply updatable scan of table \"{name}\""
            ));
        };
        place.and_then(|slot| slot.system.as_ref().map(|system| system.id.clone()))
    } else {
        // The rows it locks say which one it is, even under a join.
        let mut of_table = None;
        for mark in &es.stmt.row_marks {
            let Node::PlanRowMark(mark) = mark else { continue };
            if lock_of(mark.mark_type).is_none()
                || mark.is_parent
                || es.range_table(mark.rti)?.relid != table
            {
                continue;
            }
            if of_table.replace(mark.rti).is_some() {
                return fail(format!(
                    "cursor \"{cursor}\" has multiple FOR UPDATE/SHARE references to table \"{name}\""
                ));
            }
        }
        let Some(rti) = of_table else {
            return fail(format!(
                "cursor \"{cursor}\" does not have a FOR UPDATE/SHARE reference to table \"{name}\""
            ));
        };
        es.locked.borrow().get(&rti).cloned().flatten()
    };
    if !on_row {
        return fail(format!("cursor \"{cursor}\" is not positioned on a row"));
    }
    Ok(place)
}
