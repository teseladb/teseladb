//! The functions of the triggers of every table. Translated from utils/adt/trigfuncs.c, commands/constraint.c and
//! `pg_trigger_depth` of commands/trigger.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::trigger::{TriggerData, TriggerOp, TriggerWhen};
use teseladb_rel_core::{Datum, FnCall, PgFn, Session, SqlResult};

use super::queue::Written;
use super::{Depth, protocol};
use crate::modify::duplicate;

/// By their `prosrc`.
pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_trigger_depth", depth),
    ("suppress_redundant_updates_trigger", suppress_redundant_updates),
    ("unique_key_recheck", recheck_unique_key),
];

fn depth(s: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(s.slot::<Depth>().0.into()))
}

/// The trigger a function is called by.
pub(crate) fn data_of(call: &FnCall<'_>) -> Option<Rc<TriggerData>> {
    call.state.context.clone()?.downcast().ok()
}

fn suppress_redundant_updates(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let must =
        |what: &str| protocol(format!("suppress_redundant_updates_trigger: must be called {what}"));
    let data = data_of(call).ok_or_else(|| must("as trigger"))?;
    if data.op != TriggerOp::Update {
        return Err(must("on update"));
    }
    if data.when != TriggerWhen::Before {
        return Err(must("before update"));
    }
    if !data.for_each_row {
        return Err(must("for each row"));
    }
    if data.row != data.new_row {
        data.result.borrow_mut().clone_from(&data.new_row);
    }
    Ok(None)
}

/// Looks again at a key that was there when its row was written (`unique_key_recheck`).
fn recheck_unique_key(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let must = |what: &str| protocol(format!("function \"unique_key_recheck\" {what}"));
    let data = data_of(call).ok_or_else(|| must("was not called by trigger manager"))?;
    if data.when != TriggerWhen::After || !data.for_each_row {
        return Err(must("must be fired AFTER ROW"));
    }
    if !matches!(data.op, TriggerOp::Insert | TriggerOp::Update) {
        return Err(must("must be fired for INSERT or UPDATE"));
    }
    let place = s.slot::<Written>().0.as_ref().and_then(|r| r.system.as_ref()).cloned();
    let Some(place) = place else {
        return Err(must("was not called by trigger manager"));
    };
    let rel = &data.relation;
    // It may have changed since, or be gone: the event of its last version sees to it.
    let Some(row) = s.store().fetch_latest(s, rel, &place.id)? else { return Ok(None) };
    let index = data.trigger.constraint_index;
    let Some(other) = s.store().check_unique(s, rel, index, &row.id)? else { return Ok(None) };
    let existing = s.store().fetch_latest(s, rel, &other)?;
    Err(duplicate(s, rel, index, &row.row, existing.as_ref().map(|e| &e.row))?)
}
