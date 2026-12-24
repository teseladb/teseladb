//! Translated from utils/adt/numeric.c of the reference (see NOTICE): the functions of `numeric`.

mod agg;
mod arith;
mod math;
mod random;
mod text;
mod var;

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, FnTable, SqlError, SqlResult, states};

pub use text::{make_typmod, parse, typmod_parts};
pub use var::{DEC_DIGITS, DSCALE_MAX, Kind, NBASE, Numeric, WEIGHT_MAX, compare};

pub(crate) use arith::{add_var, div_var, mul_var, sub_var};
pub(crate) use random::random;

use crate::float;
use crate::hash::{hash_bytes, hash_bytes_extended};
use crate::support::{
    Ret, bad_frame_size, bad_parameter, division_by_zero, f, get, get_opt, next_of_set, ok,
    out_of_range, soft,
};
use crate::varchar::integer_modifiers;
use crate::wire::{Message, bad_binary};
use arith::{div_scale, gcd_var, mod_var, sqrt_var};
use var::{NAN, NEGATIVE, NEGATIVE_INFINITY, POSITIVE_INFINITY, overflow};

/// The largest precision of a column.
pub const MAX_PRECISION: i32 = 1000;
/// The smallest scale of a column.
pub const MIN_SCALE: i32 = -1000;
/// The largest scale of a column.
pub const MAX_SCALE: i32 = 1000;

/// The decimals of a computed value: those wanted, not fewer than those of its arguments and not more than a column can
/// have.
fn display_scale(wanted: i32, of_arguments: i32) -> i32 {
    wanted.max(of_arguments).clamp(0, MAX_PRECISION)
}

fn infinity(sign: i32) -> Numeric {
    if sign < 0 { Numeric::NEG_INFINITY } else { Numeric::INFINITY }
}

/// A number of units of the last of some decimals.
pub fn scaled(value: i128, scale: i32) -> Numeric {
    arith::mul_var(&Numeric::from(value), &math::power_of_ten(-scale), scale)
}

/// The sum of two values.
pub fn add(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    match (a.kind, b.kind) {
        (Kind::Finite, Kind::Finite) => add_var(a, b).fit(),
        (Kind::NaN, _) | (_, Kind::NaN) => Ok(Numeric::NAN),
        (Kind::Infinity, Kind::Infinity) if a.negative != b.negative => Ok(Numeric::NAN),
        (Kind::Infinity, _) => Ok(infinity(a.signum())),
        _ => Ok(infinity(b.signum())),
    }
}

/// The difference of two values.
pub fn sub(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    if a.is_special() || b.is_special() {
        return add(a, &b.clone().negated());
    }
    sub_var(a, b).fit()
}

/// The product of two values.
pub fn mul(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    if a.is_nan() || b.is_nan() {
        return Ok(Numeric::NAN);
    }
    if a.is_special() || b.is_special() {
        let sign = a.signum() * b.signum();
        return Ok(if sign == 0 { Numeric::NAN } else { infinity(sign) });
    }
    let mut product = mul_var(a, b, a.dscale + b.dscale);
    if product.dscale > DSCALE_MAX {
        product.round(DSCALE_MAX);
    }
    product.fit()
}

/// What a quotient with a value that is not finite gives.
fn special_quotient(a: &Numeric, b: &Numeric) -> SqlResult<Option<Numeric>> {
    if a.is_nan() || b.is_nan() || (a.is_special() && b.is_special()) {
        return Ok(Some(Numeric::NAN));
    }
    if a.is_special() {
        return match a.signum() * b.signum() {
            0 => Err(division_by_zero()),
            sign => Ok(Some(infinity(sign))),
        };
    }
    Ok(b.is_special().then_some(Numeric::ZERO))
}

/// The quotient of two values.
pub fn div(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    match special_quotient(a, b)? {
        Some(value) => Ok(value),
        None => div_var(a, b, div_scale(a, b), true)?.fit(),
    }
}

/// The integer part of the quotient of two values.
pub fn div_trunc(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    match special_quotient(a, b)? {
        Some(value) => Ok(value),
        None => div_var(a, b, 0, false)?.fit(),
    }
}

