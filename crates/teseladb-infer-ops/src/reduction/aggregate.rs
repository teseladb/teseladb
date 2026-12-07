// Origin: 1cbd929b719479ececa729498c90622b1624ebe19218e3b2c79fefb5785116cd
// Origin: d483559a84a6463d55ede09cecefa6048fb9fa59af3d5e2a654066a73535639e
//! The original's aggregators (`ReduceAggregator*` of `reduction_ops.h`), one per reduction (026 T248): each starts
//! from the count of its elements and the first of them, takes `update0` over them when it needs two passes
//! (ReduceLogSumExp, for its maximum) and `update` over them, and gives its value; `aggall` is the value over a whole
//! contiguous run, and the fill of an empty set is what a reduction of no elements gives.
//!
//! ReduceMax and ReduceMin are [`Extremum`] for every element type, ArgMax and ArgMin [`ArgIndex`]; the reductions
//! that accumulate are [`InType`] for a float and [`InDouble`] for an integer, as the original's aggregators work in
//! the float's type and in double for an integer.

use teseladb_infer::tensor::Element;

use super::value::{Float, Integer, Number, Value};

/// A reduction that accumulates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Accumulation {
    L1,
    L2,
    LogSum,
    LogSumExp,
    Mean,
    Prod,
    Sum,
    SumSquare,
}

/// ArgMax (`max`) or ArgMin, with `last` the last index of a tie (`select_last_index`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ArgOp {
    pub(super) max: bool,
    pub(super) last: bool,
}

/// A reduction, by operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Op {
    /// ReduceMax (`max`) or ReduceMin.
    Extreme { max: bool },
    /// ArgMax or ArgMin.
    Arg(ArgOp),
    /// A reduction that accumulates.
    Accumulate(Accumulation),
}

impl Op {
    /// Whether the original runs `update0` over the elements before `update` (`CommonReduce2Loops`).
    pub(super) fn two_passes(self) -> bool {
        self == Op::Accumulate(Accumulation::LogSumExp)
    }
}

/// What a reduction keeps over the elements of one output.
pub(super) trait Aggregate<T: Copy>: Sized {
    /// The reductions it runs.
    type Op: Copy + Send + Sync;
    /// The element type of its output.
    type Output: Element + Send + Sync;

    /// The original's constructor: `n` elements, `init` the first of them.
    fn new(op: Self::Op, n: usize, init: T) -> Self;

    /// The original's `update0`, which only ReduceLogSumExp uses.
    fn update0(&mut self, _v: T) {}

    /// The original's `update`.
    fn update(&mut self, v: T);

    /// The original's `get_value`, or the index ArgMax and ArgMin found.
    fn result(&self) -> Self::Output;

    /// The original's `aggall` over a whole contiguous run of `values`.
    fn aggall(op: Self::Op, values: &[T]) -> Self::Output {
        in_order::<T, Self>(op, values)
    }

    /// The value of an empty set, or `None` where the original refuses one (ArgMax and ArgMin).
    fn empty(op: Self::Op) -> Option<Self::Output>;
}

/// `update` over `values` in their order, from the first of them.
fn in_order<T: Copy, A: Aggregate<T>>(op: A::Op, values: &[T]) -> A::Output {
    let mut agg = A::new(op, values.len(), values[0]);
    for &v in values {
        agg.update(v);
    }
    agg.result()
}

/// ReduceMax or ReduceMin.
pub(super) struct Extremum<T> {
    max: bool,
    value: T,
}

impl<T: Value> Aggregate<T> for Extremum<T> {
    type Op = bool;
    type Output = T;

    fn new(max: bool, _n: usize, init: T) -> Extremum<T> {
        Extremum { max, value: init }
    }

    fn update(&mut self, v: T) {
        if (self.max && v > self.value) || (!self.max && v < self.value) {
            self.value = v;
        }
    }

    fn result(&self) -> T {
        self.value
    }

    fn empty(max: bool) -> Option<T> {
        Some(if max { T::max_empty() } else { T::min_empty() })
    }
}

/// ArgMax or ArgMin.
pub(super) struct ArgIndex<T> {
    op: ArgOp,
    value: T,
    arg: i64,
    index: i64,
}

impl<T: Value> Aggregate<T> for ArgIndex<T> {
    type Op = ArgOp;
    type Output = i64;

    fn new(op: ArgOp, _n: usize, init: T) -> ArgIndex<T> {
        ArgIndex { op, value: init, arg: 0, index: 0 }
    }

    fn update(&mut self, v: T) {
        let better = if self.op.max { v > self.value } else { v < self.value };
        if better || (self.op.last && v == self.value) {
            self.value = v;
            self.arg = self.index;
        }
        self.index += 1;
    }

    fn result(&self) -> i64 {
        self.arg
    }

    fn empty(_op: ArgOp) -> Option<i64> {
        None
    }
}

/// The value of an empty set of a reduction that accumulates.
fn empty_accumulation<T: Number>(op: Accumulation) -> T {
    match op {
        Accumulation::L1
        | Accumulation::L2
        | Accumulation::Mean
        | Accumulation::Sum
        | Accumulation::SumSquare => T::zero(),
        Accumulation::Prod => T::one(),
        Accumulation::LogSum | Accumulation::LogSumExp => T::log_empty(),
    }
}

