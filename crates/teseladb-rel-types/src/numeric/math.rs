//! Translated from utils/adt/numeric.c of the reference (see NOTICE): exponentials, logarithms and powers, with as many
//! digits as the reference computes.

use std::f64::consts::{LN_10, LOG10_2, LOG10_E};

use teseladb_rel_core::{SqlError, SqlResult, states};

use super::arith::{add_var, div_int, div_var, mul_var, sqrt_var, sub_var};
use super::var::{DEC_DIGITS, NBASE, Numeric, WEIGHT_MAX, compare, overflow};
use super::{MAX_PRECISION, display_scale};
use crate::support::division_by_zero;

const MAX_RESULT_SCALE: f64 = 2000.0;

/// 0.9 and 1.1, between which the series of a logarithm is summed.
fn near_one() -> (Numeric, Numeric) {
    (Numeric::finite(false, -1, 1, vec![9000]), Numeric::finite(false, 0, 1, vec![1, 1000]))
}

/// `e` raised to a number.
pub(crate) fn exp_var(arg: &Numeric, rscale: i32) -> SqlResult<Numeric> {
    let mut x = arg.clone();
    let mut val = x.to_f64();
    if val.abs() >= MAX_RESULT_SCALE * 3.0 {
        if val > 0.0 {
            return Err(overflow());
        }
        return Ok(Numeric::ZERO.with_dscale(rscale));
    }
    let dweight = (val * LOG10_E) as i32;
    let mut halvings = 0;
    while val.abs() > 0.01 {
        halvings += 1;
        val /= 2.0;
    }
    if halvings > 0 {
        x = div_int(&x, 1 << halvings, x.dscale + halvings)?;
    }
    let digits = (1 + dweight + rscale + (f64::from(halvings) * LOG10_2) as i32).max(0) + 8;
    let scale = digits - 1;
    let mut result = add_var(&Numeric::one(), &x);
    let mut term = div_int(&mul_var(&x, &x, scale), 2, scale)?;
    let mut n = 2;
    while !term.digits.is_empty() {
        result = add_var(&result, &term);
        n += 1;
        term = div_int(&mul_var(&term, &x, scale), n, scale)?;
    }
    for _ in 0..halvings {
        let scale = (digits - result.weight * 2 * DEC_DIGITS).max(0);
        result = mul_var(&result, &result, scale);
    }
    result.round(rscale);
    Ok(result)
}

/// About how many decimal digits the logarithm of a number has before its point.
pub(crate) fn ln_dweight(value: &Numeric) -> i32 {
    if value.negative || value.digits.is_empty() {
        return 0;
    }
    let (low, high) = near_one();
    if compare(value, &low).is_ge() && compare(value, &high).is_le() {
        let x = sub_var(value, &Numeric::one());
        if x.digits.is_empty() {
            return 0;
        }
        return x.weight * DEC_DIGITS + f64::from(x.digit(0)).log10() as i32;
    }
    let (mut digits, mut dweight) = (value.digit(0), value.weight * DEC_DIGITS);
    if value.digits.len() > 1 {
        digits = digits * NBASE + value.digit(1);
        dweight -= DEC_DIGITS;
    }
    let ln = f64::from(digits).ln() + f64::from(dweight) * LN_10;
    ln.abs().log10() as i32
}

/// The error of the logarithm of zero or of a number below it.
#[cold]
pub(crate) fn no_logarithm(sign: i32) -> SqlError {
    let what = if sign == 0 { "zero" } else { "a negative number" };
    let message = format!("cannot take logarithm of {what}");
    SqlError::new(states::INVALID_ARGUMENT_FOR_LOG, message)
}

/// The natural logarithm of a number.
pub(crate) fn ln_var(arg: &Numeric, rscale: i32) -> SqlResult<Numeric> {
    if arg.signum() <= 0 {
        return Err(no_logarithm(arg.signum()));
    }
    let (low, high) = near_one();
    let two = Numeric::from(2i64);
    let (mut x, mut factor, mut roots) = (arg.clone(), two.clone(), 0);
    while compare(&x, &low).is_le() || compare(&x, &high).is_ge() {
        x = sqrt_var(&x, rscale - x.weight * DEC_DIGITS / 2 + 8)?;
        factor = mul_var(&factor, &two, 0);
        roots += 1;
    }
    let scale = rscale + (f64::from(roots + 1) * LOG10_2) as i32 + 8;
    let one = Numeric::one();
    let mut result = div_var(&sub_var(&x, &one), &add_var(&x, &one), scale, true)?;
    let mut power = result.clone();
    let square = mul_var(&result, &result, scale);
    let mut n = 1;
    loop {
        n += 2;
        power = mul_var(&power, &square, scale);
        let term = div_int(&power, n, scale)?;
        if term.digits.is_empty() {
            break;
        }
        result = add_var(&result, &term);
        if term.weight < result.weight - scale * 2 / DEC_DIGITS {
            break;
        }
    }
    Ok(mul_var(&result, &factor, rscale))
}

