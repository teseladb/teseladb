//! Translated from utils/adt/numeric.c of the reference (see NOTICE): sums, averages, variances and deviations.
//!
//! The state of an aggregate lives in `AggState::internal` (`support::agg_state`). An inverse transition that cannot take
//! its value out leaves it empty, which tells the caller to start the frame again.

use teseladb_rel_core::ids::pg_type::INT8OID;
use teseladb_rel_core::{Datum, FnCall, FnTable, SqlError, SqlResult};

use super::arith::{div_scale, div_var, mul_var, sqrt_var, sub_var};
use super::var::{Kind, NBASE, NEGATIVE, Numeric};
use super::{add, div};
use crate::support::{
    Arg, Ret, agg, agg_state, agg_state_opt, combine_states, f, get, get_opt, ok,
};
use crate::vector;
use crate::wire::{Message, bad_binary};

/// Additions a digit takes before its carry has to move.
const BEFORE_CARRY: u32 = 1 << 30;

/// A sum of many numbers, its digits with their sign and wider than their base so that most additions move no carry.
#[derive(Clone, Default)]
struct Sum {
    digits: Vec<i64>,
    weight: i32,
    dscale: i32,
    pending: u32,
}

impl Sum {
    fn add(&mut self, value: &Numeric, negative: bool) {
        self.dscale = self.dscale.max(value.dscale);
        if value.digits.is_empty() {
            return;
        }
        if self.digits.is_empty() {
            self.weight = value.weight;
        }
        if self.pending == BEFORE_CARRY {
            self.carry();
        }
        // Room for the digits before and after those it has.
        if value.weight > self.weight {
            let more = (value.weight - self.weight) as usize;
            self.digits.splice(..0, std::iter::repeat_n(0, more));
            self.weight = value.weight;
        }
        let first = (self.weight - value.weight) as usize;
        if self.digits.len() < first + value.digits.len() {
            self.digits.resize(first + value.digits.len(), 0);
        }
        for (sum, digit) in self.digits[first..].iter_mut().zip(&value.digits) {
            *sum += i64::from(if negative { -digit } else { *digit });
        }
        self.pending += 1;
    }

    /// Leaves each digit below its base, with the first ones added for what is left over.
    fn carry(&mut self) {
        let base = i64::from(NBASE);
        let mut carry = 0;
        for digit in self.digits.iter_mut().rev() {
            let sum = *digit + carry;
            (carry, *digit) = (sum.div_euclid(base), sum.rem_euclid(base));
        }
        while carry != 0 && carry != -1 {
            self.digits.insert(0, carry.rem_euclid(base));
            (carry, self.weight) = (carry.div_euclid(base), self.weight + 1);
        }
        if carry == -1 {
            self.digits.insert(0, -1);
            self.weight += 1;
        }
        self.pending = 0;
    }

    fn total(&self) -> Numeric {
        let mut sum = self.clone();
        sum.carry();
        let negative = sum.digits.first().is_some_and(|d| *d < 0);
        if negative {
            sum.digits.iter_mut().for_each(|d| *d = -*d);
            sum.carry();
        }
        let digits = sum.digits.iter().map(|d| *d as i16).collect();
        Numeric::finite(negative, sum.weight, self.dscale, digits)
    }
}

/// The state of the aggregates over `numeric`.
#[derive(Clone, Default)]
struct NumericState {
    squares: bool,
    count: i64,
    sum: Sum,
    sum_squares: Sum,
    max_scale: i32,
    max_scale_count: i64,
    nans: i64,
    infinities: i64,
    negative_infinities: i64,
    /// Where the digits of the next value go, so that a row needs no memory of its own.
    room: Vec<i16>,
}

impl NumericState {
    fn new(squares: bool) -> Self {
        NumericState { squares, ..Default::default() }
    }

    fn special(&mut self, value: &Numeric) -> Option<&mut i64> {
        match (value.kind, value.negative) {
            (Kind::Finite, _) => None,
            (Kind::NaN, _) => Some(&mut self.nans),
            (Kind::Infinity, false) => Some(&mut self.infinities),
            (Kind::Infinity, true) => Some(&mut self.negative_infinities),
        }
    }

