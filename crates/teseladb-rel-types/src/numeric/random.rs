//! Translated from utils/adt/numeric.c of the reference (see NOTICE): a random `numeric` between two.

use super::arith::{add_var, sub_var};
use super::var::{DEC_DIGITS, NBASE, Numeric, compare};

const BASE: u64 = NBASE as u64;

/// A value between two numbers, both included, with the decimals of the one that has more. `range` gives an integer
/// between two. `None` if the first number is after the second.
pub(crate) fn random(
    least: &Numeric,
    most: &Numeric,
    mut range: impl FnMut(u64, u64) -> u64,
) -> Option<Numeric> {
    let rscale = least.dscale.max(most.dscale);
    let length = sub_var(most, least);
    if length.negative {
        return None;
    }
    if length.is_zero() {
        return Some(least.clone().with_dscale(rscale));
    }
    let decimals = (rscale + DEC_DIGITS - 1) / DEC_DIGITS;
    let count = (length.weight + 1 + decimals) as usize;
    // What the last digit has to be a multiple of, as it can have more decimals than the result.
    let step = 10u64.pow((decimals * DEC_DIGITS - rscale) as u32);
    // The first digits, up to four, come at once from the ones of the length, so that few results are too large.
    let first = count.min(4);
    let top = (0..first as i32).fold(0, |all, at| all * BASE + length.digit(at) as u64);
    loop {
        let mut digits = vec![0i16; count];
        let mut value =
            if first == count && step != 1 { range(0, top / step) * step } else { range(0, top) };
        for digit in digits[..first].iter_mut().rev() {
            *digit = (value % BASE) as i16;
            value /= BASE;
        }
        let whole = if step == 1 { count } else { count - 1 };
        let mut at = first;
        while at + 3 < whole {
            let mut value = range(0, BASE.pow(4) - 1);
            for digit in &mut digits[at..at + 4] {
                *digit = (value % BASE) as i16;
                value /= BASE;
            }
            at += 4;
        }
        while at < whole {
            digits[at] = range(0, BASE - 1) as i16;
            at += 1;
        }
        if at < count {
            digits[at] = (range(0, BASE / step - 1) * step) as i16;
        }
        let value = Numeric::finite(false, length.weight, rscale, digits);
        if compare(&value, &length).is_le() {
            return Some(add_var(&value, least));
        }
    }
}
