//! Translated from utils/adt/numeric.c of the reference (see NOTICE): sums, products, quotients and roots of numbers. The
//! functions take finite values.

use std::cmp::Ordering;

use teseladb_rel_core::{SqlError, SqlResult, states};

use super::display_scale;
use super::var::{DEC_DIGITS, NBASE, Numeric, compare_abs};
use crate::support::division_by_zero;

/// Two digits in one.
const PAIR: u64 = 100_000_000;
/// Digits a product keeps past those asked for.
const MUL_GUARD_DIGITS: i32 = 2;

fn add_abs(a: &Numeric, b: &Numeric, negative: bool) -> Numeric {
    let weight = a.weight.max(b.weight) + 1;
    let last = (a.weight - a.len()).min(b.weight - b.len()) + 1;
    let mut digits = vec![0i16; (weight - last + 1) as usize];
    let mut carry = 0;
    for (at, out) in digits.iter_mut().enumerate().rev() {
        let of = weight - at as i32;
        let sum = a.digit(a.weight - of) + b.digit(b.weight - of) + carry;
        carry = i32::from(sum >= NBASE);
        *out = (sum - carry * NBASE) as i16;
    }
    Numeric::finite(negative, weight, a.dscale.max(b.dscale), digits)
}

/// The difference of two numbers without their signs, the first one not smaller.
fn sub_abs(a: &Numeric, b: &Numeric, negative: bool) -> Numeric {
    let last = (a.weight - a.len()).min(b.weight - b.len()) + 1;
    let mut digits = vec![0i16; (a.weight - last + 1) as usize];
    let mut borrow = 0;
    for (at, out) in digits.iter_mut().enumerate().rev() {
        let of = a.weight - at as i32;
        let rest = a.digit(at as i32) - b.digit(b.weight - of) - borrow;
        borrow = i32::from(rest < 0);
        *out = (rest + borrow * NBASE) as i16;
    }
    Numeric::finite(negative, a.weight, a.dscale.max(b.dscale), digits)
}

fn sum(a: &Numeric, b: &Numeric, b_negative: bool) -> Numeric {
    let dscale = a.dscale.max(b.dscale);
    if b.digits.is_empty() {
        return a.clone().with_dscale(dscale);
    }
    if a.digits.is_empty() {
        return Numeric { negative: b_negative, dscale, ..b.clone() };
    }
    if a.negative == b_negative {
        return add_abs(a, b, b_negative);
    }
    match compare_abs(a, b) {
        Ordering::Equal => Numeric::ZERO.with_dscale(dscale),
        Ordering::Greater => sub_abs(a, b, a.negative),
        Ordering::Less => sub_abs(b, a, b_negative),
    }
}

/// The sum of two numbers.
pub(crate) fn add_var(a: &Numeric, b: &Numeric) -> Numeric {
    sum(a, b, b.negative)
}

/// The difference of two numbers.
pub(crate) fn sub_var(a: &Numeric, b: &Numeric) -> Numeric {
    sum(a, b, !b.negative)
}

/// The digits two by two, a zero after the last one if they are odd.
fn pairs(digits: &[i16]) -> Vec<u64> {
    let pair = |d: &[i16]| d[0] as u64 * NBASE as u64 + d.get(1).map_or(0, |d| *d as u64);
    digits.chunks(2).map(pair).collect()
}

/// The digits of numbers of two digits.
fn unpair(pairs: &[u64]) -> Vec<i16> {
    let split = |p: &u64| [(p / NBASE as u64) as i16, (p % NBASE as u64) as i16];
    pairs.iter().flat_map(split).collect()
}

fn carry_all(out: &mut [u64]) {
    let mut carry = 0;
    for value in out.iter_mut().rev() {
        let sum = *value + carry;
        (carry, *value) = (sum / PAIR, sum % PAIR);
    }
}

