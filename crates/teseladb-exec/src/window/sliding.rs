//! The running state of the window functions that take out the documents that leave their window
//! (measured on a reference router 9.0.4 on 04-12-2026, 002 T065): `$sum`, `$avg`, `$stdDevPop`
//! and `$stdDevSamp` over a window with a lower bound, and the covariances over any window.
//!
//! A number that leaves is added again with the opposite sign, so a result carries the rounding
//! of every number that passed: `[1e100, 1, 2]` less `1e100` sums to 0. The type of a result
//! comes from counts of what came in and went out, by type: a window of longs sums to an `int`
//! when the total fits, and a covariance is a decimal while the decimal products that came in
//! and those that went out differ in number.

use teseladb_bson::{Decimal, Decimal128, Value};
use teseladb_mql::{DecOp, dec_binary, decimal_to_f64};

use crate::expr::arith::{add, divide, multiply, subtract};
use crate::expr::stats::DoubleDouble;
use crate::expr::values::{f64_of, is_number};

/// What a number is when it is no finite one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Odd {
    Nan,
    Up,
    Down,
}

fn odd(v: &Value) -> Option<Odd> {
    let infinite = |negative: bool| if negative { Odd::Down } else { Odd::Up };
    match v {
        Value::Double(x) if x.is_nan() => Some(Odd::Nan),
        Value::Double(x) if x.is_infinite() => Some(infinite(*x < 0.0)),
        Value::Decimal128(d) => match d.classify() {
            Decimal::NaN => Some(Odd::Nan),
            Decimal::Infinity { negative } => Some(infinite(negative)),
            Decimal::Finite { .. } => None,
        },
        _ => None,
    }
}

fn decimal(op: DecOp, a: Decimal128, b: Decimal128) -> Decimal128 {
    dec_binary(op, &Value::Decimal128(a), &Value::Decimal128(b)).unwrap_or_else(Decimal128::nan)
}

fn decimal_of_long(n: i64) -> Decimal128 {
    Decimal128::from_parts(n < 0, u128::from(n.unsigned_abs()), 0).unwrap_or_else(Decimal128::nan)
}

/// The long a decimal is worth, when it is worth one.
fn long_of_decimal(d: Decimal128) -> Option<i64> {
    let Decimal::Finite { negative, coefficient, exponent } = d.classify() else {
        return None;
    };
    let scale = 10u128.checked_pow(exponent.unsigned_abs())?;
    let whole = if exponent >= 0 {
        coefficient.checked_mul(scale)?
    } else if coefficient % scale == 0 {
        coefficient / scale
    } else {
        return None;
    };
    let whole = i128::try_from(whole).ok()?;
    i64::try_from(if negative { -whole } else { whole }).ok()
}

/// An integer as `$sum` gives it: an `int` when it fits.
fn integer(n: i64) -> Value {
    i32::try_from(n).map_or(Value::Int64(n), Value::Int32)
}

/// A double total with no double left in the window: the nearest long, or itself when no long
/// is near.
fn narrowed(x: f64) -> Value {
    const LONGS: f64 = 9_223_372_036_854_775_808.0;
    let nearest = x.round();
    if (-LONGS..LONGS).contains(&nearest) { integer(nearest as i64) } else { Value::Double(x) }
}

/// `$sum` over a window that documents leave.
#[derive(Clone, Debug, Default)]
pub(super) struct Sum {
    /// The total of the numbers that are no decimal.
    others: DoubleDouble,
    /// The total of the decimals, once one came.
    decimals: Option<Decimal128>,
    /// A double came, in the window or not.
    had_double: bool,
    doubles: i64,
    decimal_count: i64,
    nans: i64,
    up: i64,
    down: i64,
}

impl Sum {
    pub(super) fn add(&mut self, v: &Value) {
        self.take(v, 1);
    }

    pub(super) fn remove(&mut self, v: &Value) {
        self.take(v, -1);
    }

