//! `$sum`, `$avg`, `$max`, `$min`, `$stdDevPop` and `$stdDevSamp` as expressions (measured on a
//! reference router 9.0.4): with one argument that is an array they work over its elements, otherwise
//! over their arguments (an array among several is then one more value, which only `$max` and
//! `$min` take). The totals are the
//! accumulators of `$group` (010 T008), which reuses them.
//!
//! - `$sum` adds the numbers exactly: integers give an `int` or a `long` while the total fits,
//!   doubles a double (with a compensated sum), a decimal makes the whole total a decimal, where
//!   each double goes in with its exact value rounded to 34 digits. Anything else counts 0.
//! - `$avg` divides that total by how many numbers there were, as a double (the compensated
//!   total, as the reference server does) or a decimal; no number gives `null`.
//! - `$max` and `$min` skip `null`, `undefined` and missing values and keep the first of equal
//!   values; nothing left gives `null`.
//! - `$stdDevPop` and `$stdDevSamp` give a double over the numbers (decimals as doubles), `null`
//!   with none (or one for the sample).

use std::cmp::Ordering;

use teseladb_bson::{Decimal128, Document, Value};
use teseladb_mql::{DecOp, MqlError, dec_binary, decimal_math, decimal_to_f64};

use super::{Eval, Expr, Scope, order};

/// Which operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stat {
    Sum,
    Avg,
    Max,
    Min,
    StdDevPop,
    StdDevSamp,
}

const NAMES: [(&str, Stat); 6] = [
    ("$sum", Stat::Sum),
    ("$avg", Stat::Avg),
    ("$max", Stat::Max),
    ("$min", Stat::Min),
    ("$stdDevPop", Stat::StdDevPop),
    ("$stdDevSamp", Stat::StdDevSamp),
];

fn dec_add(a: Decimal128, b: Decimal128) -> Decimal128 {
    dec_binary(DecOp::Add, &Value::Decimal128(a), &Value::Decimal128(b))
        .unwrap_or_else(Decimal128::nan)
}

/// A long as a decimal.
fn long_decimal(n: i128) -> Decimal128 {
    Decimal128::from_parts(n < 0, n.unsigned_abs(), 0).unwrap_or_else(Decimal128::nan)
}

/// The compensated sum the reference server keeps as the non-decimal total of `$sum` and `$avg`:
/// each new number goes in together with the error `lo` that the sum `hi` left out before, and
/// the new `lo` is what that addition lost plus what adding it to `hi` lost. The total is `hi`.
/// A long goes in as its low 32 bits and then the rest, each a double, and an `int` as the one
/// double it is. Measured on 9.0.4 on
/// 15-11-2026 (002 T065): `[1e16, 1, -1e16]` sums to 0 and `[1e16, -1e16, 1]` to 1,
/// `[1, 2^53 + 1]` to 2^53 + 2, and `[0.2, 3e-16, 0.3]` to 0.5000000000000003, which `hi` gives
/// and `hi + lo` does not. And on 04-12-2026, with 120 lists of doubles between 1e-20 and 1e308
/// in `$group` and 72 windows that take numbers out again: `[1e100, 1, 2]` less `1e100` is 0,
/// and with 3 more and 1 less it is 5.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DoubleDouble {
    hi: f64,
    lo: f64,
}

impl DoubleDouble {
    pub(crate) fn add_double(&mut self, x: f64) {
        if !x.is_finite() || !self.hi.is_finite() {
            self.hi += x;
            return;
        }
        let y = x + self.lo;
        let lost_low = self.lo - (y - x);
        let t = self.hi + y;
        let rest = t - self.hi;
        let lost_high = (self.hi - (t - rest)) + (y - rest);
        self.hi = t;
        self.lo = lost_low + lost_high;
    }

    /// Adds integer `n` in two halves that are each a double: its low 32 bits, then the rest
    /// (truncated toward zero, as the reference splits it).
    pub(crate) fn add_long(&mut self, n: i64) {
        const HALF: i64 = 1 << 32;
        let high = n / HALF * HALF;
        self.add_double((n - high) as f64);
        self.add_double(high as f64);
    }

    pub(crate) fn value(self) -> f64 {
        self.hi
    }

    /// The total as an integer when both halves are integers that add up to a long.
    pub(crate) fn long(self) -> Option<i64> {
        let whole = |x: f64| x.is_finite() && x.fract() == 0.0 && x.abs() < 1e30;
        if !whole(self.hi) || !whole(self.lo) {
            return None;
        }
        i64::try_from(self.hi as i128 + self.lo as i128).ok()
    }