    fn add(&mut self, value: &Numeric) {
        if let Some(count) = self.special(value) {
            *count += 1;
            return;
        }
        if value.dscale > self.max_scale {
            (self.max_scale, self.max_scale_count) = (value.dscale, 1);
        } else if value.dscale == self.max_scale {
            self.max_scale_count += 1;
        }
        self.count += 1;
        self.sum.add(value, value.negative);
        if self.squares {
            self.sum_squares.add(&mul_var(value, value, value.dscale * 2), false);
        }
    }

    /// Takes a value out. It cannot when it was the last one with the most decimals, as those of the result would be
    /// others.
    fn remove(&mut self, value: &Numeric) -> bool {
        if let Some(count) = self.special(value) {
            *count -= 1;
            return true;
        }
        if value.dscale == self.max_scale {
            if self.max_scale_count > 1 || self.max_scale == 0 {
                self.max_scale_count -= 1;
            } else if self.count == 1 {
                (self.max_scale, self.max_scale_count) = (0, 0);
            } else {
                return false;
            }
        }
        self.count -= 1;
        if self.count == 0 {
            (self.sum, self.sum_squares) = (Sum::default(), Sum::default());
            return true;
        }
        self.sum.add(value, !value.negative);
        if self.squares {
            self.sum_squares.add(&mul_var(value, value, value.dscale * 2), true);
        }
        true
    }

    fn combine(&mut self, other: &NumericState) {
        self.nans += other.nans;
        self.infinities += other.infinities;
        self.negative_infinities += other.negative_infinities;
        if other.count == 0 {
            return;
        }
        self.count += other.count;
        if other.max_scale > self.max_scale {
            (self.max_scale, self.max_scale_count) = (other.max_scale, other.max_scale_count);
        } else if other.max_scale == self.max_scale {
            self.max_scale_count += other.max_scale_count;
        }
        let (sum, squares) = (other.sum.total(), other.sum_squares.total());
        self.sum.add(&sum, sum.negative);
        self.sum_squares.add(&squares, squares.negative);
    }

    fn specials(&self) -> i64 {
        self.nans + self.infinities + self.negative_infinities
    }

    /// The sum of the values, none if there were not any.
    fn total(&self) -> Option<Numeric> {
        if self.count + self.specials() == 0 {
            return None;
        }
        Some(match (self.nans, self.infinities, self.negative_infinities) {
            (0, 0, 0) => self.sum.total(),
            (0, _, 0) => Numeric::INFINITY,
            (0, 0, _) => Numeric::NEG_INFINITY,
            _ => Numeric::NAN,
        })
    }

    fn average(&self) -> SqlResult<Option<Numeric>> {
        let Some(sum) = self.total() else { return Ok(None) };
        // The count is of the finite values, and there can be none.
        if sum.is_special() {
            return Ok(Some(sum));
        }
        div(&sum.fit()?, &Numeric::from(self.count)).map(Some)
    }

    fn deviation(&self, of: Deviation) -> SqlResult<Option<Numeric>> {
        let total = self.count + self.specials();
        if total == 0 || (of.sample && total <= 1) {
            return Ok(None);
        }
        if self.specials() > 0 {
            return Ok(Some(Numeric::NAN));
        }
        let (count, sum) = (Numeric::from(self.count), self.sum.total());
        let scale = sum.dscale * 2;
        let squares = mul_var(&count, &self.sum_squares.total(), scale);
        let spread = sub_var(&squares, &mul_var(&sum, &sum, scale));
        if spread.negative || spread.is_zero() {
            return Ok(Some(Numeric::ZERO));
        }
        let less = if of.sample { sub_var(&count, &Numeric::one()) } else { count.clone() };
        let divisor = mul_var(&count, &less, 0);
        let scale = div_scale(&spread, &divisor);
        let mut result = div_var(&spread, &divisor, scale, true)?;
        if !of.variance {
            result = sqrt_var(&result, scale)?;
        }
        result.fit().map(Some)
    }
}