    /// Takes number `v` in (`sign` 1) or out (−1); anything else counts nothing.
    fn take(&mut self, v: &Value, sign: i64) {
        match v {
            Value::Int32(n) => self.others.add_double(f64::from(*n) * sign as f64),
            // The opposite of the lowest long is no long: it leaves as the highest and 1 more.
            Value::Int64(i64::MIN) if sign < 0 => {
                self.others.add_long(i64::MAX);
                self.others.add_double(1.0);
            }
            Value::Int64(n) => self.others.add_long(n * sign),
            Value::Double(x) => {
                self.doubles += sign;
                self.had_double = true;
                match odd(v) {
                    Some(kind) => self.count(kind, sign),
                    None => self.others.add_double(if sign < 0 { -*x } else { *x }),
                }
            }
            Value::Decimal128(d) => {
                self.decimal_count += sign;
                match odd(v) {
                    Some(kind) => self.count(kind, sign),
                    None => {
                        let total = self.decimals.unwrap_or_else(|| decimal_of_long(0));
                        let op = if sign < 0 { DecOp::Sub } else { DecOp::Add };
                        self.decimals = Some(decimal(op, total, *d));
                    }
                }
            }
            _ => {}
        }
    }

    fn count(&mut self, kind: Odd, sign: i64) {
        match kind {
            Odd::Nan => self.nans += sign,
            Odd::Up => self.up += sign,
            Odd::Down => self.down += sign,
        }
    }

    pub(super) fn value(&self) -> Value {
        // More decimals out than in count as decimals too: a covariance takes out as a decimal
        // the product of a pair that came in as a double while a decimal is in its means.
        let decimals_in = self.decimal_count != 0;
        let special = |x: f64| {
            if !decimals_in {
                Value::Double(x)
            } else if x.is_nan() {
                Value::Decimal128(Decimal128::nan())
            } else {
                Value::Decimal128(Decimal128::infinity(x < 0.0))
            }
        };
        if self.nans > 0 || (self.up > 0 && self.down > 0) {
            return special(f64::NAN);
        }
        if self.up > 0 {
            return special(f64::INFINITY);
        }
        if self.down > 0 {
            return special(f64::NEG_INFINITY);
        }
        let doubles_in = self.doubles > 0;
        match self.decimals {
            Some(d) => {
                let total = decimal(DecOp::Add, d, self.others.decimal());
                if decimals_in {
                    Value::Decimal128(total)
                } else if doubles_in {
                    Value::Double(decimal_to_f64(total))
                } else {
                    long_of_decimal(total).map_or_else(|| narrowed(decimal_to_f64(total)), integer)
                }
            }
            None if doubles_in => Value::Double(self.others.value()),
            None if self.had_double => narrowed(self.others.value()),
            None => self.others.long().map_or_else(|| Value::Double(self.others.value()), integer),
        }
    }
}

/// `$avg` over a window that documents leave: the sum over how many numbers the window holds.
#[derive(Clone, Debug, Default)]
pub(super) struct Avg {
    sum: Sum,
    count: i64,
}

impl Avg {
    fn take(&mut self, v: &Value, sign: i64) {
        if is_number(v) {
            self.sum.take(v, sign);
            self.count += sign;
        }
    }

    pub(super) fn value(&self) -> Value {
        if self.count == 0 {
            return Value::Null;
        }
        match self.sum.value() {
            Value::Decimal128(d) => {
                Value::Decimal128(decimal(DecOp::Div, d, decimal_of_long(self.count)))
            }
            other => Value::Double(f64_of(&other).unwrap_or(f64::NAN) / self.count as f64),
        }
    }
}

/// `$stdDevPop` and `$stdDevSamp` over a window that documents leave: the sum of the numbers and
/// the sum of the squares of their distances to the mean, each number moving the second by
/// `(count × number − sum)² / (count × (count ± 1))`.
#[derive(Clone, Debug, Default)]
pub(super) struct Deviation {
    sum: Sum,
    squares: Sum,
    count: i64,
    /// The infinities and NaN in the window, which count in nothing else.
    odd: i64,
}

impl Deviation {
    fn take(&mut self, v: &Value, sign: i64) {
        let Some(x) = f64_of(v) else {
            return;
        };
        if odd(v).is_some() {
            self.odd += sign;
            return;
        }
        if self.count == 0 {
            self.count = 1;
            self.sum.add(v);
            return;
        }
        // The last number leaves: everything starts again, the count of infinities too, so one
        // still in the window counts no more and takes the count below zero when it leaves.
        if self.count + sign == 0 {
            *self = Deviation::default();
            return;
        }
        let before = self.count as f64;
        let distance = before * x - f64_of(&self.sum.value()).unwrap_or(0.0);
        self.count += sign;
        let signed = sign as f64;
        self.sum.add(&Value::Double(x * signed));
        self.squares
            .add(&Value::Double(distance * distance * signed / (self.count as f64 * before)));
    }