/// The remainder of the quotient of two values.
pub fn rem(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    if a.is_nan() || b.is_nan() {
        return Ok(Numeric::NAN);
    }
    if b.is_zero() {
        return Err(division_by_zero());
    }
    if a.is_special() {
        return Ok(Numeric::NAN);
    }
    if b.is_special() {
        return Ok(a.clone());
    }
    mod_var(a, b)?.fit()
}

fn gcd(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    if a.is_special() || b.is_special() {
        return Ok(Numeric::NAN);
    }
    gcd_var(a, b)?.fit()
}

fn lcm(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    if a.is_special() || b.is_special() {
        return Ok(Numeric::NAN);
    }
    let dscale = a.dscale.max(b.dscale);
    if a.is_zero() || b.is_zero() {
        return Ok(Numeric::ZERO.with_dscale(dscale));
    }
    let times = div_var(a, &gcd_var(a, b)?, 0, false)?;
    mul_var(b, &times, b.dscale).abs().with_dscale(dscale).fit()
}

/// The square root of a value.
pub fn sqrt(a: &Numeric) -> SqlResult<Numeric> {
    if a.is_special() && !a.negative {
        return Ok(a.clone());
    }
    // The weight of the root in decimal digits.
    let weight = a.weight * DEC_DIGITS / 2 + 1;
    sqrt_var(a, display_scale(16 - weight, a.dscale))?.fit()
}

/// `e` raised to a value.
pub fn exp(a: &Numeric) -> SqlResult<Numeric> {
    if a.is_special() {
        return Ok(if a.negative { Numeric::ZERO } else { a.clone() });
    }
    let digits = (a.to_f64() * std::f64::consts::LOG10_E).clamp(-2000.0, 2000.0) as i32;
    math::exp_var(a, display_scale(16 - digits, a.dscale))?.fit()
}

/// The natural logarithm of a value.
pub fn ln(a: &Numeric) -> SqlResult<Numeric> {
    if a.is_special() {
        return if a.negative { Err(math::no_logarithm(-1)) } else { Ok(a.clone()) };
    }
    math::ln_var(a, display_scale(16 - math::ln_dweight(a), a.dscale))?.fit()
}

/// The logarithm of a value in a base.
pub fn log(base: &Numeric, a: &Numeric) -> SqlResult<Numeric> {
    if base.is_nan() || a.is_nan() {
        return Ok(Numeric::NAN);
    }
    if base.is_special() || a.is_special() {
        let lowest = base.signum().min(a.signum());
        if lowest <= 0 {
            return Err(math::no_logarithm(lowest));
        }
        return Ok(match (base.is_special(), a.is_special()) {
            (true, true) => Numeric::NAN,
            (true, false) => Numeric::ZERO,
            _ => Numeric::INFINITY,
        });
    }
    math::log_var(base, a)?.fit()
}

/// A value raised to another.
pub fn power(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    let one = Numeric::one();
    let is_one = |v: &Numeric| compare(v, &one).is_eq();
    if a.is_nan() {
        return Ok(if b.is_zero() { one } else { Numeric::NAN });
    }
    if b.is_nan() {
        return Ok(if is_one(a) { one } else { Numeric::NAN });
    }
    let (a_sign, b_sign) = (a.signum(), b.signum());
    if a_sign == 0 && b_sign < 0 {
        return Err(SqlError::new(
            states::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
            "zero raised to a negative power is undefined",
        ));
    }
    if !a.is_special() && !b.is_special() {
        return math::power_var(a, b)?.fit();
    }
    if a_sign < 0 && !b.is_integral() {
        return Err(math::complex_result());
    }
    if is_one(a) || b_sign == 0 {
        return Ok(one);
    }
    if a_sign == 0 {
        return Ok(Numeric::ZERO);
    }
    if b.is_special() {
        // Minus one gives one, as in the standard for floating point numbers.
        return Ok(match compare(&a.clone().abs(), &one) {
            Ordering::Equal => one,
            size if size.is_gt() == (b_sign > 0) => Numeric::INFINITY,
            _ => Numeric::ZERO,
        });
    }
    Ok(match b_sign {
        ..0 => Numeric::ZERO,
        _ => infinity(if a.negative && b.is_odd() { -1 } else { 1 }),
    })
}