/// Which of the four functions of the spread of the values.
#[derive(Clone, Copy)]
struct Deviation {
    variance: bool,
    sample: bool,
}

/// The state of the aggregates over integers, whose sums fit in sixteen bytes.
#[derive(Clone, Default)]
struct IntegerState {
    count: i64,
    sum: i128,
    /// Those of `bigint` do not fit, and its state does not have them.
    sum_squares: Option<i128>,
}

impl IntegerState {
    fn new(squares: bool) -> Self {
        IntegerState { sum_squares: squares.then_some(0), ..Default::default() }
    }

    fn add(&mut self, value: i64) {
        self.count += 1;
        self.sum += i128::from(value);
        if let Some(squares) = &mut self.sum_squares {
            *squares += i128::from(value) * i128::from(value);
        }
    }

    fn remove(&mut self, value: i64) {
        self.count -= 1;
        self.sum -= i128::from(value);
        if let Some(squares) = &mut self.sum_squares {
            *squares -= i128::from(value) * i128::from(value);
        }
    }

    fn deviation(&self, of: Deviation) -> SqlResult<Option<Numeric>> {
        let mut state = NumericState { count: self.count, ..Default::default() };
        let (sum, squares) =
            (Numeric::from(self.sum), Numeric::from(self.sum_squares.unwrap_or(0)));
        state.sum.add(&sum, sum.negative);
        state.sum_squares.add(&squares, false);
        state.deviation(of)
    }
}

fn write_var(out: &mut Vec<u8>, value: &Numeric) {
    let sign = if value.negative { i32::from(NEGATIVE) } else { 0 };
    for number in [value.len(), value.weight, sign, value.dscale] {
        out.extend(number.to_be_bytes());
    }
    out.extend(value.digits.iter().flat_map(|d| d.to_be_bytes()));
}

fn read_var(m: &mut Message<'_>) -> SqlResult<Numeric> {
    let (count, weight, sign, dscale) = (m.i32()?, m.i32()?, m.i32()?, m.i32()?);
    let mut digits = Vec::new();
    for _ in 0..count {
        let digit = m.i16()?;
        if !(0..NBASE as i16).contains(&digit) {
            return Err(bad_binary("invalid digit in external \"numeric\" value"));
        }
        digits.push(digit);
    }
    Ok(Numeric::finite(sign != 0, weight, dscale, digits))
}

fn serialize(state: &NumericState, squares: bool) -> Vec<u8> {
    let mut out = state.count.to_be_bytes().to_vec();
    write_var(&mut out, &state.sum.total());
    if squares {
        write_var(&mut out, &state.sum_squares.total());
    }
    out.extend(state.max_scale.to_be_bytes());
    let counts = [state.max_scale_count, state.nans, state.infinities, state.negative_infinities];
    out.extend(counts.iter().flat_map(|v| v.to_be_bytes()));
    out
}

fn deserialize(message: &[u8], squares: bool) -> SqlResult<NumericState> {
    Message::whole(message, |m| {
        let mut state = NumericState { count: m.i64()?, ..NumericState::new(squares) };
        let sum = read_var(m)?;
        state.sum.add(&sum, sum.negative);
        if squares {
            state.sum_squares.add(&read_var(m)?, false);
        }
        state.max_scale = m.i32()?;
        state.max_scale_count = m.i64()?;
        state.nans = m.i64()?;
        state.infinities = m.i64()?;
        state.negative_infinities = m.i64()?;
        Ok(state)
    })
}

fn accumulate(call: &mut FnCall<'_>, squares: bool) -> Ret {
    let args = call.args;
    let state = agg_state(call, || NumericState::new(squares))?;
    if let Some(Some(value)) = args.get(1) {
        let value = Numeric::read_into(value.as_bytes()?, std::mem::take(&mut state.room))?;
        state.add(&value);
        state.room = value.digits;
    }
    Ok(None)
}