/// The product of two numbers rounded to `rscale` decimals. When they are fewer than those of the exact product, the
/// digits past them and past two guard digits are not computed.
pub(crate) fn mul_var(a: &Numeric, b: &Numeric, rscale: i32) -> Numeric {
    let (a, b) = if a.len() > b.len() { (b, a) } else { (a, b) };
    let zero = Numeric::ZERO.with_dscale(rscale);
    if a.digits.is_empty() {
        return zero;
    }
    let exact = a.len() <= 6 && rscale == a.dscale + b.dscale;
    let (mut a_pairs, mut b_pairs) = (pairs(&a.digits), pairs(&b.digits));
    let digits = a.len() + b.len();
    let mut out_pairs = digits / 2 + 1;
    let offset = out_pairs - a_pairs.len() as i32 - b_pairs.len() as i32 + 1;
    let weight = a.weight + b.weight + 1 + 2 * out_pairs - digits - (a.len() & 1) - (b.len() & 1);
    if !exact {
        let wanted = weight + 1 + (rscale + DEC_DIGITS - 1) / DEC_DIGITS + MUL_GUARD_DIGITS;
        out_pairs = out_pairs.min(wanted / 2 + 1);
    }
    if out_pairs <= offset {
        return zero;
    }
    let (out_pairs, offset) = (out_pairs as usize, offset as usize);
    a_pairs.truncate(out_pairs - offset);
    b_pairs.truncate(out_pairs - offset);
    let mut out = vec![0u64; out_pairs];
    let mut largest = 0u64;
    for (i, x) in a_pairs.iter().enumerate().rev().filter(|(_, x)| **x != 0) {
        largest += x;
        if largest > (u64::MAX - u64::MAX / PAIR) / (PAIR - 1) {
            carry_all(&mut out);
            largest = 1 + x;
        }
        for (value, y) in out[i + offset..].iter_mut().zip(&b_pairs) {
            *value += x * y;
        }
    }
    carry_all(&mut out);
    let mut result = Numeric::finite(a.negative != b.negative, weight, rscale, unpair(&out));
    if !exact {
        result.round(rscale);
    }
    result
}

/// An integer of `count` digits as numbers of two, aligned at its end.
fn limbs(value: &Numeric, count: i32) -> Vec<u64> {
    let odd = count % 2;
    let mut out = vec![0u64; ((count + odd) / 2) as usize];
    for at in 0..count {
        let limb = &mut out[((at + odd) / 2) as usize];
        *limb = *limb * NBASE as u64 + value.digit(at) as u64;
    }
    out
}

fn scale_limbs(all: &mut [u64], by: u64) {
    let mut carry = 0;
    for limb in all.iter_mut().rev() {
        let value = *limb * by + carry;
        (*limb, carry) = (value % PAIR, value / PAIR);
    }
}

/// Takes `q` times the divisor from the head of the dividend, once less if it does not fit, and gives the times taken.
fn take_times(u: &mut [u64], v: &[u64], mut q: u64) -> u64 {
    let mut borrow = 0;
    for (limb, v) in u[1..].iter_mut().zip(v).rev() {
        let take = q * v + borrow;
        let (high, low) = (take / PAIR, take % PAIR);
        borrow = high + u64::from(*limb < low);
        *limb = if *limb < low { *limb + PAIR - low } else { *limb - low };
    }
    if u[0] < borrow {
        q -= 1;
        let mut carry = 0;
        for (limb, v) in u[1..].iter_mut().zip(v).rev() {
            let sum = *limb + v + carry;
            (*limb, carry) = (sum % PAIR, sum / PAIR);
        }
    }
    u[0] = 0;
    q
}

/// The quotient of two integers, the first number of the divisor not zero (Knuth, algorithm D).
fn div_limbs(mut u: Vec<u64>, mut v: Vec<u64>) -> Vec<u64> {
    if let [divisor] = v[..] {
        let mut rest = 0;
        for limb in &mut u {
            let value = rest * PAIR + *limb;
            (*limb, rest) = (value / divisor, value % divisor);
        }
        return u;
    }
    let factor = PAIR / (v[0] + 1);
    u.insert(0, 0);
    scale_limbs(&mut u, factor);
    scale_limbs(&mut v, factor);
    let n = v.len();
    let mut quotient = vec![0; u.len().saturating_sub(n)];
    for (j, out) in quotient.iter_mut().enumerate() {
        let top = u[j] * PAIR + u[j + 1];
        let (mut q, mut r) = (top / v[0], top % v[0]);
        while r < PAIR && (q >= PAIR || q * v[1] > r * PAIR + u[j + 2]) {
            (q, r) = (q - 1, r + v[0]);
        }
        *out = take_times(&mut u[j..=j + n], &v, q);
    }
    quotient
}

