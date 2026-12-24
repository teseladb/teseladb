//! `range_agg` and `range_intersect_agg`.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};

use super::{Multirange, ops, take_apart};
use crate::array::arg_type;
use crate::range::{Range, multirange_info};
use crate::support::agg::{state, state_or};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("range_agg_transfn", range_agg_transfn),
        ("range_agg_finalfn", range_agg_finalfn),
        ("multirange_agg_transfn", multirange_agg_transfn),
        ("multirange_intersect_agg_transfn", intersect_transfn),
    ]);
}

/// The ranges so far.
#[derive(Default)]
struct Seen(Vec<Range>);

fn check(s: &mut Session, call: &FnCall<'_>, kind: u8, message: &str) -> SqlResult<()> {
    if call.state.agg.is_none() {
        let name = &call.info.name;
        return Err(SqlError::internal(format!("{name} called in non-aggregate context")));
    }
    if s.type_info(arg_type(call, 1)?)?.kind != kind {
        return Err(SqlError::internal(message));
    }
    Ok(())
}

fn range_agg_transfn(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    check(s, call, pg_type::TYPTYPE_RANGE, "range_agg must be called with a range")?;
    let range = match call.arg_opt(1) {
        Some(value) => Some(crate::range::take_apart(s, value)?.1),
        None => None,
    };
    state_or(call, Seen::default)?.0.extend(range);
    Ok(None)
}

fn multirange_agg_transfn(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    check(s, call, pg_type::TYPTYPE_MULTIRANGE, "range_agg must be called with a multirange")?;
    let ranges = match call.arg_opt(1) {
        None => vec![],
        Some(value) => {
            let (info, value) = take_apart(s, value)?;
            // A multirange without ranges still makes the result one and not a null.
            if value.ranges.is_empty() { vec![Range::empty(info.type_oid)] } else { value.ranges }
        }
    };
    state_or(call, Seen::default)?.0.extend(ranges);
    Ok(None)
}

fn range_agg_finalfn(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(Seen(ranges)) = state::<Seen>(call)? else { return Ok(None) };
    if ranges.is_empty() {
        return Ok(None);
    }
    let ranges = ranges.clone();
    let info = multirange_info(s, call.info.result_type)?;
    Multirange::new(s, &info, ranges)?.to_datum(&info).map(Some)
}

fn intersect_transfn(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let message = "range_intersect_agg must be called with a multirange";
    check(s, call, pg_type::TYPTYPE_MULTIRANGE, message)?;
    let (info, result) = take_apart(s, call.arg(0)?)?;
    let current = Multirange::from_datum(call.arg(1)?, &info)?;
    let ranges = ops::intersect(s, &info, &result.ranges, &current.ranges)?;
    Multirange::new(s, &info, ranges)?.to_datum(&info).map(Some)
}