    /// The exact total as a decimal: each half's exact value, added.
    pub(crate) fn decimal(self) -> Decimal128 {
        if !self.hi.is_finite() {
            return decimal_math::from_f64_exact(self.hi);
        }
        dec_add(decimal_math::from_f64_exact(self.hi), decimal_math::from_f64_exact(self.lo))
    }
}

/// The running total of `$sum` and `$avg`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Total {
    ints: i128,
    has_long: bool,
    doubles: DoubleDouble,
    has_double: bool,
    /// The plain double sum of every number. No result reads it since `$avg` divides the
    /// compensated total; it stays in the state that travels between nodes ([`Total::to_value`])
    /// so that nodes of the version before read the same layout.
    plain: f64,
    /// The total of the decimals, once one came. The other numbers stay in `ints` and `doubles`
    /// whenever they come and join it when the total is read: the reference sums 0.1, 1, the
    /// decimal 2.5 and 0.2 to 3.800000000000000016653345369377348, and adding each number to
    /// the decimal as it comes ends in 347 (measured on 9.0.4, 04-12-2026, 002 T065).
    decimals: Option<Decimal128>,
    count: u64,
    /// A number came that is not an integer (a fraction, an infinity, a NaN, a decimal).
    inexact: bool,
    /// The sum of the magnitudes of the numbers (or a bound of it): while it stays within 2^53
    /// with only integers, every running total above was exact in any order.
    magnitude: f64,
}

impl Total {
    /// Adds `v` when it is a number.
    pub(crate) fn add(&mut self, v: &Value) {
        match v {
            Value::Int32(n) => {
                self.ints += i128::from(*n);
                // An `int` is one double and goes in as one addition: in two halves the second,
                // a zero, would fold `lo` into `hi` and `[1, 0.2, -1]` would sum to 0.2.
                self.doubles.add_double(f64::from(*n));
            }
            Value::Int64(n) => {
                self.ints += i128::from(*n);
                self.doubles.add_long(*n);
                self.has_long = true;
            }
            Value::Double(x) => {
                self.doubles.add_double(*x);
                self.has_double = true;
            }
            Value::Decimal128(d) => {
                self.decimals = Some(self.decimals.map_or(*d, |total| dec_add(total, *d)));
            }
            _ => return,
        }
        let x = super::values::f64_of(v).unwrap_or(0.0);
        let integral = !matches!(v, Value::Decimal128(_)) && x.is_finite() && x.fract() == 0.0;
        self.inexact |= !integral;
        self.magnitude += x.abs();
        self.plain += x;
        self.count += 1;
    }

    /// 2^53: the integers up to it are doubles, and so are their sums while they stay there.
    const EXACT: f64 = (1u64 << 53) as f64;
    /// The most the high half of a value (`add_long`) can stand above the value, twice.
    const HALVES: f64 = (1u64 << 33) as f64;

    /// Whether it took only integers (doubles included) and no decimal, with every double it
    /// keeps exact.
    fn only_integers(&self) -> bool {
        !self.inexact && self.decimals.is_none() && self.doubles.lo == 0.0
    }

    /// Whether this total is the one of its numbers added in any order (010 FR-034): only
    /// integers whose magnitudes add up to at most 2^53, so that every running total is exact
    /// whichever number comes first.
    pub(crate) fn exact_in_any_order(&self) -> bool {
        self.only_integers() && self.magnitude + Total::HALVES <= Total::EXACT
    }

    /// Takes in `later`, the total of the numbers that came after this one's, when the result is
    /// the one adding them all one at a time gives (010 FR-034): both only integers (doubles
    /// included) whose magnitudes add up to at most 2^53, so that every double either total kept
    /// was exact and so is every running total of the whole. Returns whether it took it; the
    /// caller does not merge otherwise.
    pub(crate) fn merge_exact(&mut self, later: &Total) -> bool {
        if !self.only_integers() || !later.only_integers() {
            return false;
        }
        if self.magnitude + later.magnitude + Total::HALVES > Total::EXACT {
            return false;
        }
        self.ints += later.ints;
        self.has_long |= later.has_long;
        self.doubles.hi += later.doubles.hi;
        self.has_double |= later.has_double;
        self.plain += later.plain;
        self.count += later.count;
        self.magnitude += later.magnitude;
        true
    }