/// The state of an inverse transition, which always has one.
fn existing<'a, T: 'static>(call: &'a mut FnCall<'_>, name: &str) -> SqlResult<&'a mut T> {
    agg_state_opt(call)?.ok_or_else(|| SqlError::internal(format!("{name} called with NULL state")))
}

fn discard(call: &mut FnCall<'_>) -> Ret {
    let value: Option<Numeric> = get_opt(call.args, 1)?;
    let state: &mut NumericState = existing(call, "numeric_accum_inv")?;
    if value.is_some_and(|v| !state.remove(&v)) {
        agg(call)?.internal = None;
    }
    Ok(None)
}

fn integer<T: Into<i64> + for<'a> Arg<'a>>(call: &mut FnCall<'_>, squares: bool) -> Ret {
    let value: Option<T> = get_opt(call.args, 1)?;
    let state = agg_state(call, || IntegerState::new(squares))?;
    if let Some(value) = value {
        state.add(value.into());
    }
    Ok(None)
}

fn integer_back<T: Into<i64> + for<'a> Arg<'a>>(call: &mut FnCall<'_>) -> Ret {
    let value: Option<T> = get_opt(call.args, 1)?;
    let state: &mut IntegerState = existing(call, "the inverse transition")?;
    if let Some(value) = value {
        state.remove(value.into());
    }
    Ok(None)
}

/// `sum(bigint)` and the like over their own squares need more than sixteen bytes, so they add up as `numeric`.
fn wide(call: &mut FnCall<'_>, back: bool) -> Ret {
    let value: Option<i64> = get_opt(call.args, 1)?;
    let value = value.map(Numeric::from);
    if back {
        let state: &mut NumericState = existing(call, "int8_accum_inv")?;
        if value.is_some_and(|v| !state.remove(&v)) {
            return Err(SqlError::internal("do_numeric_discard failed unexpectedly"));
        }
    } else {
        let state = agg_state(call, || NumericState::new(true))?;
        value.iter().for_each(|v| state.add(v));
    }
    Ok(None)
}

fn of_numeric(
    call: &mut FnCall<'_>,
    result: impl FnOnce(&NumericState) -> SqlResult<Option<Numeric>>,
) -> Ret {
    match agg_state_opt(call)? {
        Some(state) => Ok(result(state)?.map(Datum::from)),
        None => Ok(None),
    }
}

fn of_integers(
    call: &mut FnCall<'_>,
    result: impl FnOnce(&IntegerState) -> SqlResult<Option<Numeric>>,
) -> Ret {
    match agg_state_opt::<IntegerState>(call)? {
        Some(state) if state.count != 0 => Ok(result(state)?.map(Datum::from)),
        _ => Ok(None),
    }
}

fn state_bytes<T: 'static>(call: &mut FnCall<'_>, bytes: fn(&T) -> Vec<u8>) -> Ret {
    ok(bytes(existing(call, "the serialization of an aggregate")?))
}

fn read_state<T: 'static>(call: &mut FnCall<'_>, read: impl FnOnce(&[u8]) -> SqlResult<T>) -> Ret {
    let state = read(get(call.args, 0)?)?;
    agg(call)?.internal = Some(Box::new(state));
    Ok(None)
}

fn integer_bytes(state: &IntegerState, squares: bool) -> Vec<u8> {
    let mut out = state.count.to_be_bytes().to_vec();
    out.extend(state.sum.to_be_bytes());
    if squares {
        out.extend(state.sum_squares.unwrap_or(0).to_be_bytes());
    }
    out
}

fn read_integers(message: &[u8], squares: bool) -> SqlResult<IntegerState> {
    Message::whole(message, |m| {
        Ok(IntegerState {
            count: m.i64()?,
            sum: i128::from_be_bytes(m.array()?),
            sum_squares: if squares { Some(i128::from_be_bytes(m.array()?)) } else { None },
        })
    })
}

