//! Translated from utils/adt/float.c of the reference (see NOTICE): `real` and `double precision`.

mod agg;
mod math;
mod special;
pub mod text;

use std::cmp::Ordering;

use teseladb_rel_core::{FnTable, SqlError, SqlResult, states};

pub use text::{format_f32, format_f64, parse_f32, parse_f64, percent_g, read_real};

use crate::support::{
    Ret, bad_frame_size, compare, division_by_zero, f, get, ok, out_of_range, soft,
};
use crate::wire::binary;

/// The error of a result too large.
#[cold]
pub fn overflow() -> SqlError {
    SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "value out of range: overflow")
}

/// The error of a result too close to zero.
#[cold]
pub fn underflow() -> SqlError {
    SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "value out of range: underflow")
}

/// The operations of a number with the checks of the reference.
macro_rules! checked {
    ($type:ident, $compare:ident, $add:ident, $sub:ident, $mul:ident, $div:ident) => {
        /// The order of two numbers: `NaN` is equal to itself and after everything else.
        pub fn $compare(a: $type, b: $type) -> Ordering {
            a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
        }

        /// The sum, which overflows.
        pub fn $add(a: $type, b: $type) -> SqlResult<$type> {
            let result = a + b;
            if result.is_infinite() && !a.is_infinite() && !b.is_infinite() {
                return Err(overflow());
            }
            Ok(result)
        }

        /// The difference, which overflows.
        pub fn $sub(a: $type, b: $type) -> SqlResult<$type> {
            $add(a, -b)
        }

        /// The product, which overflows and underflows.
        pub fn $mul(a: $type, b: $type) -> SqlResult<$type> {
            let result = a * b;
            if result.is_infinite() && !a.is_infinite() && !b.is_infinite() {
                return Err(overflow());
            }
            if result == 0.0 && a != 0.0 && b != 0.0 {
                return Err(underflow());
            }
            Ok(result)
        }

        /// The quotient, which overflows and underflows.
        pub fn $div(a: $type, b: $type) -> SqlResult<$type> {
            if b == 0.0 && !a.is_nan() {
                return Err(division_by_zero());
            }
            let result = a / b;
            if result.is_infinite() && !a.is_infinite() {
                return Err(overflow());
            }
            if result == 0.0 && a != 0.0 && !b.is_infinite() {
                return Err(underflow());
            }
            Ok(result)
        }
    };
}
checked!(f32, compare_f32, add_f32, sub_f32, mul_f32, div_f32);
checked!(f64, compare_f64, add, sub, mul, div);

/// The value as four bytes, which overflows and underflows.
pub fn to_f32(value: f64) -> SqlResult<f32> {
    let result = value as f32;
    if result.is_infinite() && !value.is_infinite() {
        return Err(overflow());
    }
    if result == 0.0 && value != 0.0 {
        return Err(underflow());
    }
    Ok(result)
}

/// The integer of a number, with ties to the even one.
fn to_integer(value: f64, bits: u32, name: &str) -> SqlResult<i64> {
    let value = value.round_ties_even();
    let limit = 2f64.powi(bits as i32 - 1);
    if !(-limit..limit).contains(&value) {
        return Err(out_of_range(name));
    }
    Ok(value as i64)
}

fn in_range(value: f64, base: f64, offset: f64, back: bool, less: bool) -> SqlResult<bool> {
    if offset.is_nan() || offset < 0.0 {
        return Err(bad_frame_size());
    }
    if value.is_nan() || base.is_nan() {
        return Ok(match (value.is_nan(), base.is_nan()) {
            (true, true) => true,
            (true, false) => !less,
            _ => less,
        });
    }
    // The other infinity plus an infinite offset is taken as any value.
    if offset.is_infinite() && base.is_infinite() && (base > 0.0) == back {
        return Ok(true);
    }
    let bound = if back { base - offset } else { base + offset };
    Ok(if less { value <= bound } else { value >= bound })
}

fn width_bucket(value: f64, low: f64, high: f64, count: i32) -> SqlResult<i32> {
    let bad =
        |message| Err(SqlError::new(states::INVALID_ARGUMENT_FOR_WIDTH_BUCKET_FUNCTION, message));
    if count <= 0 {
        return bad("count must be greater than zero");
    }
    if low.is_nan() || high.is_nan() {
        return bad("lower and upper bounds cannot be NaN");
    }
    if low.is_infinite() || high.is_infinite() {
        return bad("lower and upper bounds must be finite");
    }
    if low == high {
        return bad("lower bound cannot equal upper bound");
    }
    let order = compare_f64(low, high);
    if compare_f64(value, low) == order {
        return Ok(0);
    }
    if compare_f64(value, high) != order {
        return count.checked_add(1).ok_or_else(|| out_of_range("integer"));
    }
    let share = if (high - low).is_infinite() {
        (value / 2.0 - low / 2.0) / (high / 2.0 - low / 2.0)
    } else {
        (value - low) / (high - low)
    };
    // Rounding can give the bucket after the last one.
    Ok(((f64::from(count) * share) as i32).min(count - 1) + 1)
}