fn factorial(n: i64) -> SqlResult<Numeric> {
    if n < 0 {
        return Err(SqlError::new(
            states::NUMERIC_VALUE_OUT_OF_RANGE,
            "factorial of a negative number is undefined",
        ));
    }
    if n > 32177 {
        return Err(overflow());
    }
    (2..=n).fold(Numeric::one(), |all, n| mul_var(&all, &Numeric::from(n), 0)).fit()
}

/// A value rounded to these decimals, which can be negative.
pub fn round(mut a: Numeric, scale: i32) -> SqlResult<Numeric> {
    if a.is_special() {
        return Ok(a);
    }
    a.round(scale.clamp(-(WEIGHT_MAX + 1) * DEC_DIGITS - 1, DSCALE_MAX));
    a.dscale = a.dscale.max(0);
    a.fit()
}

/// A value cut to these decimals, which can be negative.
pub fn trunc(mut a: Numeric, scale: i32) -> SqlResult<Numeric> {
    if a.is_special() {
        return Ok(a);
    }
    a.truncate(scale.clamp(-(WEIGHT_MAX + 1) * DEC_DIGITS, DSCALE_MAX));
    a.dscale = a.dscale.max(0);
    a.fit()
}

/// The integer nearest to a value on the side of this sign.
fn integer(a: Numeric, side: i32) -> SqlResult<Numeric> {
    let mut whole = a.clone();
    if a.is_special() {
        return Ok(a);
    }
    whole.truncate(0);
    if a.signum() == side && !a.is_integral() {
        whole = add_var(&whole, &Numeric::from(i64::from(side)));
    }
    whole.fit()
}

fn no_special(a: &Numeric, to: &str) -> SqlResult<()> {
    match a.kind {
        Kind::Finite => Ok(()),
        Kind::NaN => Err(SqlError::unsupported(format!("cannot convert NaN to {to}"))),
        Kind::Infinity => Err(SqlError::unsupported(format!("cannot convert infinity to {to}"))),
    }
}

impl Numeric {
    /// An integer of a type of the server, rounded.
    pub fn to_integer<T: TryFrom<i128>>(&self, type_name: &str) -> SqlResult<T> {
        no_special(self, type_name)?;
        let value = self.to_i128().and_then(|v| T::try_from(v).ok());
        value.ok_or_else(|| out_of_range(type_name))
    }

    /// A position of the log.
    pub fn to_lsn(&self) -> SqlResult<u64> {
        no_special(self, "pg_lsn")?;
        let value = self.to_i128().and_then(|v| u64::try_from(v).ok());
        value.ok_or_else(|| bad_parameter("pg_lsn out of range"))
    }
}

fn hash_parts(a: &Numeric) -> (i32, Vec<u8>) {
    (a.weight, a.digits.iter().flat_map(|d| d.to_le_bytes()).collect())
}

/// The hash of a value, equal for those equal whatever their decimals.
pub fn hash(a: &Numeric) -> u32 {
    if a.is_special() {
        return 0;
    }
    match hash_parts(a) {
        (_, digits) if digits.is_empty() => u32::MAX,
        (weight, digits) => hash_bytes(&digits) ^ weight as u32,
    }
}

/// The hash of a value with a seed.
pub fn hash_extended(a: &Numeric, seed: u64) -> u64 {
    if a.is_special() {
        return seed;
    }
    match hash_parts(a) {
        (_, digits) if digits.is_empty() => seed.wrapping_sub(1),
        (weight, digits) => hash_bytes_extended(&digits, seed) ^ i64::from(weight) as u64,
    }
}