/// The quotient of two numbers with `rscale` decimals, rounded or cut.
pub(crate) fn div_var(a: &Numeric, b: &Numeric, rscale: i32, round: bool) -> SqlResult<Numeric> {
    if b.digits.is_empty() {
        return Err(division_by_zero());
    }
    if a.digits.is_empty() {
        return Ok(Numeric::ZERO.with_dscale(rscale));
    }
    let weight = a.weight - b.weight;
    let digits = (weight + 1 + (rscale + DEC_DIGITS - 1) / DEC_DIGITS).max(1) + i32::from(round);
    let quotient = unpair(&div_limbs(limbs(a, digits - 1 + b.len()), limbs(b, b.len())));
    // The last digit of the quotient is the one asked for with the lowest weight.
    let first = weight - digits + quotient.len() as i32;
    let mut result = Numeric::finite(a.negative != b.negative, first, rscale, quotient);
    if round {
        result.round(rscale);
    } else {
        result.truncate(rscale);
    }
    Ok(result)
}

/// The quotient of a number and an integer, rounded.
pub(crate) fn div_int(a: &Numeric, by: i64, rscale: i32) -> SqlResult<Numeric> {
    div_var(a, &Numeric::from(by), rscale, true)
}

/// The decimals the reference gives a quotient: at least sixteen significant digits.
pub(crate) fn div_scale(a: &Numeric, b: &Numeric) -> i32 {
    let weight = a.weight - b.weight - i32::from(a.digit(0) <= b.digit(0));
    display_scale(16 - weight * DEC_DIGITS, a.dscale.max(b.dscale))
}

/// The remainder of the division of two numbers.
pub(crate) fn mod_var(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    let quotient = div_var(a, b, 0, false)?;
    Ok(sub_var(a, &mul_var(b, &quotient, b.dscale)))
}

/// The greatest common divisor of two numbers.
pub(crate) fn gcd_var(a: &Numeric, b: &Numeric) -> SqlResult<Numeric> {
    let dscale = a.dscale.max(b.dscale);
    let (a, b) = if compare_abs(a, b).is_lt() { (b, a) } else { (a, b) };
    let (mut a, mut b) = (a.clone(), b.clone());
    while !b.digits.is_empty() {
        let rest = mod_var(&a, &b)?;
        (a, b) = (b, rest);
    }
    Ok(a.abs().with_dscale(dscale))
}

/// The square root of a number with `rscale` decimals.
pub(crate) fn sqrt_var(a: &Numeric, rscale: i32) -> SqlResult<Numeric> {
    if a.negative {
        return Err(SqlError::new(
            states::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
            "cannot take square root of a negative number",
        ));
    }
    let weight = a.weight.div_euclid(2);
    let decimals =
        if rscale >= -1 { (rscale + DEC_DIGITS) / DEC_DIGITS } else { (rscale + 1) / DEC_DIGITS };
    let digits = (weight + 1 + decimals).max(1);
    let taken = (a.weight + 1 + (digits - weight - 1) * 2).max(1);
    let square = (0..taken).map(|at| a.digit(at) as i16).collect();
    let mut root = integer_sqrt(&Numeric::finite(false, taken - 1, 0, square))?;
    if root.digits.is_empty() {
        return Ok(Numeric::ZERO.with_dscale(rscale));
    }
    root.weight += weight - (digits - 1);
    root.round(rscale);
    Ok(root)
}

/// The integer part of the square root of an integer.
fn integer_sqrt(a: &Numeric) -> SqlResult<Numeric> {
    if a.weight < 4 {
        let value = a.to_i128().unwrap_or(0);
        return Ok(Numeric::from(value.isqrt()));
    }
    // The root of the first half of the digits plus one, which is not below the root, and Newton's method from there.
    let low = (a.weight + 1) / 4;
    let mut high = a.clone();
    high.weight -= 2 * low;
    high.truncate(0);
    let mut guess = add_var(&integer_sqrt(&high)?, &Numeric::one());
    guess.weight += low;
    let two = Numeric::from(2i64);
    loop {
        let next = add_var(&guess, &div_var(a, &guess, 0, false)?);
        let next = div_var(&next, &two, 0, false)?;
        if compare_abs(&next, &guess).is_ge() {
            return Ok(guess);
        }
        guess = next;
    }
}
