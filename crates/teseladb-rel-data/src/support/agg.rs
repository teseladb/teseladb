//! The state of an aggregate between its rows.
//!
//! A transition whose state is `internal` keeps it in `AggState::internal` and gives a null: whether there is a state is
//! whether that has a value. The function that joins two partial states finds the second one in `FnState::extra`, and the
//! one that reads a state sent by another node leaves it in `AggState::internal`.

use std::any::Any;

use teseladb_rel_core::fmgr::AggState;
use teseladb_rel_core::{FnCall, SqlError, SqlResult};

fn agg<'a>(call: &'a mut FnCall<'_>) -> SqlResult<&'a mut AggState> {
    let name = &call.info.name;
    call.state
        .agg
        .as_mut()
        .ok_or_else(|| SqlError::internal(format!("{name} called in non-aggregate context")))
}

/// The state, if there is one yet.
pub fn state<'a, T: 'static>(call: &'a mut FnCall<'_>) -> SqlResult<Option<&'a mut T>> {
    match &mut agg(call)?.internal {
        None => Ok(None),
        Some(state) => state
            .downcast_mut()
            .map(Some)
            .ok_or_else(|| SqlError::internal("an aggregate found the state of another")),
    }
}

/// The state, made if there is none yet.
pub fn state_or<'a, T: 'static>(
    call: &'a mut FnCall<'_>,
    make: impl FnOnce() -> T,
) -> SqlResult<&'a mut T> {
    let agg = agg(call)?;
    let state = agg.internal.get_or_insert_with(|| Box::new(make()));
    state
        .downcast_mut()
        .ok_or_else(|| SqlError::internal("an aggregate found the state of another"))
}

/// Changes the state for another.
pub fn set_state<T: 'static>(call: &mut FnCall<'_>, state: T) -> SqlResult<()> {
    agg(call)?.internal = Some(Box::new(state));
    Ok(())
}

/// Takes the second state of a function that joins two.
pub fn other_state<T: Any>(call: &mut FnCall<'_>) -> SqlResult<Option<T>> {
    match call.state.extra.take() {
        None => Ok(None),
        Some(state) => state
            .downcast::<T>()
            .map(|state| Some(*state))
            .map_err(|_| SqlError::internal("an aggregate found the state of another")),
    }
}