fn receive(message: &[u8], typmod: i32) -> SqlResult<Numeric> {
    Message::whole(message, |m| {
        let count = m.u16()?;
        let (weight, sign, dscale) = (m.i16()?, m.u16()?, m.u16()?);
        let kind = match sign {
            0 | NEGATIVE => None,
            NAN => Some(Numeric::NAN),
            POSITIVE_INFINITY => Some(Numeric::INFINITY),
            NEGATIVE_INFINITY => Some(Numeric::NEG_INFINITY),
            _ => return Err(bad_binary("invalid sign in external \"numeric\" value")),
        };
        if i32::from(dscale) > DSCALE_MAX {
            return Err(bad_binary("invalid scale in external \"numeric\" value"));
        }
        let mut digits = Vec::new();
        for _ in 0..count {
            let digit = m.i16()?;
            if !(0..NBASE as i16).contains(&digit) {
                return Err(bad_binary("invalid digit in external \"numeric\" value"));
            }
            digits.push(digit);
        }
        if let Some(special) = kind {
            return special.to_typmod(typmod);
        }
        let dscale = i32::from(dscale);
        let mut value = Numeric::finite(sign == NEGATIVE, weight.into(), dscale, digits);
        value.truncate(dscale);
        value.to_typmod(typmod)?.fit()
    })
}

fn send(a: &Numeric) -> Vec<u8> {
    let sign = match (a.kind, a.negative) {
        (Kind::NaN, _) => NAN,
        (Kind::Infinity, false) => POSITIVE_INFINITY,
        (Kind::Infinity, true) => NEGATIVE_INFINITY,
        (Kind::Finite, true) => NEGATIVE,
        (Kind::Finite, false) => 0,
    };
    [a.digits.len() as i16, a.weight as i16, sign as i16, a.dscale as i16]
        .iter()
        .chain(&a.digits)
        .flat_map(|v| v.to_be_bytes())
        .collect()
}

fn width_bucket(value: &Numeric, low: &Numeric, high: &Numeric, count: i32) -> SqlResult<i32> {
    let bad =
        |message| Err(SqlError::new(states::INVALID_ARGUMENT_FOR_WIDTH_BUCKET_FUNCTION, message));
    if count <= 0 {
        return bad("count must be greater than zero");
    }
    if low.is_nan() || high.is_nan() {
        return bad("lower and upper bounds cannot be NaN");
    }
    if low.is_special() || high.is_special() {
        return bad("lower and upper bounds must be finite");
    }
    let order = compare(low, high);
    if order.is_eq() {
        return bad("lower bound cannot equal upper bound");
    }
    if compare(value, low) == order {
        return Ok(0);
    }
    if compare(value, high) != order {
        return count.checked_add(1).ok_or_else(|| out_of_range("integer"));
    }
    let count = Numeric::from(i64::from(count));
    let from_low = sub_var(value, low);
    let scaled = mul_var(&from_low, &count, from_low.dscale);
    let bucket = div_var(&scaled, &sub_var(high, low), 0, false)?;
    add_var(&bucket, &Numeric::one()).to_integer("integer")
}

/// Whether a value is within an offset of the current row's, for the frame of a window.
fn in_range(
    value: &Numeric,
    base: &Numeric,
    offset: &Numeric,
    back: bool,
    less: bool,
) -> SqlResult<bool> {
    if offset.is_nan() || offset.negative {
        return Err(bad_frame_size());
    }
    if value.is_nan() || base.is_nan() {
        return Ok(match (value.is_nan(), base.is_nan()) {
            (true, true) => true,
            (true, false) => !less,
            _ => less,
        });
    }
    let bound = if offset.is_special() {
        // The other infinity plus an infinite offset is taken as any value.
        if base.is_special() && base.negative != back {
            return Ok(true);
        }
        infinity(if back { -1 } else { 1 })
    } else if back {
        sub(base, offset)?
    } else {
        add(base, offset)?
    };
    let order = compare(value, &bound);
    Ok(if less { order.is_le() } else { order.is_ge() })
}

fn series(args: &[Option<Datum>]) -> SqlResult<impl Iterator<Item = Datum> + use<>> {
    let argument = |n, name: &str| {
        let value: Numeric = get(args, n)?;
        match value.kind {
            Kind::Finite => Ok(value),
            Kind::NaN => Err(bad_parameter(format!("{name} cannot be NaN"))),
            Kind::Infinity => Err(bad_parameter(format!("{name} cannot be infinity"))),
        }
    };
    let (start, stop) = (argument(0, "start value")?, argument(1, "stop value")?);
    let step = if args.len() == 3 { argument(2, "step size")? } else { Numeric::one() };
    if step.is_zero() {
        return Err(bad_parameter("step size cannot equal zero"));
    }
    let end = if step.negative { Ordering::Less } else { Ordering::Greater };
    let next = move |at: &Numeric| Some(add_var(at, &step));
    let values = std::iter::successors(Some(start), next);
    Ok(values.take_while(move |v| compare(v, &stop) != end).map(Datum::from))
}