    /// The deviation of the window, of a sample with `sample`. A sum of squares that the numbers
    /// that left took below zero starts again at zero, and gives an integer 0 as a window of one
    /// number does.
    fn value(&mut self, sample: bool) -> Value {
        if self.odd > 0 {
            return Value::Null;
        }
        let divisor = if sample { self.count - 1 } else { self.count };
        if divisor <= 0 {
            return Value::Null;
        }
        let squares = f64_of(&self.squares.value()).unwrap_or(0.0);
        if squares < 0.0 {
            self.squares = Sum::default();
            return Value::Int32(0);
        }
        if !sample && self.count == 1 {
            return Value::Int32(0);
        }
        Value::Double((squares / divisor as f64).sqrt())
    }
}

/// `$covariancePop` and `$covarianceSamp`: the means of both numbers of each pair and the sum of
/// `(x − mean of x without it) × (y − mean of y with it)`. A pair with a NaN or an infinity
/// counts in neither mean: it goes to the sum of products as that NaN or infinity.
#[derive(Clone, Debug, Default)]
pub(super) struct Covariance {
    xs: Avg,
    ys: Avg,
    products: Sum,
    count: i64,
}

/// The mean so far, 0 before any number.
fn mean(avg: &Avg) -> Value {
    match avg.value() {
        Value::Null => Value::Int32(0),
        v => v,
    }
}

/// `x − y`, `x × y`, `x + y` and `x ÷ y` as the expressions give them: the covariances compute
/// with the arithmetic of `$subtract`, `$multiply`, `$add` and `$divide`, and so take their types
/// and the digits of a double that meets a decimal. `null` when the operation gives no number.
fn minus(x: &Value, y: &Value) -> Value {
    subtract(&Some(x.clone()), &Some(y.clone())).ok().flatten().unwrap_or(Value::Null)
}

fn times(x: &Value, y: &Value) -> Value {
    multiply(&[Some(x.clone()), Some(y.clone())]).ok().flatten().unwrap_or(Value::Null)
}

fn plus(x: &Value, y: &Value) -> Value {
    add(&[Some(x.clone()), Some(y.clone())]).ok().flatten().unwrap_or(Value::Null)
}

fn over(x: &Value, y: &Value) -> Value {
    divide(&Some(x.clone()), &Some(y.clone())).ok().flatten().unwrap_or(Value::Null)
}

/// What a pair with a number that is not finite adds to the sum of products.
fn odd_pair(x: &Value, y: &Value) -> Option<Value> {
    match (odd(x), odd(y)) {
        (None, None) => None,
        (Some(Odd::Nan), _) | (_, Some(Odd::Nan)) => Some(Value::Double(f64::NAN)),
        _ => Some(plus(x, y)),
    }
}

impl Covariance {
    fn take(&mut self, pair: &Value, sign: i64) {
        // Anything but an array of two numbers counts as no pair.
        let (x, y) = match pair {
            Value::Array(xy) if xy.len() == 2 && xy.iter().all(is_number) => (&xy[0], &xy[1]),
            _ => return,
        };
        if let Some(v) = odd_pair(x, y) {
            self.products.take(&v, sign);
        } else if sign > 0 {
            self.add(x, y);
        } else {
            self.remove(x, y);
        }
    }

    fn add(&mut self, x: &Value, y: &Value) {
        let dx = minus(x, &mean(&self.xs));
        self.xs.take(x, 1);
        self.ys.take(y, 1);
        self.count += 1;
        // The first pair is at both means: it adds no product, not even a decimal zero.
        if self.count > 1 {
            let dy = minus(y, &mean(&self.ys));
            self.products.add(&times(&dx, &dy));
        }
    }

    fn remove(&mut self, x: &Value, y: &Value) {
        self.count -= 1;
        if self.count == 0 {
            *self = Covariance::default();
            return;
        }
        self.xs.take(x, -1);
        let dx = minus(x, &mean(&self.xs));
        let dy = minus(y, &mean(&self.ys));
        self.products.remove(&times(&dx, &dy));
        self.ys.take(y, -1);
    }

    fn value(&self, sample: bool) -> Value {
        if self.count == 1 && !sample {
            return Value::Double(0.0);
        }
        let divisor = if sample { self.count - 1 } else { self.count };
        if divisor <= 0 {
            return Value::Null;
        }
        over(&self.products.value(), &Value::Double(divisor as f64))
    }
}

