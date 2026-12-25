//! Translated from the distances of access/brin/brin_minmax_multi.c of the reference (see NOTICE): how far two values
//! are, to put together those that are nearest. They need not be exact.

use teseladb_rel_core::functions::{F_FLOAT8_NUMERIC, F_NUMERIC_SUB};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlResult, states};

use super::MOST_ROWS_PER_PAGE;
use crate::key::corrupted;

type Result = SqlResult<Option<Datum>>;

const USECS_PER_SEC: i64 = 1_000_000;
const USECS_PER_DAY: i64 = 86_400 * USECS_PER_SEC;
/// `PGSQL_AF_INET` and what follows the family and the bits of an address.
const ADDRESS: usize = 2;

fn number(value: f64) -> Result {
    Ok(Some(value.into()))
}

fn between_floats(a: f64, b: f64) -> f64 {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => 0.0,
        (false, false) => b - a,
        _ => f64::INFINITY,
    }
}

fn float4(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let [a, b] = [c.arg(0)?.as_f32()?, c.arg(1)?.as_f32()?];
    number(between_floats(a.into(), b.into()))
}

fn float8(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    number(between_floats(c.arg(0)?.as_f64()?, c.arg(1)?.as_f64()?))
}

fn int2(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    number(f64::from(c.arg(1)?.as_i16()?) - f64::from(c.arg(0)?.as_i16()?))
}

/// `integer`, and `oid` with the same bits.
fn int4(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let read = |value: &Datum| match value {
        Datum::Oid(oid) => Ok(oid.0 as i32),
        value => value.as_i32(),
    };
    number(f64::from(read(c.arg(1)?)?) - f64::from(read(c.arg(0)?)?))
}

fn int8(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    number(c.arg(1)?.as_i64()? as f64 - c.arg(0)?.as_i64()? as f64)
}

/// The difference of two whole numbers, as one.
fn whole(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    number(c.arg(1)?.as_i64()?.wrapping_sub(c.arg(0)?.as_i64()?) as f64)
}

fn pg_lsn(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    number(c.arg(1)?.as_i64()?.wrapping_sub(c.arg(0)?.as_i64()?) as u64 as f64)
}

/// The number of `N` bytes at a place of a value.
fn part<const N: usize>(value: &Datum, at: usize) -> SqlResult<[u8; N]> {
    let bytes = value.as_bytes()?.get(at..).and_then(|b| b.first_chunk::<N>());
    bytes.copied().ok_or_else(|| corrupted("a value of an index"))
}

fn tid(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let place = |value: &Datum| -> SqlResult<f64> {
        let half =
            |at| -> SqlResult<u32> { Ok(u32::from(u16::from_le_bytes(part::<2>(value, at)?))) };
        let block = half(0)? << 16 | half(2)?;
        Ok(f64::from(block) * f64::from(MOST_ROWS_PER_PAGE) + f64::from(half(4)?))
    };
    number(place(c.arg(1)?)? - place(c.arg(0)?)?)
}

fn numeric(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let (a, b) = (c.arg(0)?.clone(), c.arg(1)?.clone());
    let zone = Oid::INVALID;
    // What is not a number is not one either when it is taken from itself.
    let mut minus = |a: &Datum, b: &Datum| -> SqlResult<f64> {
        let less = s.call(F_NUMERIC_SUB, zone, &[Some(a.clone()), Some(b.clone())])?;
        s.call(F_FLOAT8_NUMERIC, zone, &[less])?.map_or(Ok(f64::NAN), |v| v.as_f64())
    };
    let nan = [minus(&a, &a), minus(&b, &b)].map(|v| v.is_ok_and(f64::is_nan));
    let between = match nan {
        [true, true] => Ok(0.0),
        [false, false] => minus(&b, &a),
        _ => Ok(f64::INFINITY),
    };
    match between {
        Err(e) if e.code == states::NUMERIC_VALUE_OUT_OF_RANGE => number(f64::INFINITY),
        between => number(between?),
    }
}

/// The difference of two rows of bytes, as numbers between 0 and 1.
fn between_bytes(a: &[u8], b: &[u8]) -> f64 {
    let pairs = a.iter().zip(b).rev();
    pairs.fold(0.0, |delta, (a, b)| (delta + (f64::from(*b) - f64::from(*a))) / 256.0)
}

/// `uuid`, `macaddr` and `macaddr8`.
fn bytes(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    number(between_bytes(c.arg(0)?.as_bytes()?, c.arg(1)?.as_bytes()?))
}

fn timetz(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let read = |value: &Datum| -> SqlResult<i64> {
        let zone = i32::from_le_bytes(part(value, 8)?);
        Ok(i64::from_le_bytes(part(value, 0)?).wrapping_add(i64::from(zone) * USECS_PER_SEC))
    };
    number(read(c.arg(1)?)?.wrapping_sub(read(c.arg(0)?)?) as f64)
}

fn interval(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    // The days of an interval and what is left of one more.
    let read = |value: &Datum| -> SqlResult<(i64, i64)> {
        let time = i64::from_le_bytes(part(value, 0)?);
        let days = i64::from(i32::from_le_bytes(part(value, 8)?));
        let months = i64::from(i32::from_le_bytes(part(value, 12)?));
        Ok((time / USECS_PER_DAY + days + months * 30, time % USECS_PER_DAY))
    };
    let ((a, a_rest), (b, b_rest)) = (read(c.arg(0)?)?, read(c.arg(1)?)?);
    number((b - a) as f64 + (b_rest - a_rest) as f64 / USECS_PER_DAY as f64)
}

fn inet(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    // The address without what its mask leaves out.
    let network = |value: &Datum| -> SqlResult<(u8, Vec<u8>)> {
        let [family, bits] = part(value, 0)?;
        let address = value.as_bytes()?[ADDRESS..].iter().enumerate();
        let masked = address.map(|(i, byte)| {
            let kept = usize::from(bits).saturating_sub(i * 8).min(8);
            byte & (0xFF00_u16 >> kept) as u8
        });
        Ok((family, masked.collect()))
    };
    let ((a_family, a), (b_family, b)) = (network(c.arg(0)?)?, network(c.arg(1)?)?);
    number(if a_family == b_family { between_bytes(&a, &b) } else { 1.0 })
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("brin_minmax_multi_distance_int2", int2),
        ("brin_minmax_multi_distance_int4", int4),
        ("brin_minmax_multi_distance_int8", int8),
        ("brin_minmax_multi_distance_float4", float4),
        ("brin_minmax_multi_distance_float8", float8),
        ("brin_minmax_multi_distance_numeric", numeric),
        ("brin_minmax_multi_distance_tid", tid),
        ("brin_minmax_multi_distance_uuid", bytes),
        ("brin_minmax_multi_distance_date", int4),
        ("brin_minmax_multi_distance_time", whole),
        ("brin_minmax_multi_distance_interval", interval),
        ("brin_minmax_multi_distance_timetz", timetz),
        ("brin_minmax_multi_distance_pg_lsn", pg_lsn),
        ("brin_minmax_multi_distance_macaddr", bytes),
        ("brin_minmax_multi_distance_macaddr8", bytes),
        ("brin_minmax_multi_distance_inet", inet),
        ("brin_minmax_multi_distance_timestamp", int8),
    ]);
}
