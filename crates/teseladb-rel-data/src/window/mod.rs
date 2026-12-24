//! The functions of windows. Translated from utils/adt/windowfuncs.c of the reference (see NOTICE).

use std::any::Any;
use std::rc::Rc;

use teseladb_rel_core::window::{Seek, Window};
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

/// What a function keeps for the partition, made in its first row.
fn kept<'a, T: Any + Default>(call: &'a mut FnCall<'_>) -> SqlResult<&'a mut T> {
    let kept = call.state.extra.get_or_insert_with(|| Box::new(T::default()));
    kept.downcast_mut()
        .ok_or_else(|| SqlError::internal("a window function found what another one keeps"))
}

/// The rank of the current row; 0 before the first one.
#[derive(Default)]
struct Rank(i64);

/// Whether the current row is after the ones equal to the row before. Also keeps the first rank.
fn is_next(s: &mut Session, window: &dyn Window, call: &mut FnCall<'_>) -> SqlResult<bool> {
    let position = window.position();
    let rank = kept::<Rank>(call)?;
    let next = if rank.0 == 0 {
        rank.0 = 1;
        false
    } else {
        !window.are_peers(s, position - 1, position)?
    };
    window.set_mark(s, position)?;
    Ok(next)
}

fn row_number(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    let position = window.position();
    window.check_null_treatment(false, &call.info.name)?;
    window.set_mark(s, position)?;
    Ok(Some((position + 1).into()))
}

fn rank_of(s: &mut Session, call: &mut FnCall<'_>, window: &Rc<dyn Window>) -> SqlResult<i64> {
    window.check_null_treatment(false, &call.info.name)?;
    let next = is_next(s, &**window, call)?;
    let rank = kept::<Rank>(call)?;
    if next {
        rank.0 = window.position() + 1;
    }
    Ok(rank.0)
}

fn rank(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    Ok(Some(rank_of(s, call, &window)?.into()))
}

fn dense_rank(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    window.check_null_treatment(false, &call.info.name)?;
    let next = is_next(s, &*window, call)?;
    let rank = kept::<Rank>(call)?;
    rank.0 += i64::from(next);
    Ok(Some(rank.0.into()))
}

fn percent_rank(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    let rows = window.row_count(s)?;
    let rank = rank_of(s, call, &window)?;
    let result = if rows <= 1 { 0.0 } else { (rank - 1) as f64 / (rows - 1) as f64 };
    Ok(Some(result.into()))
}

fn cume_dist(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    let rows = window.row_count(s)?;
    window.check_null_treatment(false, &call.info.name)?;
    let next = is_next(s, &*window, call)?;
    let mut rank = kept::<Rank>(call)?.0;
    if next || rank == 1 {
        // The rank is that of the last one of its equals.
        rank = window.position() + 1;
        while rank < rows && window.are_peers(s, rank - 1, rank)? {
            rank += 1;
        }
        kept::<Rank>(call)?.0 = rank;
    }
    Ok(Some((rank as f64 / rows as f64).into()))
}

/// Where `ntile` is.
#[derive(Default)]
struct Tile {
    /// The current one; 0 before the first row.
    number: i32,
    /// The rows of it so far.
    rows: i64,
    /// The rows it has to have.
    size: i64,
    /// How many of the first ones have a row more.
    remainder: i64,
}

fn ntile(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    window.check_null_treatment(false, &call.info.name)?;
    if kept::<Tile>(call)?.number == 0 {
        let rows = window.row_count(s)?;
        let Some(tiles) = window.arg_current(s, 0)? else { return Ok(None) };
        let tiles = i64::from(tiles.as_i32()?);
        if tiles <= 0 {
            let message = "argument of ntile must be greater than zero";
            return Err(SqlError::new(states::INVALID_ARGUMENT_FOR_NTILE, message));
        }
        let (size, remainder) = match rows / tiles {
            0 => (1, 0),
            size => (size + i64::from(rows % tiles != 0), rows % tiles),
        };
        *kept(call)? = Tile { number: 1, rows: 0, size, remainder };
    }
    let tile = kept::<Tile>(call)?;
    tile.rows += 1;
    if tile.size < tile.rows {
        if tile.remainder != 0 && i64::from(tile.number) == tile.remainder {
            tile.remainder = 0;
            tile.size -= 1;
        }
        tile.number += 1;
        tile.rows = 1;
    }
    Ok(Some(tile.number.into()))
}

/// `lag` and `lead`. An offset that is given can change from row to row, so it does not say that the rows before will not be
/// asked for.
fn other_row(s: &mut Session, call: &mut FnCall<'_>, forward: bool) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    window.check_null_treatment(true, &call.info.name)?;
    let given = call.args.len() > 1;
    let offset = if given {
        let Some(offset) = window.arg_current(s, 1)? else { return Ok(None) };
        offset.as_i32()?
    } else {
        1
    };
    let offset = if forward { offset } else { offset.wrapping_neg() };
    match window.arg_in_partition(s, 0, offset, Seek::Current, !given)? {
        Some(value) => Ok(value),
        None if call.args.len() > 2 => window.arg_current(s, 2),
        None => Ok(None),
    }
}

fn of_frame(s: &mut Session, call: &mut FnCall<'_>, from: Seek) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    window.check_null_treatment(true, &call.info.name)?;
    Ok(window.arg_in_frame(s, 0, 0, from, true)?.flatten())
}

fn nth_value(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    window.check_null_treatment(true, &call.info.name)?;
    let Some(nth) = window.arg_current(s, 1)? else { return Ok(None) };
    let nth = nth.as_i32()?;
    if nth <= 0 {
        let message = "argument of nth_value must be greater than zero";
        return Err(SqlError::new(states::INVALID_ARGUMENT_FOR_NTH_VALUE, message));
    }
    Ok(window.arg_in_frame(s, 0, nth - 1, Seek::Head, false)?.flatten())
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("window_row_number", row_number),
        ("window_rank", rank),
        ("window_dense_rank", dense_rank),
        ("window_percent_rank", percent_rank),
        ("window_cume_dist", cume_dist),
        ("window_ntile", ntile),
        ("window_lag", |s, c| other_row(s, c, false)),
        ("window_lag_with_offset", |s, c| other_row(s, c, false)),
        ("window_lag_with_offset_and_default", |s, c| other_row(s, c, false)),
        ("window_lead", |s, c| other_row(s, c, true)),
        ("window_lead_with_offset", |s, c| other_row(s, c, true)),
        ("window_lead_with_offset_and_default", |s, c| other_row(s, c, true)),
        ("window_first_value", |s, c| of_frame(s, c, Seek::Head)),
        ("window_last_value", |s, c| of_frame(s, c, Seek::Tail)),
        ("window_nth_value", nth_value),
    ]);
}

#[cfg(test)]
mod tests;