fn comparisons(table: &mut FnTable) {
    fn mixed(a: f32, b: f64) -> Ordering {
        compare_f64(a.into(), b)
    }
    fn mixed_back(a: f64, b: f32) -> Ordering {
        compare_f64(a, b.into())
    }
    table.add(&compare!(
        f32,
        compare_f32,
        ["float4eq", "float4ne", "float4lt", "float4le", "float4gt", "float4ge"]
    ));
    table.add(&compare!(
        f64,
        compare_f64,
        ["float8eq", "float8ne", "float8lt", "float8le", "float8gt", "float8ge"]
    ));
    table.add(&compare!(
        f32,
        f64,
        mixed,
        ["float48eq", "float48ne", "float48lt", "float48le", "float48gt", "float48ge"]
    ));
    table.add(&compare!(
        f64,
        f32,
        mixed_back,
        ["float84eq", "float84ne", "float84lt", "float84le", "float84gt", "float84ge"]
    ));
    table.add(&[
        ("btfloat4cmp", f!(|a: f32, b: f32| compare_f32(a, b) as i32)),
        ("btfloat8cmp", f!(|a: f64, b: f64| compare_f64(a, b) as i32)),
        ("btfloat48cmp", f!(|a: f32, b: f64| mixed(a, b) as i32)),
        ("btfloat84cmp", f!(|a: f64, b: f32| mixed_back(a, b) as i32)),
        ("float4larger", f!(|a: f32, b: f32| if compare_f32(a, b).is_gt() { a } else { b })),
        ("float4smaller", f!(|a: f32, b: f32| if compare_f32(a, b).is_lt() { a } else { b })),
        ("float8larger", f!(|a: f64, b: f64| if compare_f64(a, b).is_gt() { a } else { b })),
        ("float8smaller", f!(|a: f64, b: f64| if compare_f64(a, b).is_lt() { a } else { b })),
        (
            "in_range_float8_float8",
            f!(|v: f64, base: f64, offset: f64, back: bool, less: bool| in_range(
                v, base, offset, back, less
            )?),
        ),
        (
            "in_range_float4_float8",
            f!(|v: f32, base: f32, offset: f64, back: bool, less: bool| in_range(
                v.into(),
                base.into(),
                offset,
                back,
                less
            )?),
        ),
        (
            "width_bucket_float8",
            f!(|v: f64, low: f64, high: f64, n: i32| width_bucket(v, low, high, n)?),
        ),
    ]);
}

fn arithmetic(table: &mut FnTable) {
    macro_rules! two {
        ($a:ty, $b:ty, $op:ident) => {
            f!(|a: $a, b: $b| $op(a.into(), b.into())?)
        };
    }
    table.add(&[
        ("float4pl", f!(|a: f32, b: f32| add_f32(a, b)?)),
        ("float4mi", f!(|a: f32, b: f32| sub_f32(a, b)?)),
        ("float4mul", f!(|a: f32, b: f32| mul_f32(a, b)?)),
        ("float4div", f!(|a: f32, b: f32| div_f32(a, b)?)),
        ("float8pl", f!(|a: f64, b: f64| add(a, b)?)),
        ("float8mi", f!(|a: f64, b: f64| sub(a, b)?)),
        ("float8mul", f!(|a: f64, b: f64| mul(a, b)?)),
        ("float8div", f!(|a: f64, b: f64| div(a, b)?)),
        ("float48pl", two!(f32, f64, add)),
        ("float48mi", two!(f32, f64, sub)),
        ("float48mul", two!(f32, f64, mul)),
        ("float48div", two!(f32, f64, div)),
        ("float84pl", two!(f64, f32, add)),
        ("float84mi", two!(f64, f32, sub)),
        ("float84mul", two!(f64, f32, mul)),
        ("float84div", two!(f64, f32, div)),
        ("float4um", f!(|a: f32| -a)),
        ("float8um", f!(|a: f64| -a)),
        ("float4up", f!(|a: f32| a)),
        ("float8up", f!(|a: f64| a)),
        ("float4abs", f!(|a: f32| a.abs())),
        ("float8abs", f!(|a: f64| a.abs())),
    ]);
}

fn output(call: &teseladb_rel_core::FnCall<'_>, extra: i64) -> Ret {
    let value: f64 = get(call.args, 0)?;
    ok(format_f64(value, extra))
}

fn conversions(table: &mut FnTable) {
    table.add(&[
        ("float4in", soft!(|t: &str| parse_f32(t))),
        ("float8in", soft!(|t: &str| parse_f64(t))),
        ("float4out", |s, c| ok(format_f32(get(c.args, 0)?, extra_digits(s)))),
        ("float8out", |s, c| output(c, extra_digits(s))),
        ("ftod", f!(|a: f32| f64::from(a))),
        ("dtof", soft!(|a: f64| to_f32(a))),
        ("i2tof", f!(|a: i16| f32::from(a))),
        ("i2tod", f!(|a: i16| f64::from(a))),
        ("i4tof", f!(|a: i32| a as f32)),
        ("i4tod", f!(|a: i32| f64::from(a))),
        ("ftoi2", soft!(|a: f32| to_integer(a.into(), 16, "smallint").map(|v| v as i16))),
        ("ftoi4", soft!(|a: f32| to_integer(a.into(), 32, "integer").map(|v| v as i32))),
        ("dtoi2", soft!(|a: f64| to_integer(a, 16, "smallint").map(|v| v as i16))),
        ("dtoi4", soft!(|a: f64| to_integer(a, 32, "integer").map(|v| v as i32))),
    ]);
    table.add(&binary!(f32, f32, "float4recv", "float4send"));
    table.add(&binary!(f64, f64, "float8recv", "float8send"));
}

/// The digits asked for past those a number always has.
pub fn extra_digits(session: &teseladb_rel_core::Session) -> i64 {
    session.guc.int("extra_float_digits", 1)
}

/// Registers the functions of floating point numbers.
pub fn register(table: &mut FnTable) {
    arithmetic(table);
    comparisons(table);
    conversions(table);
    math::register(table);
    agg::register(table);
}
