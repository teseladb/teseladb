//! Translated from check_srf_call_placement of parser/parse_func.c of the reference (see NOTICE).

use teseladb_rel_core::{SqlError, SqlResult, states};

use crate::analyze::kind::ExprKind;
use crate::analyze::state::{ParseState, RowSource};

/// Checks that a function that gives rows can be where it is. `before` is the last one there was before its arguments,
/// which tells whether one of them gives rows.
pub fn check_set_placement(
    p: &mut ParseState<'_>,
    before: Option<RowSource>,
    location: i32,
) -> SqlResult<()> {
    let refused = |message: String| SqlError::new(states::FEATURE_NOT_SUPPORTED, message);
    let kind = p.top.expr_kind;
    let place = match kind {
        ExprKind::None | ExprKind::Other => return Ok(()),
        ExprKind::SelectTarget
        | ExprKind::InsertTarget
        | ExprKind::GroupBy
        | ExprKind::OrderBy
        | ExprKind::DistinctOn
        | ExprKind::ValuesSingle => {
            p.top.has_target_sets = true;
            return Ok(());
        }
        ExprKind::FromFunction => {
            let Some(inner) = p.top.last_set.filter(|last| Some(*last) != before) else {
                return Ok(());
            };
            let message = "set-returning functions must appear at top level of FROM";
            return Err(p.at(refused(message.to_owned()), inner.location));
        }
        ExprKind::WindowPartition
        | ExprKind::WindowOrder
        | ExprKind::WindowFrameRange
        | ExprKind::WindowFrameRows
        | ExprKind::WindowFrameGroups => "window definitions",
        _ => kind.place(),
    };
    let message = format!("set-returning functions are not allowed in {place}");
    Err(p.at(refused(message), location))
}