/// The state of one output field whose window slides.
#[derive(Clone, Debug)]
pub(super) enum Sliding {
    Sum(Sum),
    Avg(Avg),
    Deviation { state: Deviation, sample: bool },
    Covariance { state: Covariance, sample: bool },
}

impl Sliding {
    pub(super) fn sum() -> Sliding {
        Sliding::Sum(Sum::default())
    }

    pub(super) fn avg() -> Sliding {
        Sliding::Avg(Avg::default())
    }

    pub(super) fn deviation(sample: bool) -> Sliding {
        Sliding::Deviation { state: Deviation::default(), sample }
    }

    pub(super) fn covariance(sample: bool) -> Sliding {
        Sliding::Covariance { state: Covariance::default(), sample }
    }

    fn take(&mut self, v: &Option<Value>, sign: i64) {
        let Some(v) = v else {
            return;
        };
        match self {
            Sliding::Sum(s) => s.take(v, sign),
            Sliding::Avg(a) => a.take(v, sign),
            Sliding::Deviation { state, .. } => state.take(v, sign),
            Sliding::Covariance { state, .. } => state.take(v, sign),
        }
    }

    fn value(&mut self) -> Value {
        match self {
            Sliding::Sum(s) => s.value(),
            Sliding::Avg(a) => a.value(),
            Sliding::Deviation { state, sample } => state.value(*sample),
            Sliding::Covariance { state, sample } => state.value(*sample),
        }
    }

