// Origin: 1cbd929b719479ececa729498c90622b1624ebe19218e3b2c79fefb5785116cd
// Origin: d483559a84a6463d55ede09cecefa6048fb9fa59af3d5e2a654066a73535639e
//! The original's aggregators (`ReduceAggregator*` of `reduction_ops.h`), one per reduction (026 T248): each starts
//! from the count of its elements and the first of them, takes `update0` over them when it needs two passes
//! (ReduceLogSumExp, for its maximum) and `update` over them, and gives its value; `aggall` is the value over a whole
//! contiguous run, and the fill of an empty set is what a reduction of no elements gives.

use super::value::Value;

/// A reduction, by operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Op {
    L1,
    L2,
    LogSum,
    LogSumExp,
    Max,
    Mean,
    Min,
    Prod,
    Sum,
    SumSquare,
    ArgMax { last: bool },
    ArgMin { last: bool },
}

impl Op {
    /// Whether the original runs `update0` over the elements before `update` (`CommonReduce2Loops`).
    pub(super) fn two_passes(self) -> bool {
        self == Op::LogSumExp
    }

    /// The value of an empty set, or `None` where the original refuses one (ArgMax and ArgMin).
    pub(super) fn empty<T: Value>(self) -> Option<T> {
        Some(match self {
            Op::L1 | Op::L2 | Op::Mean | Op::Sum | Op::SumSquare => T::zero(),
            Op::Prod => T::one(),
            Op::Max => T::max_empty(),
            Op::Min => T::min_empty(),
            Op::LogSum | Op::LogSumExp => T::log_empty(),
            Op::ArgMax { .. } | Op::ArgMin { .. } => return None,
        })
    }
}

/// The state of one aggregator.
pub(super) struct Aggregator<T: Value> {
    op: Op,
    n: usize,
    accumulator: T,
    double: f64,
    compensation: f64,
    max: T,
    max_count: i64,
    arg: i64,
    index: i64,
}

impl<T: Value> Aggregator<T> {
    /// The original's constructor: `n` elements, `init` the first of them.
    pub(super) fn new(op: Op, n: usize, init: T) -> Aggregator<T> {
        let accumulator = match op {
            Op::Max | Op::Min | Op::ArgMax { .. } | Op::ArgMin { .. } => init,
            Op::Prod => T::one(),
            _ => T::zero(),
        };
        let max = if init.is_inf() { T::zero() } else { init };
        let double = if op == Op::Prod { 1.0 } else { 0.0 };
        Aggregator {
            op,
            n,
            accumulator,
            double,
            compensation: 0.0,
            max,
            max_count: 0,
            arg: 0,
            index: 0,
        }
    }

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

    /// The original's `update0`: ReduceLogSumExp's maximum over the elements that are finite.
    pub(super) fn update0(&mut self, v: T) {
        if self.op == Op::LogSumExp && !(v.is_inf() || v.is_nan() || v < self.max) {
            self.max = v;
        }
    }

    /// The original's `update`.
    pub(super) fn update(&mut self, v: T) {
        match self.op {
            Op::Sum | Op::Mean | Op::LogSum => {
                if T::INTEGRAL {
                    self.add_double(v.to_f64());
                } else {
                    self.accumulator = self.accumulator.add(v);
                }
            }
            Op::SumSquare | Op::L2 => {
                if T::INTEGRAL {
                    let d = v.to_f64();
                    self.add_double(d * d);
                } else {
                    self.accumulator = self.accumulator.add(v.mul(v));
                }
            }
            Op::L1 => {
                if T::INTEGRAL {
                    self.add_double(v.to_f64().abs());
                } else {
                    self.accumulator = self.accumulator.add(v.abs());
                }
            }
            Op::Prod => {
                if T::INTEGRAL {
                    self.double *= v.to_f64();
                } else {
                    self.accumulator = self.accumulator.mul(v);
                }
            }
            Op::Max => {
                if v > self.accumulator {
                    self.accumulator = v;
                }
            }
            Op::Min => {
                if v < self.accumulator {
                    self.accumulator = v;
                }
            }
            Op::LogSumExp => {
                if T::INTEGRAL {
                    if v == self.max {
                        self.max_count += 1;
                    }
                } else if v != T::max_empty() {
                    self.accumulator = self.accumulator.add(v.sub(self.max).exp());
                }
            }
            Op::ArgMax { last } => {
                if v > self.accumulator || (last && v == self.accumulator) {
                    self.accumulator = v;
                    self.arg = self.index;
                }
                self.index += 1;
            }
            Op::ArgMin { last } => {
                if v < self.accumulator || (last && v == self.accumulator) {
                    self.accumulator = v;
                    self.arg = self.index;
                }
                self.index += 1;
            }
        }
    }

    /// The original's `get_value`, for every reduction but ArgMax and ArgMin.
    pub(super) fn value(&self) -> T {
        let integral = T::INTEGRAL;
        match self.op {
            Op::Sum | Op::Prod if integral => T::saturate(self.double),
            Op::Mean if integral => T::saturate(self.double / self.n as f64),
            Op::Mean => self.accumulator.div_count(self.n),
            Op::SumSquare | Op::L1 if integral => T::saturate_up(self.double),
            Op::L2 if integral => T::saturate_up(self.double.sqrt()),
            Op::L2 => self.accumulator.sqrt(),
            Op::LogSum if integral => {
                if self.double <= 0.0 {
                    T::log_empty()
                } else {
                    T::saturate(self.double.ln())
                }
            }
            Op::LogSum => self.accumulator.ln(),
            Op::LogSumExp if integral => {
                T::saturate((self.max_count as f64).ln() + self.max.to_f64())
            }
            Op::LogSumExp => {
                if self.max.is_inf() {
                    self.max
                } else {
                    self.accumulator.ln().add(self.max)
                }
            }
            _ => self.accumulator,
        }
    }

    /// The index ArgMax or ArgMin found.
    pub(super) fn arg(&self) -> i64 {
        self.arg
    }

    /// The original's `aggall` over a whole contiguous run of `values`, for every reduction but ArgMax and ArgMin.
    pub(super) fn aggall(op: Op, values: &[T]) -> T {
        let mut agg = Aggregator::new(op, values.len(), values[0]);
        if op == Op::LogSumExp {
            agg.max = values[1..].iter().fold(values[0], |m, &v| if v > m { v } else { m });
            if T::INTEGRAL {
                agg.max_count = values.iter().filter(|&&v| v == agg.max).count() as i64;
                return agg.value();
            }
            if agg.max.is_inf() {
                return agg.max;
            }
        }
        for &v in values {
            agg.update(v);
        }
        agg.value()
    }
}
