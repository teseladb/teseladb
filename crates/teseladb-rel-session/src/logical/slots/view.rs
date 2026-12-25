//! What is known of each slot. What the tables were is kept for a time and not by the slots, so a slot has all it needs or
//! it is lost: the variables that say how many files the slots keep have nothing to say.

use teseladb_rel_core::{Datum, FnCall, Row, Session};

use super::{Persistence, Slot};
use crate::logical::history::lost;
use crate::logical::node::{all as all_of, shared, sweep};
use crate::logical::{Value, rows, some_lsn, some_time};

/// `pg_get_replication_slots`.
pub(super) fn all(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    sweep::<Slot>(s)?;
    let slots = all_of::<Slot>(s)?;
    let gone = lost(&*shared(s)?, &slots)?;
    rows(call, slots.iter().map(|slot| row(slot, !gone.contains(&slot.restart))).collect())
}

fn row(slot: &Slot, whole: bool) -> Row {
    let logical = slot.is_logical();
    let status = match slot.invalidated {
        Some(_) => Some("lost"),
        None if slot.restart == 0 => None,
        None if whole => Some("reserved"),
        // Who uses it may have moved it on meanwhile.
        None if slot.active != 0 => Some("unreserved"),
        None => Some("lost"),
    };
    Row(vec![
        Some(slot.name.as_str().into()),
        logical.then(|| slot.plugin.as_str().into()),
        Some(if logical { "logical" } else { "physical" }.into()),
        logical.then(|| Datum::from(slot.database)),
        Some((slot.persistence == Persistence::Temporary).into()),
        Some((slot.active != 0).into()),
        (slot.active != 0).then_some(Datum::Int4(slot.active)),
        None,
        None,
        some_lsn(slot.restart),
        some_lsn(slot.confirmed),
        status.map(Datum::from),
        None,
        Some(slot.two_phase.into()),
        if slot.two_phase { some_lsn(slot.two_phase_at) } else { None },
        some_time(slot.inactive_since),
        // Nothing takes away the rows that a slot reads while its history is there.
        logical.then(|| false.into()),
        slot.invalidated.map(|why| why.name().into()),
        Some(slot.failover.into()),
        Some(false.into()),
        None,
    ])
}
