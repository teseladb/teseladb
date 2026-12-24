//! Translated from utils/adt/float.c of the reference (see NOTICE): roundings, powers, logarithms and trigonometry.

use std::f64::consts::PI;

use teseladb_rel_core::{FnTable, SqlError, SqlResult, states};

use super::{div, mul, overflow, special, underflow};
use crate::support::{f, ok};

const RADIANS_PER_DEGREE: f64 = 0.017_453_292_519_943_295;

#[cold]
fn out_of_domain() -> SqlError {
    SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "input is out of range")
}

#[cold]
fn bad_power(message: &str) -> SqlError {
    SqlError::new(states::INVALID_ARGUMENT_FOR_POWER_FUNCTION, message)
}

/// The result of a function that is infinite or zero only when its argument says so.
fn checked(result: f64, may_be_infinite: bool, may_be_zero: bool) -> SqlResult<f64> {
    if result.is_infinite() && !may_be_infinite {
        return Err(overflow());
    }
    if result == 0.0 && !may_be_zero {
        return Err(underflow());
    }
    Ok(result)
}

/// The square root.
pub(super) fn sqrt(x: f64) -> SqlResult<f64> {
    if x < 0.0 {
        return Err(bad_power("cannot take square root of a negative number"));
    }
    checked(x.sqrt(), x.is_infinite(), x == 0.0)
}

fn power(x: f64, y: f64) -> SqlResult<f64> {
    if x.is_nan() || y.is_nan() {
        return Ok(if x == 1.0 || y == 0.0 { 1.0 } else { f64::NAN });
    }
    if x == 0.0 && y < 0.0 {
        return Err(bad_power("zero raised to a negative power is undefined"));
    }
    if x < 0.0 && y.floor() != y {
        return Err(bad_power(
            "a negative number raised to a non-integer power yields a complex result",
        ));
    }
    let result = x.powf(y);
    if x.is_infinite() || y.is_infinite() {
        return Ok(result);
    }
    checked(result, false, x == 0.0)
}

fn exp(x: f64) -> SqlResult<f64> {
    checked(x.exp(), x.is_infinite(), x.is_infinite())
}

fn logarithm(x: f64, of: fn(f64) -> f64) -> SqlResult<f64> {
    let bad = |what| Err(SqlError::new(states::INVALID_ARGUMENT_FOR_LOG, what));
    if x == 0.0 {
        return bad("cannot take logarithm of zero");
    }
    if x < 0.0 {
        return bad("cannot take logarithm of a negative number");
    }
    checked(of(x), x.is_infinite(), x == 1.0)
}

fn gamma(x: f64) -> SqlResult<f64> {
    if x.is_nan() || x == f64::INFINITY {
        return Ok(x);
    }
    let result = special::gamma(x);
    if x == f64::NEG_INFINITY || result.is_nan() {
        return Err(overflow());
    }
    checked(result, false, false)
}

/// A function that is not defined for the infinities.
fn finite(x: f64, of: fn(f64) -> f64) -> SqlResult<f64> {
    if x.is_infinite() {
        return Err(out_of_domain());
    }
    Ok(of(x))
}

/// A function defined between minus one and one.
fn unit(x: f64, of: fn(f64) -> f64) -> SqlResult<f64> {
    if !(-1.0..=1.0).contains(&x) && !x.is_nan() {
        return Err(out_of_domain());
    }
    Ok(of(x))
}

/// The constants the functions in degrees are divided by so that they are exact where they should be. They are computed
/// when they run, as the compiler could round them in another way.
fn sin_30() -> f64 {
    (std::hint::black_box(30.0) * RADIANS_PER_DEGREE).sin()
}

fn one_minus_cos_60() -> f64 {
    1.0 - (std::hint::black_box(60.0) * RADIANS_PER_DEGREE).cos()
}

fn half() -> f64 {
    std::hint::black_box(0.5)
}

fn acosd_q1(x: f64) -> f64 {
    if x <= 0.5 {
        90.0 - (x.asin() / half().asin()) * 30.0
    } else {
        (x.acos() / half().acos()) * 60.0
    }
}

fn asind_q1(x: f64) -> f64 {
    if x <= 0.5 {
        (x.asin() / half().asin()) * 30.0
    } else {
        90.0 - (x.acos() / half().acos()) * 60.0
    }
}

fn acosd(x: f64) -> f64 {
    if x >= 0.0 { acosd_q1(x) } else { 90.0 + asind_q1(-x) }
}

fn asind(x: f64) -> f64 {
    if x >= 0.0 { asind_q1(x) } else { -asind_q1(-x) }
}

fn atand(radians: f64) -> f64 {
    (radians / std::hint::black_box(1.0f64).atan()) * 45.0
}

fn sind_0_to_30(x: f64) -> f64 {
    ((x * RADIANS_PER_DEGREE).sin() / sin_30()) / 2.0
}

fn cosd_0_to_60(x: f64) -> f64 {
    1.0 - ((1.0 - (x * RADIANS_PER_DEGREE).cos()) / one_minus_cos_60()) / 2.0
}