    /// Adds `count` integers whose exact sum is `sum` and whose magnitudes are at most
    /// `max_abs` and add up to `abs_sum` (`long` when one of them is a `long`), when adding them one at a time with
    /// [`Total::add`] would be exact in every double it keeps (010 FR-030): no decimal yet,
    /// integral running doubles, and every partial sum, the high half of each value included,
    /// within 2^53. Then the totals are those of the adds one at a time, with no double rounded.
    /// Returns whether it added them; otherwise the caller adds them one at a time.
    pub(crate) fn add_exact_ints(
        &mut self,
        sum: i128,
        count: u64,
        (max_abs, abs_sum): (u64, u128),
        long: bool,
    ) -> bool {
        // 2^53: the integers up to it are doubles, and so are their sums while they stay there.
        const EXACT: i128 = 1 << 53;
        // The most the high half of a value (`add_long`) can stand above the value.
        const HALF: i128 = 1 << 32;
        let integral = |x: f64| x.is_finite() && x.fract() == 0.0 && x.abs() <= EXACT as f64;
        if self.decimals.is_some() || !integral(self.doubles.hi) || !integral(self.plain) {
            return false;
        }
        let reach = i128::from(count) * i128::from(max_abs);
        let (hi, plain) = (self.doubles.hi as i128, self.plain as i128);
        // The magnitude too, so that it stays the exact sum the adds one at a time give.
        let magnitude = self.magnitude + abs_sum as f64;
        if hi.abs() + reach + HALF > EXACT
            || plain.abs() + reach > EXACT
            || magnitude > EXACT as f64
        {
            return false;
        }
        self.ints += sum;
        // Exact: `sum` and the new totals are integers within 2^53.
        self.doubles.hi += sum as f64;
        self.plain += sum as f64;
        self.has_long |= long;
        self.count += count;
        self.magnitude = magnitude;
        true
    }

    /// The doubles and integers seen so far as a decimal.
    fn non_decimal_as_decimal(&self) -> Decimal128 {
        if self.has_double { self.doubles.decimal() } else { long_decimal(self.ints) }
    }

    /// The whole total as a decimal, once a decimal came.
    fn decimal_total(&self) -> Option<Decimal128> {
        self.decimals.map(|d| dec_add(d, self.non_decimal_as_decimal()))
    }

    /// The total as `$sum` gives it.
    pub(crate) fn sum(&self) -> Value {
        if let Some(d) = self.decimal_total() {
            return Value::Decimal128(d);
        }
        if self.has_double {
            return Value::Double(self.doubles.value());
        }
        match (i32::try_from(self.ints), i64::try_from(self.ints)) {
            (Ok(n), _) if !self.has_long => Value::Int32(n),
            (_, Ok(n)) => Value::Int64(n),
            _ => Value::Double(self.ints as f64),
        }
    }

    /// The average as `$avg` gives it, `null` with no number.
    pub(crate) fn avg(&self) -> Value {
        if self.count == 0 {
            return Value::Null;
        }
        if let Some(d) = self.decimal_total() {
            let n = long_decimal(i128::from(self.count));
            return Value::Decimal128(
                dec_binary(DecOp::Div, &Value::Decimal128(d), &Value::Decimal128(n))
                    .unwrap_or_else(Decimal128::nan),
            );
        }
        // The compensated total `$sum` keeps, divided: the reference averages 1 and the long
        // 2^53 + 1 to 2^52 + 1 exactly, and 0.1, 0.2 and 0.3 to 0.19999999999999998 (measured on
        // 9.0.4, 15-11-2026, as an expression and in `$group`, 002 T065).
        Value::Double(self.doubles.value() / self.count as f64)
    }
}

/// `v` as the value that stands for it when a state travels (010 FR-034): `[]` for none, `[v]`.
pub(crate) fn opt_to_value(v: &Option<Value>) -> Value {
    Value::Array(v.iter().cloned().collect())
}

/// What [`opt_to_value`] gave.
pub(crate) fn opt_from_value(v: &Value) -> Option<Option<Value>> {
    match v {
        Value::Array(a) if a.len() <= 1 => Some(a.first().cloned()),
        _ => None,
    }
}