fn typmod_in(modifiers: &Datum) -> SqlResult<i32> {
    match integer_modifiers(modifiers)?[..] {
        [precision, scale] => make_typmod(precision, scale),
        [precision] => make_typmod(precision, 0),
        _ => Err(bad_parameter("invalid NUMERIC type modifier")),
    }
}

/// The typmod argument of an input function, -1 when it is not given.
pub(crate) fn typmod_argument(args: &[Option<Datum>], n: usize) -> SqlResult<i32> {
    Ok(get_opt(args, n)?.unwrap_or(-1))
}

/// A function that gives null for a value that is not finite.
fn of_finite(args: &[Option<Datum>], scale: fn(&Numeric) -> i32) -> Ret {
    let value: Numeric = get(args, 0)?;
    if value.is_special() { Ok(None) } else { ok(scale(&value)) }
}

fn arithmetic(table: &mut FnTable) {
    table.add(&[
        ("numeric_abs", f!(|a: Numeric| a.abs())),
        ("numeric_uminus", f!(|a: Numeric| a.negated())),
        ("numeric_uplus", f!(|a: Numeric| a)),
        (
            "numeric_sign",
            f!(|a: Numeric| if a.is_nan() { a } else { i64::from(a.signum()).into() }),
        ),
        ("numeric_round", f!(|a: Numeric, scale: i32| round(a, scale)?)),
        ("numeric_trunc", f!(|a: Numeric, scale: i32| trunc(a, scale)?)),
        ("numeric_ceil", f!(|a: Numeric| integer(a, 1)?)),
        ("numeric_floor", f!(|a: Numeric| integer(a, -1)?)),
        ("numeric_add", f!(|a: Numeric, b: Numeric| add(&a, &b)?)),
        ("numeric_sub", f!(|a: Numeric, b: Numeric| sub(&a, &b)?)),
        ("numeric_mul", f!(|a: Numeric, b: Numeric| mul(&a, &b)?)),
        ("numeric_div", f!(|a: Numeric, b: Numeric| div(&a, &b)?)),
        ("numeric_div_trunc", f!(|a: Numeric, b: Numeric| div_trunc(&a, &b)?)),
        ("numeric_mod", f!(|a: Numeric, b: Numeric| rem(&a, &b)?)),
        ("numeric_inc", f!(|a: Numeric| add(&a, &Numeric::one())?)),
        ("numeric_gcd", f!(|a: Numeric, b: Numeric| gcd(&a, &b)?)),
        ("numeric_lcm", f!(|a: Numeric, b: Numeric| lcm(&a, &b)?)),
        ("numeric_fac", f!(|n: i64| factorial(n)?)),
        ("numeric_sqrt", f!(|a: Numeric| sqrt(&a)?)),
        ("numeric_exp", f!(|a: Numeric| exp(&a)?)),
        ("numeric_ln", f!(|a: Numeric| ln(&a)?)),
        ("numeric_log", f!(|base: Numeric, a: Numeric| log(&base, &a)?)),
        ("numeric_power", f!(|a: Numeric, b: Numeric| power(&a, &b)?)),
        ("numeric_scale", |_, c| of_finite(c.args, |a| a.dscale)),
        ("numeric_min_scale", |_, c| of_finite(c.args, Numeric::min_scale)),
        (
            "numeric_trim_scale",
            f!(|a: Numeric| {
                let scale = if a.is_special() { 0 } else { a.min_scale() };
                a.with_dscale(scale)
            }),
        ),
        (
            "width_bucket_numeric",
            f!(|v: Numeric, low: Numeric, high: Numeric, n: i32| {
                width_bucket(&v, &low, &high, n)?
            }),
        ),
        ("generate_series_numeric", |_, c| {
            let args = c.args;
            next_of_set(c, || series(args))
        }),
        ("generate_series_step_numeric", |_, c| {
            let args = c.args;
            next_of_set(c, || series(args))
        }),
    ]);
}