    /// The value over each window `[lo, hi)` of `ranges`, in order, of the inputs of a sorted
    /// partition: the inputs that come into a window go in first, then the ones that left go out.
    /// A window that starts or ends before the one before it starts the state again, and an
    /// empty window gives what the function gives before any document, whatever passed.
    pub(super) fn slide(self, inputs: &[Option<Value>], ranges: &[(usize, usize)]) -> Vec<Value> {
        let fresh = self.clone();
        let mut state = self;
        let (mut lo, mut hi) = (0, 0);
        ranges
            .iter()
            .map(|&(l, h)| {
                if l < lo || h < hi {
                    state = fresh.clone();
                    (lo, hi) = (l, l);
                }
                // An input that a window skips neither goes in nor out.
                for v in &inputs[hi.max(l)..h] {
                    state.take(v, 1);
                }
                for v in &inputs[lo..l.min(hi)] {
                    state.take(v, -1);
                }
                (lo, hi) = (l, h);
                if l == h { fresh.clone().value() } else { state.value() }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doubles(xs: &[f64]) -> Vec<Option<Value>> {
        xs.iter().map(|x| Some(Value::Double(*x))).collect()
    }

    /// The windows of `documents: [-before, 0]` over `n` documents.
    fn trailing(n: usize, before: usize) -> Vec<(usize, usize)> {
        (0..n).map(|i| (i.saturating_sub(before), i + 1)).collect()
    }

    #[test]
    fn a_sum_keeps_the_rounding_of_a_number_that_left() {
        let inputs = doubles(&[1e100, 1.0, 2.0, 3.0, 4.0]);

        let sums = Sliding::sum().slide(&inputs, &trailing(5, 1));

        let want = [1e100, 1e100, 0.0, 5.0, 7.0].map(Value::Double);
        assert_eq!(sums, want);
    }

    /// The windows of `documents: [0, after]` over `n` documents.
    fn leading(n: usize, after: usize) -> Vec<(usize, usize)> {
        (0..n).map(|i| (i, n.min(i + after + 1))).collect()
    }

    fn dec(text: &str) -> Value {
        Value::Decimal128(text.parse().expect("a decimal"))
    }

    fn pair(x: Value, y: Value) -> Option<Value> {
        Some(Value::Array(vec![x, y]))
    }

    /// Its opposite is no long. Leaving as one double of 2^63 would give 0.0 where 0.6 is.
    #[test]
    fn the_lowest_long_leaves_a_sum_as_the_highest_and_one_more() {
        let inputs = [
            Value::Int64(i64::MIN),
            Value::Double(0.1),
            Value::Double(0.5),
            Value::Double(0.25),
            Value::Double(0.125),
        ]
        .map(Some);

        let sums = Sliding::sum().slide(&inputs, &trailing(5, 1));

        let want = [
            Value::Int64(i64::MIN),
            Value::Double(-9.223_372_036_854_776e18),
            Value::Double(0.6),
            Value::Double(0.75),
            Value::Double(0.375),
        ];
        assert_eq!(sums, want);
    }

    #[test]
    fn a_sum_of_longs_is_an_int_when_it_fits() {
        let inputs = [Value::Int64(4), Value::Int64(1 << 31), Value::Int64(1 << 40)].map(Some);

        let sums = Sliding::sum().slide(&inputs, &trailing(3, 0));

        assert_eq!(sums, [Value::Int32(4), Value::Int64(1 << 31), Value::Int64(1 << 40)]);
    }

    #[test]
    fn a_sum_takes_the_type_of_what_its_window_holds() {
        let decimal: Decimal128 = "2.5".parse().expect("a decimal");
        let inputs = [
            Value::Int32(1),
            Value::Decimal128(decimal),
            Value::Int32(3),
            Value::Int32(4),
            Value::Double(2.5),
            Value::Int32(7),
        ]
        .map(Some);

        let sums = Sliding::sum().slide(&inputs, &trailing(6, 1));

        let dec = |s: &str| Value::Decimal128(s.parse().expect("a decimal"));
        assert_eq!(
            sums,
            [
                Value::Int32(1),
                dec("3.5"),
                dec("5.5"),
                Value::Int32(7),
                Value::Double(6.5),
                Value::Double(9.5)
            ]
        );
    }

    #[test]
    fn a_sum_comes_back_after_its_infinities_left() {
        let inputs = [1.0, f64::INFINITY, 3.0, f64::NEG_INFINITY, f64::INFINITY, 5.0, 6.0]
            .map(|x| Some(if x.is_finite() { Value::Int32(x as i32) } else { Value::Double(x) }));

        let sums = Sliding::sum().slide(&inputs, &trailing(7, 1));

        assert_eq!(sums[0], Value::Int32(1));
        assert_eq!(sums[1], Value::Double(f64::INFINITY));
        assert_eq!(sums[3], Value::Double(f64::NEG_INFINITY));
        assert!(matches!(sums[4], Value::Double(x) if x.is_nan()));
        assert_eq!(sums[6], Value::Int32(11));
    }

    #[test]
    fn a_deviation_of_one_number_is_an_integer_zero() {
        let inputs = [Value::Int32(5), Value::Int32(5), Value::Double(2.5)].map(Some);

        let population = Sliding::deviation(false).slide(&inputs, &trailing(3, 1));
        let sample = Sliding::deviation(true).slide(&inputs, &trailing(3, 1));

        assert_eq!(population, [Value::Int32(0), Value::Double(0.0), Value::Double(1.25)]);
        assert_eq!(
            sample,
            [Value::Null, Value::Double(0.0), Value::Double(1.767_766_952_966_368_9)]
        );
    }

    #[test]
    fn a_deviation_starts_its_squares_again_when_they_fall_below_zero() {
        let inputs = doubles(&[0.3, 2.5, 1e9, 123_456.789, 0.3, 3.0, 0.1, 0.3, 10.0]);

        let deviations = Sliding::deviation(false).slide(&inputs, &trailing(9, 1));

        let want = [
            Value::Int32(0),
            Value::Double(1.1),
            Value::Double(499_999_998.75),
            Value::Double(499_938_271.605_5),
            Value::Double(61_728.244_167_479_77),
            Value::Int32(0),
            Value::Double(0.529_150_262_214_338_9),
            Value::Int32(0),
            Value::Double(4.848_968_962_573_385),
        ];
        assert_eq!(deviations, want);
    }

    #[test]
    fn a_deviation_is_null_while_its_window_holds_an_infinity() {
        let inputs = [1.0, f64::INFINITY, 3.0, f64::NAN, 5.0, 6.0, 7.0]
            .map(|x| Some(if x.is_finite() { Value::Int32(x as i32) } else { Value::Double(x) }));

        let deviations = Sliding::deviation(false).slide(&inputs, &trailing(7, 1));

        let want = [
            Value::Int32(0),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Double(0.5),
            Value::Double(0.5),
        ];
        assert_eq!(deviations, want);
    }

    /// When its last number leaves, a deviation forgets the infinity still in its window: the
    /// results come back, and that infinity takes the count below zero when it leaves.
    #[test]
    fn a_deviation_forgets_its_infinities_when_its_last_number_leaves() {
        let text = || Value::String("text".into());
        let inputs = [
            Value::Int64(1 << 40),
            Value::Double(f64::INFINITY),
            text(),
            text(),
            Value::Int32(-3),
            Value::Double(f64::INFINITY),
            dec("7"),
            Value::Int64(i64::MIN),
            Value::Double(0.3),
        ]
        .map(Some);

        let deviations = Sliding::deviation(true).slide(&inputs, &leading(9, 2));

        let want = [
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Double(7.071_067_811_865_475_5),
            Value::Double(6.521_908_912_666_392e18),
            Value::Double(5.325_116_328_314_171e18),
            Value::Double(6.521_908_912_666_392e18),
            Value::Null,
        ];
        assert_eq!(deviations, want);
    }

    /// The pair `(2, 7)` of decimals comes first after the state started again and adds no
    /// product; the infinity that was in the window leaves as a decimal, and so does the count
    /// of decimal products go to zero when the next pair comes: the products `-6.75` read as
    /// the integer -7.
    #[test]
    fn the_first_pair_of_a_covariance_adds_no_product() {
        let inputs = [
            pair(Value::Int32(1), Value::Int32(1)),
            pair(dec("Infinity"), Value::Int32(4)),
            pair(Value::Int32(0), Value::Null),
            pair(dec("2"), dec("7")),
            pair(Value::Int32(5), Value::Double(2.5)),
        ];

        let covariances = Sliding::covariance(false).slide(&inputs, &leading(5, 1));

        let want = [
            Value::Double(0.0),
            Value::Null,
            Value::Double(0.0),
            Value::Double(-3.5),
            Value::Double(0.0),
        ];
        assert_eq!(covariances, want);
    }

    /// With two infinities left in the window after the state started again, more decimal
    /// products leave than came: the covariance is a decimal while the two counts differ.
    #[test]
    fn a_covariance_is_a_decimal_while_more_decimal_products_left_than_came() {
        let inputs = [
            pair(Value::Int32(1), Value::Int32(1)),
            pair(dec("Infinity"), Value::Int32(4)),
            pair(dec("Infinity"), Value::Int32(4)),
            pair(Value::Int32(0), Value::Null),
            pair(dec("2"), dec("7")),
            pair(Value::Int32(5), Value::Double(2.5)),
            pair(Value::Int32(3), Value::Int32(1)),
        ];

        let covariances = Sliding::covariance(false).slide(&inputs, &leading(7, 2));

        let want = [
            Value::Double(0.0),
            Value::Null,
            Value::Double(0.0),
            dec("-3.375"),
            Value::Double(-2.0),
            dec("0.75"),
            Value::Double(0.0),
        ];
        assert_eq!(covariances, want);
    }

    fn pairs(xy: &[(f64, f64)]) -> Vec<Option<Value>> {
        let number = |x: f64| {
            if x.is_finite() && x.fract() == 0.0 {
                Value::Int32(x as i32)
            } else {
                Value::Double(x)
            }
        };
        xy.iter().map(|(x, y)| Some(Value::Array(vec![number(*x), number(*y)]))).collect()
    }

    #[test]
    fn a_covariance_of_integers_carries_the_rounding_of_its_means() {
        let inputs = pairs(&[(1.0, 2.0), (3.0, 5.0), (4.0, 4.0), (10.0, 1.0)]);

        let covariances = Sliding::covariance(false).slide(&inputs, &trailing(4, 1));

        let want = [0.0, 1.5, -0.249_999_999_999_999_56, -4.5].map(Value::Double);
        assert_eq!(covariances, want);
    }

    #[test]
    fn a_pair_with_an_infinity_counts_in_no_mean() {
        let inputs = pairs(&[
            (1.0, 2.0),
            (3.0, 5.0),
            (f64::INFINITY, -3.0),
            (4.0, 4.0),
            (7.0, 1.0),
            (2.0, 9.0),
            (5.0, 5.0),
        ]);

        let covariances = Sliding::covariance(false).slide(&inputs, &trailing(7, 2));

        let want = [
            0.0,
            1.5,
            f64::INFINITY,
            f64::INFINITY,
            f64::INFINITY,
            -6.555_555_555_555_556,
            -6.666_666_666_666_667,
        ]
        .map(Value::Double);
        assert_eq!(covariances, want);
    }
}