fn combine_integers(a: &mut IntegerState, b: &IntegerState) {
    a.count += b.count;
    a.sum += b.sum;
    a.sum_squares = a.sum_squares.zip(b.sum_squares).map(|(a, b)| a + b);
}

/// The count and the sum of the averages of small integers, an array of two `bigint`.
fn pair(state: &Datum) -> SqlResult<(i64, i64)> {
    match vector::values::<i64>(state, INT8OID).ok().as_deref() {
        Some([count, sum]) => Ok((*count, *sum)),
        _ => Err(SqlError::internal("expected 2-element int8 array")),
    }
}

fn step(state: &Datum, value: i64, rows: i64) -> SqlResult<Datum> {
    let (count, sum) = pair(state)?;
    vector::array(INT8OID, vec![count.wrapping_add(rows), sum.wrapping_add(value * rows)])
}

/// The sum of small integers: null until there is a value.
fn small_sum<T: Into<i64> + for<'a> Arg<'a>>(call: &mut FnCall<'_>) -> Ret {
    let (sum, value): (Option<i64>, Option<T>) = (get_opt(call.args, 0)?, get_opt(call.args, 1)?);
    Ok(match (sum, value.map(Into::into)) {
        (Some(sum), Some(value)) => Some(sum.wrapping_add(value).into()),
        (sum, value) => sum.or(value).map(Datum::from),
    })
}

fn big_sum(call: &mut FnCall<'_>) -> Ret {
    let sum: Option<Numeric> = get_opt(call.args, 0)?;
    let value = get_opt::<i64>(call.args, 1)?.map(Numeric::from);
    Ok(match (sum, value) {
        (Some(sum), Some(value)) => Some(add(&sum, &value)?.into()),
        (sum, value) => sum.or(value).map(Datum::from),
    })
}

fn transitions(table: &mut FnTable) {
    table.add(&[
        ("numeric_accum", |_, c| accumulate(c, true)),
        ("numeric_avg_accum", |_, c| accumulate(c, false)),
        ("numeric_accum_inv", |_, c| discard(c)),
        ("int2_accum", |_, c| integer::<i16>(c, true)),
        ("int4_accum", |_, c| integer::<i32>(c, true)),
        ("int8_avg_accum", |_, c| integer::<i64>(c, false)),
        ("int2_accum_inv", |_, c| integer_back::<i16>(c)),
        ("int4_accum_inv", |_, c| integer_back::<i32>(c)),
        ("int8_avg_accum_inv", |_, c| integer_back::<i64>(c)),
        ("int8_accum", |_, c| wide(c, false)),
        ("int8_accum_inv", |_, c| wide(c, true)),
        ("int2_avg_accum", f!(|state: &Datum, v: i16| step(state, v.into(), 1)?)),
        ("int4_avg_accum", f!(|state: &Datum, v: i32| step(state, v.into(), 1)?)),
        ("int2_avg_accum_inv", f!(|state: &Datum, v: i16| step(state, v.into(), -1)?)),
        ("int4_avg_accum_inv", f!(|state: &Datum, v: i32| step(state, v.into(), -1)?)),
        ("int2_sum", |_, c| small_sum::<i16>(c)),
        ("int4_sum", |_, c| small_sum::<i32>(c)),
        ("int8_sum", |_, c| big_sum(c)),
    ]);
}

fn combinations(table: &mut FnTable) {
    table.add(&[
        ("numeric_combine", |_, c| combine_states(c, NumericState::combine)),
        ("numeric_avg_combine", |_, c| combine_states(c, NumericState::combine)),
        ("numeric_serialize", |_, c| state_bytes(c, |s| serialize(s, true))),
        ("numeric_avg_serialize", |_, c| state_bytes(c, |s| serialize(s, false))),
        ("numeric_deserialize", |_, c| read_state(c, |m| deserialize(m, true))),
        ("numeric_avg_deserialize", |_, c| read_state(c, |m| deserialize(m, false))),
        ("numeric_poly_combine", |_, c| combine_states(c, combine_integers)),
        ("int8_avg_combine", |_, c| combine_states(c, combine_integers)),
        ("numeric_poly_serialize", |_, c| state_bytes(c, |s| integer_bytes(s, true))),
        ("int8_avg_serialize", |_, c| state_bytes(c, |s| integer_bytes(s, false))),
        ("numeric_poly_deserialize", |_, c| read_state(c, |m| read_integers(m, true))),
        ("int8_avg_deserialize", |_, c| read_state(c, |m| read_integers(m, false))),
        (
            "int4_avg_combine",
            f!(|a: &Datum, b: &Datum| {
                let ((n, sum), (m, more)) = (pair(a)?, pair(b)?);
                vector::array(INT8OID, vec![n.wrapping_add(m), sum.wrapping_add(more)])?
            }),
        ),
    ]);
}