/// The maximum of `values`, as the original's `aggall` of ReduceLogSumExp takes it.
fn max_of<T: Value>(values: &[T]) -> T {
    values[1..].iter().fold(values[0], |m, &v| if v > m { v } else { m })
}

/// A reduction that accumulates over a float, in its type.
pub(super) struct InType<T> {
    op: Accumulation,
    n: usize,
    accumulator: T,
    max: T,
}

impl<T: Float> Aggregate<T> for InType<T> {
    type Op = Accumulation;
    type Output = T;

    fn new(op: Accumulation, n: usize, init: T) -> InType<T> {
        let accumulator = if op == Accumulation::Prod { T::one() } else { T::zero() };
        let max = if init.is_inf() { T::zero() } else { init };
        InType { op, n, accumulator, max }
    }

    /// ReduceLogSumExp's maximum over the elements that are finite.
    fn update0(&mut self, v: T) {
        if self.op == Accumulation::LogSumExp && !(v.is_inf() || v.is_nan() || v < self.max) {
            self.max = v;
        }
    }

    fn update(&mut self, v: T) {
        let a = self.accumulator;
        self.accumulator = match self.op {
            Accumulation::Sum | Accumulation::Mean | Accumulation::LogSum => a.add(v),
            Accumulation::SumSquare | Accumulation::L2 => a.add(v.mul(v)),
            Accumulation::L1 => a.add(v.abs()),
            Accumulation::Prod => a.mul(v),
            Accumulation::LogSumExp if v != T::max_empty() => a.add(v.sub(self.max).exp()),
            Accumulation::LogSumExp => a,
        };
    }

    fn result(&self) -> T {
        let a = self.accumulator;
        match self.op {
            Accumulation::Mean => a.div_count(self.n),
            Accumulation::L2 => a.sqrt(),
            Accumulation::LogSum => a.ln(),
            Accumulation::LogSumExp if self.max.is_inf() => self.max,
            Accumulation::LogSumExp => a.ln().add(self.max),
            Accumulation::Sum | Accumulation::Prod | Accumulation::SumSquare | Accumulation::L1 => {
                a
            }
        }
    }

    fn aggall(op: Accumulation, values: &[T]) -> T {
        if op != Accumulation::LogSumExp {
            return in_order::<T, Self>(op, values);
        }
        let mut agg = InType::new(op, values.len(), values[0]);
        agg.max = max_of(values);
        if agg.max.is_inf() {
            return agg.max;
        }
        for &v in values {
            agg.update(v);
        }
        agg.result()
    }

    fn empty(op: Accumulation) -> Option<T> {
        Some(empty_accumulation(op))
    }
}

/// A reduction that accumulates over an integer, in double, saturated to the integer's range at the end.
pub(super) struct InDouble<T> {
    op: Accumulation,
    n: usize,
    double: f64,
    compensation: f64,
    max: T,
    max_count: i64,
}

impl<T: Integer> InDouble<T> {
    /// Adds `value` to the double accumulator, with Kahan's compensation for the 64-bit integers.
    fn add_double(&mut self, value: f64) {
        if T::KAHAN {
            let y = value - self.compensation;
            let t = self.double + y;
            self.compensation = (t - self.double) - y;
            self.double = t;
        } else {
            self.double += value;
        }
    }
}

impl<T: Integer> Aggregate<T> for InDouble<T> {
    type Op = Accumulation;
    type Output = T;

    fn new(op: Accumulation, n: usize, init: T) -> InDouble<T> {
        let double = if op == Accumulation::Prod { 1.0 } else { 0.0 };
        InDouble { op, n, double, compensation: 0.0, max: init, max_count: 0 }
    }

    /// ReduceLogSumExp's maximum over the elements (an integer is always finite).
    fn update0(&mut self, v: T) {
        if self.op == Accumulation::LogSumExp && v >= self.max {
            self.max = v;
        }
    }

    fn update(&mut self, v: T) {
        let d = v.to_f64();
        match self.op {
            Accumulation::Sum | Accumulation::Mean | Accumulation::LogSum => self.add_double(d),
            Accumulation::SumSquare | Accumulation::L2 => self.add_double(d * d),
            Accumulation::L1 => self.add_double(d.abs()),
            Accumulation::Prod => self.double *= d,
            Accumulation::LogSumExp => self.max_count += i64::from(v == self.max),
        }
    }

    fn result(&self) -> T {
        match self.op {
            Accumulation::Sum | Accumulation::Prod => T::saturate(self.double),
            Accumulation::Mean => T::saturate(self.double / self.n as f64),
            Accumulation::SumSquare | Accumulation::L1 => T::saturate_up(self.double),
            Accumulation::L2 => T::saturate_up(self.double.sqrt()),
            Accumulation::LogSum if self.double <= 0.0 => T::log_empty(),
            Accumulation::LogSum => T::saturate(self.double.ln()),
            Accumulation::LogSumExp => {
                T::saturate((self.max_count as f64).ln() + self.max.to_f64())
            }
        }
    }

    fn aggall(op: Accumulation, values: &[T]) -> T {
        if op != Accumulation::LogSumExp {
            return in_order::<T, Self>(op, values);
        }
        let mut agg = InDouble::new(op, values.len(), values[0]);
        agg.max = max_of(values);
        agg.max_count = values.iter().filter(|&&v| v == agg.max).count() as i64;
        agg.result()
    }

    fn empty(op: Accumulation) -> Option<T> {
        Some(empty_accumulation(op))
    }
}
