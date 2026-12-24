//! The functions of the types with a date and an hour, by the name that the catalog gives them.

use super::*;

/// Registers the functions.
pub(crate) fn register(table: &mut FnTable) {
    table.add(&compare!(
        i64,
        |a: i64, b: i64| a.cmp(&b),
        [
            "timestamp_eq",
            "timestamp_ne",
            "timestamp_lt",
            "timestamp_le",
            "timestamp_gt",
            "timestamp_ge"
        ]
    ));
    register_text(table);
    register_local(table);
    register_zoned(table);
    register_parts(table);
    register_mixed(table);
}

fn register_text(table: &mut FnTable) {
    table.add(&[
        (
            "timestamp_in",
            soft_with!(|s, text: &str, _type: u32, typmod: i32| parse(s, text, typmod, false)),
        ),
        (
            "timestamptz_in",
            soft_with!(|s, text: &str, _type: u32, typmod: i32| parse(s, text, typmod, true)),
        ),
        ("timestamp_out", with!(|s, value: i64| to_text(s, value, false)?)),
        ("timestamptz_out", with!(|s, value: i64| to_text(s, value, true)?)),
        (
            "timestamp_recv",
            f!(|bytes: &[u8], _type: u32, typmod: i32| receive(bytes, typmod, None)?),
        ),
        (
            "timestamptz_recv",
            with!(|s, bytes: &[u8], _type: u32, typmod: i32| {
                receive(bytes, typmod, Some(&session_zone(s)?))?
            }),
        ),
        ("timestamp_send", f!(|value: i64| value.to_be_bytes().to_vec())),
        ("timestamptz_send", f!(|value: i64| value.to_be_bytes().to_vec())),
        ("timestamptypmodin", with!(|s, array: &Datum| typmod_in(s, array, "TIMESTAMP", false)?)),
        ("timestamptztypmodin", with!(|s, array: &Datum| typmod_in(s, array, "TIMESTAMP", true)?)),
        ("timestamptypmodout", f!(|typmod: i32| typmod_out(typmod, false))),
        ("timestamptztypmodout", f!(|typmod: i32| typmod_out(typmod, true))),
        ("timestamp_scale", soft!(|value: i64, typmod: i32| apply_typmod(value, typmod))),
        ("timestamptz_scale", soft!(|value: i64, typmod: i32| apply_typmod(value, typmod))),
        ("now", |s, _| ok(s.env().transaction_start())),
        ("statement_timestamp", |s, _| ok(s.env().statement_start())),
        ("clock_timestamp", |s, _| ok(s.env().now())),
        ("timeofday", |s, _| ok(time_of_day(s)?)),
        ("make_timestamp", |_, c| ok(make(c)?)),
        ("make_timestamptz", |s, c| {
            let value = make(c)?;
            ok(zoned(s, value)?)
        }),
        ("make_timestamptz_at_timezone", |s, c| {
            let (value, zone): (i64, &str) = (make(c)?, get(c.args, 6)?);
            let west = west_of(s, &mut to_parts(value, None)?, zone)?;
            ok(checked(value.checked_add(i64::from(west) * SECOND))?)
        }),
        ("float8_timestamptz", f!(|seconds: f64| from_seconds(seconds)?)),
    ]);
}

fn register_local(table: &mut FnTable) {
    use crate::hash::{fold_i64, hash_u32, hash_u32_extended};
    let hash = f!(|value: i64| hash_u32(fold_i64(value)) as i32);
    let hash_extended = f!(|value: i64, seed: u64| hash_u32_extended(fold_i64(value), seed) as i64);
    table.add(&[
        ("timestamp_finite", f!(|value: i64| is_finite(value))),
        ("timestamp_cmp", f!(|a: i64, b: i64| a.cmp(&b) as i32)),
        ("timestamp_larger", f!(|a: i64, b: i64| a.max(b))),
        ("timestamp_smaller", f!(|a: i64, b: i64| a.min(b))),
        ("timestamp_hash", hash),
        ("timestamptz_hash", hash),
        ("timestamp_hash_extended", hash_extended),
        ("timestamptz_hash_extended", hash_extended),
        ("timestamp_mi", f!(|a: i64, b: i64| subtract(a, b)?)),
        (
            "timestamp_pl_interval",
            f!(|value: i64, span: Interval| add_interval(value, span, None)?),
        ),
        (
            "timestamp_mi_interval",
            f!(|value: i64, span: Interval| sub_interval(value, span, None)?),
        ),
        ("timestamp_age", f!(|a: i64, b: i64| age(a, b, None)?)),
        (
            "timestamp_bin",
            f!(|stride: Interval, value: i64, origin: i64| bin(stride, value, origin)?),
        ),
        (
            "timestamptz_bin",
            f!(|stride: Interval, value: i64, origin: i64| bin(stride, value, origin)?),
        ),
        (
            "in_range_timestamp_interval",
            f!(|value: i64, base: i64, offset: Interval, sub: bool, less: bool| {
                in_range(value, base, offset, (sub, less), None)?
            }),
        ),
        ("overlaps_timestamp", |_, c| {
            let end = |n| get_opt::<i64>(c.args, n);
            Ok(overlaps([end(0)?, end(1)?, end(2)?, end(3)?], |a, b| a.cmp(&b)).map(Datum::from))
        }),
        ("generate_series_timestamp", |s, c| series(s, c, false)),
        ("generate_series_timestamptz", |s, c| series(s, c, true)),
        ("generate_series_timestamptz_at_zone", |s, c| series(s, c, true)),
    ]);
}