fn results(table: &mut FnTable) {
    macro_rules! spread {
        ($of:ident, $variance:literal, $sample:literal) => {
            |_, c| $of(c, |s| s.deviation(Deviation { variance: $variance, sample: $sample }))
        };
    }
    table.add(&[
        ("numeric_sum", |_, c| of_numeric(c, |s| s.total().map(Numeric::fit).transpose())),
        ("numeric_avg", |_, c| of_numeric(c, NumericState::average)),
        ("numeric_var_pop", spread!(of_numeric, true, false)),
        ("numeric_var_samp", spread!(of_numeric, true, true)),
        ("numeric_stddev_pop", spread!(of_numeric, false, false)),
        ("numeric_stddev_samp", spread!(of_numeric, false, true)),
        ("numeric_poly_sum", |_, c| of_integers(c, |s| Ok(Some(Numeric::from(s.sum))))),
        ("numeric_poly_avg", |_, c| {
            of_integers(c, |s| div(&Numeric::from(s.sum), &Numeric::from(s.count)).map(Some))
        }),
        ("numeric_poly_var_pop", spread!(of_integers, true, false)),
        ("numeric_poly_var_samp", spread!(of_integers, true, true)),
        ("numeric_poly_stddev_pop", spread!(of_integers, false, false)),
        ("numeric_poly_stddev_samp", spread!(of_integers, false, true)),
        ("int8_avg", |_, c| match pair(get(c.args, 0)?)? {
            (0, _) => Ok(None),
            (count, sum) => ok(div(&Numeric::from(sum), &Numeric::from(count))?),
        }),
        ("int2int4_sum", |_, c| match pair(get(c.args, 0)?)? {
            (0, _) => Ok(None),
            (_, sum) => ok(sum),
        }),
    ]);
}

/// Registers the functions of the aggregates.
pub(super) fn register(table: &mut FnTable) {
    transitions(table);
    combinations(table);
    results(table);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::numeric::{add_var, compare, parse};

    #[test]
    fn a_sum_carries_and_changes_sign() {
        let mut sum = Sum::default();
        let mut exact = Numeric::ZERO;
        for text in ["9999.9999", "0.0001", "-123456789012345678901234567890.5", "1e30", "-1e30"] {
            let value = parse(text, -1).unwrap();
            sum.add(&value, value.negative);
            exact = add_var(&exact, &value);
            assert_eq!(sum.total(), exact);
        }
        sum.carry();
        assert_eq!(sum.total(), exact);
        assert!(compare(&exact, &Numeric::ZERO).is_lt());
    }

    #[test]
    fn a_state_survives_its_bytes_and_says_when_it_cannot_go_back() {
        let mut state = NumericState::new(true);
        for text in ["1.5", "2", "NaN", "-3.25"] {
            state.add(&parse(text, -1).unwrap());
        }
        assert!(state.remove(&Numeric::NAN));
        assert!(!state.clone().remove(&parse("-3.25", -1).unwrap()));
        let back = deserialize(&serialize(&state, true), true).unwrap();
        assert_eq!(back.total().unwrap().to_text(), "0.25");
        let of = Deviation { variance: true, sample: true };
        assert_eq!(back.deviation(of).unwrap(), state.deviation(of).unwrap());
    }
}