/// The logarithm of a number in a base.
pub(crate) fn log_var(base: &Numeric, num: &Numeric) -> SqlResult<Numeric> {
    let (base_weight, num_weight) = (ln_dweight(base), ln_dweight(num));
    let weight = num_weight - base_weight;
    let rscale = display_scale(16 - weight, base.dscale.max(num.dscale));
    let ln_base = ln_var(base, (rscale + weight - base_weight + 8).max(0))?;
    let ln_num = ln_var(num, (rscale + weight - num_weight + 8).max(0))?;
    div_var(&ln_num, &ln_base, rscale, true)
}

/// The error of a root of a number below zero.
#[cold]
pub(crate) fn complex_result() -> SqlError {
    SqlError::new(
        states::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
        "a negative number raised to a non-integer power yields a complex result",
    )
}

/// A number raised to another.
pub(crate) fn power_var(base: &Numeric, exp: &Numeric) -> SqlResult<Numeric> {
    if exp.is_integral()
        && let Some(n) = exp.to_i128().and_then(|n| i32::try_from(n).ok())
    {
        return power_int(base, n, exp.dscale);
    }
    if base.digits.is_empty() {
        return Ok(Numeric::ZERO.with_dscale(16));
    }
    if base.negative && !exp.is_integral() {
        return Err(complex_result());
    }
    let negative = base.negative && exp.is_odd();
    let base = base.clone().abs();
    let dweight = ln_dweight(&base);
    let scale = (8 - dweight).max(0);
    let estimate = mul_var(&ln_var(&base, scale)?, exp, scale).to_f64();
    if estimate.abs() > MAX_RESULT_SCALE * 3.01 {
        if estimate > 0.0 {
            return Err(overflow());
        }
        return Ok(Numeric::ZERO.with_dscale(MAX_PRECISION));
    }
    let digits = (estimate * LOG10_E) as i32;
    let rscale = display_scale(16 - digits, base.dscale.max(exp.dscale));
    let scale = ((rscale + digits).max(0) - dweight + 8).max(0);
    let mut result = exp_var(&mul_var(&ln_var(&base, scale)?, exp, scale), rscale)?;
    result.negative = negative && !result.digits.is_empty();
    Ok(result)
}

/// The decimal logarithm of a number raised to an integer, about.
fn power_estimate(base: &Numeric, exp: i32) -> f64 {
    if base.digits.is_empty() {
        return 0.0;
    }
    let mut f = f64::from(base.digit(0));
    let mut p = base.weight * DEC_DIGITS;
    for at in 1..base.len().min(16 / DEC_DIGITS) {
        f = f * f64::from(NBASE) + f64::from(base.digit(at));
        p -= DEC_DIGITS;
    }
    f64::from(exp) * (f.log10() + f64::from(p))
}

/// A number raised to an integer.
fn power_int(base: &Numeric, exp: i32, exp_dscale: i32) -> SqlResult<Numeric> {
    let f = power_estimate(base, exp);
    if f > f64::from((WEIGHT_MAX + 1) * DEC_DIGITS) {
        return Err(overflow());
    }
    if f + 1.0 < -f64::from(MAX_PRECISION) {
        return Ok(Numeric::ZERO.with_dscale(MAX_PRECISION));
    }
    let rscale = display_scale(16 - f as i32, base.dscale.max(exp_dscale));
    match exp {
        0 => return Ok(Numeric::one().with_dscale(rscale)),
        1 => {
            let mut result = base.clone();
            result.round(rscale);
            return Ok(result);
        }
        -1 => return div_var(&Numeric::one(), base, rscale, true),
        2 => return Ok(mul_var(base, base, rscale)),
        _ => {}
    }
    if base.digits.is_empty() {
        if exp < 0 {
            return Err(division_by_zero());
        }
        return Ok(Numeric::ZERO.with_dscale(rscale));
    }
    let digits = 1 + rscale + f as i32 + f64::from(exp).abs().ln() as i32 + 8;
    let mut mask = exp.unsigned_abs();
    let mut square = base.clone();
    let mut result = if mask & 1 == 1 { base.clone() } else { Numeric::one() };
    mask >>= 1;
    while mask > 0 {
        let scale = (digits - 2 * square.weight * DEC_DIGITS).min(2 * square.dscale).max(0);
        square = mul_var(&square, &square, scale);
        if mask & 1 == 1 {
            let scale = digits - (square.weight + result.weight) * DEC_DIGITS;
            let scale = scale.min(square.dscale + result.dscale).max(0);
            result = mul_var(&square, &result, scale);
        }
        if square.weight > WEIGHT_MAX || result.weight > WEIGHT_MAX {
            if exp > 0 {
                return Err(overflow());
            }
            return Ok(Numeric::ZERO.with_dscale(rscale));
        }
        mask >>= 1;
    }
    if exp < 0 {
        return div_var(&Numeric::one(), &result, rscale, true);
    }
    result.round(rscale);
    Ok(result)
}

/// Ten raised to an integer.
pub(crate) fn power_of_ten(exp: i32) -> Numeric {
    let digit = 10i16.pow(exp.rem_euclid(DEC_DIGITS) as u32);
    Numeric::finite(false, exp.div_euclid(DEC_DIGITS), (-exp).max(0), vec![digit])
}