fn register_zoned(table: &mut FnTable) {
    let to_zoned = soft_with!(|s, value: i64| zoned(s, value));
    let to_local = soft_with!(|s, value: i64| local(s, value));
    table.add(&[
        ("timestamp_timestamptz", to_zoned),
        ("timestamp_at_local", to_zoned),
        ("timestamptz_timestamp", to_local),
        ("timestamptz_at_local", to_local),
        ("timestamp_zone", with!(|s, zone: &str, value: i64| at_zone(s, zone, value)?)),
        ("timestamptz_zone", with!(|s, zone: &str, value: i64| in_zone(s, zone, value)?)),
        ("timestamp_izone", with!(|s, zone: Interval, value: i64| at_interval(s, zone, value, 1)?)),
        (
            "timestamptz_izone",
            with!(|s, zone: Interval, value: i64| at_interval(s, zone, value, -1)?),
        ),
        ("timestamptz_age", with!(|s, a: i64, b: i64| age(a, b, Some(&session_zone(s)?))?)),
        (
            "timestamptz_pl_interval",
            with!(|s, value: i64, span: Interval| {
                add_interval(value, span, Some(&session_zone(s)?))?
            }),
        ),
        (
            "timestamptz_mi_interval",
            with!(|s, value: i64, span: Interval| {
                sub_interval(value, span, Some(&session_zone(s)?))?
            }),
        ),
        (
            "timestamptz_pl_interval_at_zone",
            with!(|s, value: i64, span: Interval, zone: &str| {
                add_interval(value, span, Some(&zone_of_name(s, zone)?))?
            }),
        ),
        (
            "timestamptz_mi_interval_at_zone",
            with!(|s, value: i64, span: Interval, zone: &str| {
                sub_interval(value, span, Some(&zone_of_name(s, zone)?))?
            }),
        ),
        (
            "in_range_timestamptz_interval",
            with!(|s, value: i64, base: i64, offset: Interval, sub: bool, less: bool| {
                in_range(value, base, offset, (sub, less), Some(&session_zone(s)?))?
            }),
        ),
    ]);
}

fn register_parts(table: &mut FnTable) {
    table.add(&[
        ("timestamp_trunc", f!(|unit: &str, value: i64| truncate(unit, value, None)?)),
        (
            "timestamptz_trunc",
            with!(|s, unit: &str, value: i64| truncate(unit, value, Some(&session_zone(s)?))?),
        ),
        (
            "timestamptz_trunc_zone",
            with!(|s, unit: &str, value: i64, zone: &str| {
                truncate(unit, value, Some(&zone_of_name(s, zone)?))?
            }),
        ),
        ("timestamp_part", |_, c| extract(c, None, false)),
        ("extract_timestamp", |_, c| extract(c, None, true)),
        ("timestamptz_part", |s, c| extract(c, Some(&session_zone(s)?), false)),
        ("extract_timestamptz", |s, c| extract(c, Some(&session_zone(s)?), true)),
    ]);
}

/// The comparisons of a timestamp without a zone with one with it, in both orders.
macro_rules! mixed {
    ($test:expr) => {
        [
            with!(|s, a: i64, b: i64| $test(cmp_edge(to_zoned(s, a)?, b))),
            with!(|s, a: i64, b: i64| $test(cmp_edge(to_zoned(s, b)?, a).reverse())),
        ]
    };
}

fn register_mixed(table: &mut FnTable) {
    let [eq, eq_back] = mixed!(Ordering::is_eq);
    let [ne, ne_back] = mixed!(Ordering::is_ne);
    let [lt, lt_back] = mixed!(Ordering::is_lt);
    let [le, le_back] = mixed!(Ordering::is_le);
    let [gt, gt_back] = mixed!(Ordering::is_gt);
    let [ge, ge_back] = mixed!(Ordering::is_ge);
    let [cmp, cmp_back] = mixed!(|o: Ordering| o as i32);
    table.add(&[
        ("timestamp_eq_timestamptz", eq),
        ("timestamp_ne_timestamptz", ne),
        ("timestamp_lt_timestamptz", lt),
        ("timestamp_le_timestamptz", le),
        ("timestamp_gt_timestamptz", gt),
        ("timestamp_ge_timestamptz", ge),
        ("timestamp_cmp_timestamptz", cmp),
        ("timestamptz_eq_timestamp", eq_back),
        ("timestamptz_ne_timestamp", ne_back),
        ("timestamptz_lt_timestamp", lt_back),
        ("timestamptz_le_timestamp", le_back),
        ("timestamptz_gt_timestamp", gt_back),
        ("timestamptz_ge_timestamp", ge_back),
        ("timestamptz_cmp_timestamp", cmp_back),
    ]);
}