fn comparisons(table: &mut FnTable) {
    /// The order of two values.
    fn two(a: &Numeric, b: &Numeric) -> Ordering {
        compare(a, b)
    }
    table.add(&[
        ("numeric_eq", f!(|a: Numeric, b: Numeric| two(&a, &b).is_eq())),
        ("numeric_ne", f!(|a: Numeric, b: Numeric| two(&a, &b).is_ne())),
        ("numeric_lt", f!(|a: Numeric, b: Numeric| two(&a, &b).is_lt())),
        ("numeric_le", f!(|a: Numeric, b: Numeric| two(&a, &b).is_le())),
        ("numeric_gt", f!(|a: Numeric, b: Numeric| two(&a, &b).is_gt())),
        ("numeric_ge", f!(|a: Numeric, b: Numeric| two(&a, &b).is_ge())),
        ("numeric_cmp", f!(|a: Numeric, b: Numeric| two(&a, &b) as i32)),
        ("numeric_smaller", f!(|a: Numeric, b: Numeric| if two(&a, &b).is_lt() { a } else { b })),
        ("numeric_larger", f!(|a: Numeric, b: Numeric| if two(&a, &b).is_gt() { a } else { b })),
        ("hash_numeric", f!(|a: Numeric| hash(&a) as i32)),
        ("hash_numeric_extended", f!(|a: Numeric, seed: u64| hash_extended(&a, seed) as i64)),
        (
            "in_range_numeric_numeric",
            f!(|v: Numeric, base: Numeric, offset: Numeric, back: bool, less: bool| {
                in_range(&v, &base, &offset, back, less)?
            }),
        ),
    ]);
}

fn conversions(table: &mut FnTable) {
    table.add(&[
        ("numeric_in", |_, c| {
            let value = parse(get(c.args, 0)?, typmod_argument(c.args, 2)?);
            crate::support::give(c, value)
        }),
        ("numeric_out", f!(|a: Numeric| a.to_text())),
        ("numeric_recv", |_, c| ok(receive(get(c.args, 0)?, typmod_argument(c.args, 2)?)?)),
        ("numeric_send", f!(|a: Numeric| send(&a))),
        ("numerictypmodin", f!(|t: &Datum| typmod_in(t)?)),
        (
            "numerictypmodout",
            f!(|t: i32| typmod_parts(t).map_or(String::new(), |(p, s)| format!("({p},{s})"))),
        ),
        ("numeric", soft!(|a: Numeric, typmod: i32| a.to_typmod(typmod).and_then(Numeric::fit))),
        ("int2_numeric", f!(|v: i16| Numeric::from(i64::from(v)))),
        ("int4_numeric", f!(|v: i32| Numeric::from(i64::from(v)))),
        ("int8_numeric", f!(|v: i64| Numeric::from(v))),
        ("float4_numeric", soft!(|v: f32| Numeric::from_f64(v.into(), 6))),
        ("float8_numeric", soft!(|v: f64| Numeric::from_f64(v, 15))),
        ("numeric_int2", soft!(|a: Numeric| a.to_integer::<i16>("smallint"))),
        ("numeric_int4", soft!(|a: Numeric| a.to_integer::<i32>("integer"))),
        ("numeric_int8", soft!(|a: Numeric| a.to_integer::<i64>("bigint"))),
        ("numeric_float4", soft!(|a: Numeric| float::parse_f32(&a.to_text()))),
        ("numeric_float8", soft!(|a: Numeric| float::parse_f64(&a.to_text()))),
        ("numeric_pg_lsn", f!(|a: Numeric| a.to_lsn()? as i64)),
    ]);
}

/// Registers the functions of `numeric`.
pub fn register(table: &mut FnTable) {
    arithmetic(table);
    comparisons(table);
    conversions(table);
    agg::register(table);
}

#[cfg(test)]
mod tests;