impl Total {
    /// The total as a value that travels to another node (010 FR-034), every field bit for bit:
    /// the integers in 128 bits, the doubles as they are (a BSON double keeps its bits). A total
    /// with a decimal travels as that whole decimal, with no integers and no doubles: a node of
    /// the version before reads the decimal as the whole total, and no node adds to a total
    /// with a decimal that came from another ([`Total::merge_exact`] takes only integers).
    pub(crate) fn to_value(&self) -> Value {
        let whole = self.decimal_total();
        let (ints, doubles) = match whole {
            Some(_) => (0, DoubleDouble::default()),
            None => (self.ints, self.doubles),
        };
        Value::Array(vec![
            Value::Binary { subtype: 0, bytes: ints.to_le_bytes().to_vec() },
            Value::Boolean(self.has_long),
            Value::Double(doubles.hi),
            Value::Double(doubles.lo),
            Value::Boolean(self.has_double),
            Value::Double(self.plain),
            opt_to_value(&whole.map(Value::Decimal128)),
            Value::Int64(i64::from_le_bytes(self.count.to_le_bytes())),
            Value::Boolean(self.inexact),
            Value::Double(self.magnitude),
        ])
    }

    /// What [`Total::to_value`] gave; `None` for anything else.
    pub(crate) fn from_value(v: &Value) -> Option<Total> {
        let Value::Array(a) = v else { return None };
        let [ints, has_long, hi, lo, has_double, plain, decimals, count, inexact, magnitude] =
            a.as_slice()
        else {
            return None;
        };
        let double = |v: &Value| match v {
            Value::Double(x) => Some(*x),
            _ => None,
        };
        let flag = |v: &Value| match v {
            Value::Boolean(b) => Some(*b),
            _ => None,
        };
        let ints = match ints {
            Value::Binary { subtype: 0, bytes } => {
                i128::from_le_bytes(bytes.as_slice().try_into().ok()?)
            }
            _ => return None,
        };
        let decimals = match opt_from_value(decimals)? {
            None => None,
            Some(Value::Decimal128(d)) => Some(d),
            Some(_) => return None,
        };
        let Value::Int64(count) = count else { return None };
        // A decimal that comes is the whole total: a node of the version before sends the other
        // numbers again in its integers and doubles, which must not count twice.
        let (ints, doubles) = match decimals {
            Some(_) => (0, DoubleDouble::default()),
            None => (ints, DoubleDouble { hi: double(hi)?, lo: double(lo)? }),
        };
        Some(Total {
            ints,
            has_long: flag(has_long)?,
            doubles,
            has_double: flag(has_double)?,
            plain: double(plain)?,
            decimals,
            count: u64::from_le_bytes(count.to_le_bytes()),
            inexact: flag(inexact)?,
            magnitude: double(magnitude)?,
        })
    }
}

/// The running greatest or least value of `$max` and `$min`.
#[derive(Clone, Debug)]
pub(crate) struct Extreme {
    max: bool,
    best: Option<Value>,
}

impl Extreme {
    pub(crate) fn new(max: bool) -> Extreme {
        Extreme { max, best: None }
    }

    /// Takes `v` into account; `keep_last` takes a value equal to the best one as SBE does.
    pub(crate) fn add(
        &mut self,
        v: &Value,
        col: Option<&dyn teseladb_bson::Collator>,
        keep_last: bool,
    ) -> Result<(), MqlError> {
        if matches!(v, Value::Null | Value::Undefined) {
            return Ok(());
        }
        let better = match &self.best {
            None => true,
            Some(b) => {
                let o = order(&Some(v.clone()), &Some(b.clone()), col)?;
                (keep_last && o == Ordering::Equal)
                    || if self.max { o == Ordering::Greater } else { o == Ordering::Less }
            }
        };
        if better {
            self.best = Some(v.clone());
        }
        Ok(())
    }

    pub(crate) fn value(&self) -> Value {
        self.best.clone().unwrap_or(Value::Null)
    }

    /// Takes in `later`, the extreme of the values that came after this one's: its value, as
    /// [`Extreme::add`] takes one, gives what taking them all one at a time gives (the first of
    /// equal values, or the last with `keep_last`), since the order is a total preorder.
    pub(crate) fn merge(
        &mut self,
        later: &Extreme,
        col: Option<&dyn teseladb_bson::Collator>,
        keep_last: bool,
    ) -> Result<(), MqlError> {
        match &later.best {
            Some(v) => self.add(v, col, keep_last),
            None => Ok(()),
        }
    }
}

impl Extreme {
    /// The extreme as a value that travels to another node (010 FR-034).
    pub(crate) fn to_value(&self) -> Value {
        Value::Array(vec![Value::Boolean(self.max), opt_to_value(&self.best)])
    }