fn sind_q1(x: f64) -> f64 {
    if x <= 30.0 { sind_0_to_30(x) } else { cosd_0_to_60(90.0 - x) }
}

fn cosd_q1(x: f64) -> f64 {
    if x <= 60.0 { cosd_0_to_60(x) } else { sind_0_to_30(90.0 - x) }
}

/// An angle in the first quadrant and whether the sine and the cosine of the original one are below zero.
fn quadrant(x: f64) -> (f64, bool, bool) {
    let turned = x % 360.0;
    let (mut angle, mut sine, mut cosine) = (turned.abs(), turned < 0.0, false);
    if angle > 180.0 {
        (angle, sine) = (360.0 - angle, !sine);
    }
    if angle > 90.0 {
        (angle, cosine) = (180.0 - angle, true);
    }
    (angle, sine, cosine)
}

fn signed(value: f64, negative: bool) -> f64 {
    if negative { -value } else { value }
}

fn sind(x: f64) -> f64 {
    let (angle, sine, _) = quadrant(x);
    signed(sind_q1(angle), sine)
}

fn cosd(x: f64) -> f64 {
    let (angle, _, cosine) = quadrant(x);
    signed(cosd_q1(angle), cosine)
}

/// The tangent, or the cotangent, of an angle in degrees.
fn slope(x: f64, of: fn(f64) -> f64) -> f64 {
    let (angle, sine, cosine) = quadrant(x);
    let result = signed(of(angle) / of(45.0), sine != cosine);
    // Never minus zero, which some platforms write.
    if result == 0.0 { 0.0 } else { result }
}

fn tand(x: f64) -> f64 {
    slope(x, |a| sind_q1(a) / cosd_q1(a))
}

fn cotd(x: f64) -> f64 {
    slope(x, |a| cosd_q1(a) / sind_q1(a))
}

fn sign(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    }
}

fn acosh(x: f64) -> SqlResult<f64> {
    if x < 1.0 { Err(out_of_domain()) } else { Ok(x.acosh()) }
}

/// Registers the functions.
pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("dround", f!(|x: f64| x.round_ties_even())),
        ("dceil", f!(|x: f64| x.ceil())),
        ("dfloor", f!(|x: f64| x.floor())),
        ("dtrunc", f!(|x: f64| x.trunc())),
        ("dsign", f!(|x: f64| sign(x))),
        ("dsqrt", f!(|x: f64| sqrt(x)?)),
        ("dcbrt", f!(|x: f64| checked(x.cbrt(), x.is_infinite(), x == 0.0)?)),
        ("dpow", f!(|x: f64, y: f64| power(x, y)?)),
        ("dexp", f!(|x: f64| exp(x)?)),
        ("dlog1", f!(|x: f64| logarithm(x, f64::ln)?)),
        ("dlog10", f!(|x: f64| logarithm(x, f64::log10)?)),
        ("dacos", f!(|x: f64| unit(x, f64::acos)?)),
        ("dasin", f!(|x: f64| unit(x, f64::asin)?)),
        ("datan", f!(|x: f64| x.atan())),
        ("datan2", f!(|y: f64, x: f64| y.atan2(x))),
        ("dcos", f!(|x: f64| finite(x, f64::cos)?)),
        ("dsin", f!(|x: f64| finite(x, f64::sin)?)),
        ("dtan", f!(|x: f64| finite(x, f64::tan)?)),
        ("dcot", f!(|x: f64| finite(x, |x| 1.0 / x.tan())?)),
        ("dacosd", f!(|x: f64| unit(x, acosd)?)),
        ("dasind", f!(|x: f64| unit(x, asind)?)),
        ("datand", f!(|x: f64| atand(x.atan()))),
        ("datan2d", f!(|y: f64, x: f64| atand(y.atan2(x)))),
        ("dcosd", f!(|x: f64| finite(x, cosd)?)),
        ("dsind", f!(|x: f64| finite(x, sind)?)),
        ("dtand", f!(|x: f64| finite(x, tand)?)),
        ("dcotd", f!(|x: f64| finite(x, cotd)?)),
        ("degrees", f!(|x: f64| div(x, RADIANS_PER_DEGREE)?)),
        ("radians", f!(|x: f64| mul(x, RADIANS_PER_DEGREE)?)),
        ("dpi", |_, _| ok(PI)),
        ("dsinh", f!(|x: f64| x.sinh())),
        ("dcosh", f!(|x: f64| x.cosh())),
        ("dtanh", f!(|x: f64| x.tanh())),
        ("dasinh", f!(|x: f64| x.asinh())),
        ("dacosh", f!(|x: f64| acosh(x)?)),
        ("datanh", f!(|x: f64| unit(x, f64::atanh)?)),
        ("derf", f!(|x: f64| special::erf(x))),
        ("derfc", f!(|x: f64| special::erfc(x))),
        ("dgamma", f!(|x: f64| gamma(x)?)),
        ("dlgamma", f!(|x: f64| checked(special::ln_gamma(x), x.is_infinite(), true)?)),
    ]);
}