    /// What [`Extreme::to_value`] gave; `None` for anything else.
    pub(crate) fn from_value(v: &Value) -> Option<Extreme> {
        match v {
            Value::Array(a) => match a.as_slice() {
                [Value::Boolean(max), best] => {
                    Some(Extreme { max: *max, best: opt_from_value(best)? })
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether it keeps the greatest value (`$max`) rather than the least.
    pub(crate) fn is_max(&self) -> bool {
        self.max
    }

    /// The value it keeps, if any.
    pub(crate) fn best(&self) -> Option<&Value> {
        self.best.as_ref()
    }
}

/// The running standard deviation (Welford's algorithm).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Deviation {
    count: u64,
    mean: f64,
    m2: f64,
}

impl Deviation {
    pub(crate) fn add(&mut self, v: &Value) {
        let x = match v {
            Value::Int32(n) => f64::from(*n),
            Value::Int64(n) => *n as f64,
            Value::Double(x) => *x,
            Value::Decimal128(d) => decimal_to_f64(*d),
            _ => return,
        };
        self.count += 1;
        let delta = x - self.mean;
        self.mean += delta / self.count as f64;
        self.m2 += delta * (x - self.mean);
    }

    /// The deviation of the population, or of a sample with `sample`.
    pub(crate) fn value(&self, sample: bool) -> Value {
        let n = if sample { self.count.saturating_sub(1) } else { self.count };
        if n == 0 {
            return Value::Null;
        }
        Value::Double((self.m2 / n as f64).sqrt())
    }
}

impl Stat {
    /// The operator named `name`.
    pub fn of(name: &str) -> Option<Stat> {
        NAMES.iter().find(|(n, _)| *n == name).map(|(_, a)| *a)
    }

    /// Evaluates the operator.
    pub fn eval(self, args: &[Expr], doc: &Document, scope: &Scope) -> Result<Eval, MqlError> {
        let vals: Vec<Eval> = args.iter().map(|a| a.eval(doc, scope)).collect::<Result<_, _>>()?;
        let items: Vec<Value> = match vals.as_slice() {
            [Some(Value::Array(items))] => items.clone(),
            [one] => one.iter().cloned().collect(),
            // Among several arguments an array is one more value: `$max` and `$min` order it
            // with the rest (`$max: [0, []]` is `[]` on the reference, 9.0.4, 15-11-2026, 002
            // T065), and the others count only numbers.
            many => many.iter().flatten().cloned().collect(),
        };
        Ok(Some(self.over(&items, scope.collator())?))
    }

    /// The operator over `items`.
    fn over(
        self,
        items: &[Value],
        col: Option<&dyn teseladb_bson::Collator>,
    ) -> Result<Value, MqlError> {
        match self {
            Stat::Sum | Stat::Avg => {
                let mut t = Total::default();
                items.iter().for_each(|v| t.add(v));
                Ok(if self == Stat::Sum { t.sum() } else { t.avg() })
            }
            Stat::Max | Stat::Min => {
                let mut e = Extreme::new(self == Stat::Max);
                for v in items {
                    e.add(v, col, false)?;
                }
                Ok(e.value())
            }
            Stat::StdDevPop | Stat::StdDevSamp => {
                let mut d = Deviation::default();
                items.iter().for_each(|v| d.add(v));
                Ok(d.value(self == Stat::StdDevSamp))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use teseladb_bson::Value;

    use super::Total;

    fn total(values: &[Value]) -> Total {
        let mut total = Total::default();
        for v in values {
            total.add(v);
        }
        total
    }

    fn decimal(text: &str) -> Value {
        Value::Decimal128(text.parse().expect("a decimal"))
    }

    /// Measured on the reference (04-12-2026): in two halves the total would be 0.2.
    #[test]
    fn an_int_goes_into_a_total_in_one_addition() {
        let sum = total(&[Value::Int32(1), Value::Double(0.2), Value::Int32(-1)]).sum();

        assert_eq!(sum, Value::Double(0.199_999_999_999_999_96));
    }

    /// Measured on the reference (04-12-2026): adding each number to the decimal as it comes
    /// would end in 347.
    #[test]
    fn a_decimal_total_takes_the_other_numbers_at_the_end() {
        let mixed =
            total(&[Value::Double(0.1), Value::Int32(1), decimal("2.5"), Value::Double(0.2)]);

        assert_eq!(mixed.sum(), decimal("3.800000000000000016653345369377348"));
        assert_eq!(mixed.avg(), decimal("0.950000000000000004163336342344337"));
    }

    #[test]
    fn a_total_with_a_decimal_travels_as_the_whole_total() {
        let mixed =
            total(&[Value::Double(0.1), Value::Int32(1), decimal("2.5"), Value::Double(0.2)]);

        let sent = mixed.to_value();
        let back = Total::from_value(&sent).expect("a total");

        let Value::Array(fields) = &sent else { panic!("an array: {sent:?}") };
        assert_eq!(fields[2], Value::Double(0.0));
        assert_eq!(fields[3], Value::Double(0.0));
        assert_eq!(fields[6], Value::Array(vec![decimal("3.800000000000000016653345369377348")]));
        assert_eq!(back.sum(), mixed.sum());
        assert_eq!(back.avg(), mixed.avg());
    }

    /// A node of the version before sends every number both in its doubles and in its decimal.
    #[test]
    fn a_total_of_the_version_before_reads_its_decimal_as_the_whole_total() {
        let sent = Value::Array(vec![
            Value::Binary { subtype: 0, bytes: 1i128.to_le_bytes().to_vec() },
            Value::Boolean(false),
            Value::Double(1.3),
            Value::Double(-2.775_557_561_562_891_4e-17),
            Value::Boolean(true),
            Value::Double(3.8),
            Value::Array(vec![decimal("3.800000000000000016653345369377347")]),
            Value::Int64(4),
            Value::Boolean(true),
            Value::Double(3.8),
        ]);

        let back = Total::from_value(&sent).expect("a total");

        assert_eq!(back.sum(), decimal("3.800000000000000016653345369377347"));
        assert_eq!(back.avg(), decimal("0.9500000000000000041633363423443368"));
    }

    /// xorshift64*.
    fn draws(mut state: u64) -> impl FnMut() -> u64 {
        move || {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            state.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
    }

    /// A batch of integers added at once gives the totals of the adds one at a time, field by
    /// field, whenever it is taken; near 2^53 and after fractions it is refused.
    #[test]
    fn integers_added_at_once_equal_the_adds_one_at_a_time() {
        let mut next = draws(0x5EED);
        let mut taken = 0;
        for round in 0..4000 {
            let mut before = Total::default();
            for _ in 0..next() % 4 {
                before.add(&match next() % 4 {
                    0 => Value::Double((next() % 9) as f64 / 2.0),
                    1 => Value::Int64((next() >> 12) as i64 - (1 << 51)),
                    2 => Value::Double(1e300),
                    _ => Value::Int32(next() as i32),
                });
            }
            let scale = [1 << 8, 1 << 31, 1 << 46, 1 << 62][round % 4];
            let values: Vec<Value> = (0..1 + next() % 64)
                .map(|_| {
                    let n = (next() % (2 * scale)) as i64 - scale as i64;
                    match i32::try_from(n) {
                        Ok(small) if next().is_multiple_of(2) => Value::Int32(small),
                        _ => Value::Int64(n),
                    }
                })
                .collect();
            let ints: Vec<i64> = values
                .iter()
                .map(|v| match v {
                    Value::Int32(n) => i64::from(*n),
                    Value::Int64(n) => *n,
                    _ => unreachable!("integers"),
                })
                .collect();
            let mut one_by_one = before.clone();
            for v in &values {
                one_by_one.add(v);
            }
            let mut at_once = before;
            let sum = ints.iter().map(|&n| i128::from(n)).sum();
            let max_abs = ints.iter().map(|n| n.unsigned_abs()).max().unwrap_or(0);
            let long = values.iter().any(|v| matches!(v, Value::Int64(_)));
            let abs_sum = ints.iter().map(|n| u128::from(n.unsigned_abs())).sum();
            if at_once.add_exact_ints(sum, values.len() as u64, (max_abs, abs_sum), long) {
                taken += 1;
                assert_eq!(format!("{at_once:?}"), format!("{one_by_one:?}"));
                assert_eq!(format!("{:?}", at_once.sum()), format!("{:?}", one_by_one.sum()));
                assert_eq!(format!("{:?}", at_once.avg()), format!("{:?}", one_by_one.avg()));
            }
        }
        assert!(taken > 1000, "the batches within 2^53 are taken: {taken}");
        let mut big = Total::default();
        big.add(&Value::Int64(1 << 53));
        assert!(!big.add_exact_ints(1, 1, (1, 1), false));
        let mut fraction = Total::default();
        fraction.add(&Value::Double(0.5));
        assert!(!fraction.add_exact_ints(1, 1, (1, 1), false));
    }
}
