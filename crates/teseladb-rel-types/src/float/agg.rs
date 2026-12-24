//! Translated from utils/adt/float.c of the reference (see NOTICE): averages, deviations, covariances and regressions,
//! summed as Youngs and Cramer do. Their states are arrays of `double precision`.

use teseladb_rel_core::ids::pg_type::FLOAT8OID;
use teseladb_rel_core::{Datum, FnCall, FnTable, SqlError, SqlResult};

use super::{add, overflow};
use crate::support::{Arg, Ret, get, ok};
use crate::vector;

fn read<const N: usize>(call: &FnCall<'_>, n: usize, caller: &str) -> SqlResult<[f64; N]> {
    let state: &Datum = get(call.args, n)?;
    let values = vector::values::<f64>(state, FLOAT8OID).ok();
    values
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| SqlError::internal(format!("{caller}: expected {N}-element float8 array")))
}

fn write(state: &[f64]) -> Ret {
    ok(vector::array(FLOAT8OID, state.to_vec())?)
}

fn accumulate<T: Into<f64> + for<'a> Arg<'a>>(call: &FnCall<'_>, caller: &str) -> Ret {
    let [old_n, old_sum, mut squares] = read::<3>(call, 0, caller)?;
    let value: f64 = get::<T>(call.args, 1)?.into();
    let (n, sum) = (old_n + 1.0, old_sum + value);
    if old_n > 0.0 {
        let gap = value * n - sum;
        squares += gap * gap / (n * old_n);
        if sum.is_infinite() || squares.is_infinite() {
            if !old_sum.is_infinite() && !value.is_infinite() {
                return Err(overflow());
            }
            squares = f64::NAN;
        }
    } else if !value.is_finite() {
        squares = f64::NAN;
    }
    write(&[n, sum, squares])
}

fn combine(call: &FnCall<'_>) -> Ret {
    let a @ [n1, sum1, squares1] = read::<3>(call, 0, "float8_combine")?;
    let b @ [n2, sum2, squares2] = read::<3>(call, 1, "float8_combine")?;
    if n1 == 0.0 {
        return write(&b);
    }
    if n2 == 0.0 {
        return write(&a);
    }
    let (n, sum) = (n1 + n2, add(sum1, sum2)?);
    let gap = sum1 / n1 - sum2 / n2;
    let squares = squares1 + squares2 + n1 * n2 * gap * gap / n;
    if squares.is_infinite() && !squares1.is_infinite() && !squares2.is_infinite() {
        return Err(overflow());
    }
    write(&[n, sum, squares])
}

/// The state of the functions of two variables. `common` is the value of a variable while it has always been the same, so
/// that its squares are exactly zero.
#[derive(Clone, Copy)]
struct Pairs {
    n: f64,
    x: f64,
    xx: f64,
    y: f64,
    yy: f64,
    xy: f64,
    common_x: f64,
    common_y: f64,
}

impl Pairs {
    fn read(call: &FnCall<'_>, at: usize, caller: &str) -> SqlResult<Pairs> {
        let [n, x, xx, y, yy, xy, common_x, common_y] = read::<8>(call, at, caller)?;
        Ok(Pairs { n, x, xx, y, yy, xy, common_x, common_y })
    }

    fn write(&self) -> Ret {
        let Pairs { n, x, xx, y, yy, xy, common_x, common_y } = *self;
        write(&[n, x, xx, y, yy, xy, common_x, common_y])
    }

    /// Fails if a sum overflowed with sums that were finite, and leaves the squares of infinities as not a number.
    fn checked(mut self, x_was_infinite: bool, y_was_infinite: bool) -> SqlResult<Pairs> {
        let x = (self.x.is_infinite() || self.xx.is_infinite()) && !x_was_infinite;
        let y = (self.y.is_infinite() || self.yy.is_infinite()) && !y_was_infinite;
        let xy = self.xy.is_infinite() && !x_was_infinite && !y_was_infinite;
        if x || y || xy {
            return Err(overflow());
        }
        for sum in [&mut self.xx, &mut self.yy, &mut self.xy] {
            if sum.is_infinite() {
                *sum = f64::NAN;
            }
        }
        Ok(self)
    }

    fn add(&self, y: f64, x: f64) -> SqlResult<Pairs> {
        let mut new = Pairs { n: self.n + 1.0, x: self.x + x, y: self.y + y, ..*self };
        if self.n <= 0.0 {
            if !x.is_finite() {
                (new.xx, new.xy) = (f64::NAN, f64::NAN);
            }
            if !y.is_finite() {
                (new.yy, new.xy) = (f64::NAN, f64::NAN);
            }
            (new.common_x, new.common_y) = (x, y);
            return Ok(new);
        }
        if x != self.common_x {
            new.common_x = f64::NAN;
        }
        if y != self.common_y {
            new.common_y = f64::NAN;
        }
        let (gap_x, gap_y) = (x * new.n - new.x, y * new.n - new.y);
        let scale = 1.0 / (new.n * self.n);
        if new.common_x.is_nan() {
            new.xx += gap_x * gap_x * scale;
        }
        if new.common_y.is_nan() {
            new.yy += gap_y * gap_y * scale;
        }
        if new.common_x.is_nan() && new.common_y.is_nan() {
            new.xy += gap_x * gap_y * scale;
        } else if !x.is_finite() || !y.is_finite() {
            new.xy = f64::NAN;
        }
        new.checked(
            self.x.is_infinite() || x.is_infinite(),
            self.y.is_infinite() || y.is_infinite(),
        )
    }

    fn combine(&self, other: &Pairs) -> SqlResult<Pairs> {
        if self.n == 0.0 {
            return Ok(*other);
        }
        if other.n == 0.0 {
            return Ok(*self);
        }
        let common = |a: f64, b: f64| if a == b { a } else { f64::NAN };
        let mut new = Pairs {
            n: self.n + other.n,
            x: self.x + other.x,
            y: self.y + other.y,
            xx: self.xx + other.xx,
            yy: self.yy + other.yy,
            xy: self.xy + other.xy,
            common_x: common(self.common_x, other.common_x),
            common_y: common(self.common_y, other.common_y),
        };
        let gap_x = self.x / self.n - other.x / other.n;
        let gap_y = self.y / self.n - other.y / other.n;
        let times = self.n * other.n;
        if new.common_x.is_nan() {
            new.xx += times * gap_x * gap_x / new.n;
        }
        if new.common_y.is_nan() {
            new.yy += times * gap_y * gap_y / new.n;
        }
        if new.common_x.is_nan() && new.common_y.is_nan() {
            new.xy += times * gap_x * gap_y / new.n;
        } else if !new.x.is_finite() || !new.y.is_finite() {
            new.xy = f64::NAN;
        }
        new.checked(
            self.x.is_infinite() || other.x.is_infinite(),
            self.y.is_infinite() || other.y.is_infinite(),
        )
    }

    fn correlation(&self) -> Option<f64> {
        if self.xx == 0.0 || self.yy == 0.0 {
            return None;
        }
        let product = self.xx * self.yy;
        let root = if product == 0.0 || product.is_infinite() {
            self.xx.sqrt() * self.yy.sqrt()
        } else {
            product.sqrt()
        };
        // Rounding can take it a little past one.
        Some((self.xy / root).clamp(-1.0, 1.0))
    }

    fn r2(&self) -> Option<f64> {
        if self.xx == 0.0 {
            return None;
        }
        if self.yy == 0.0 {
            return Some(1.0);
        }
        let (above, below) = (self.xy * self.xy, self.xx * self.yy);
        let bad = |v: f64| v == 0.0 || v.is_infinite();
        let result = if bad(above) || bad(below) {
            let root = self.xy / (self.xx.sqrt() * self.yy.sqrt());
            root * root
        } else {
            above / below
        };
        Some(if result > 1.0 { 1.0 } else { result })
    }

    fn intercept(&self) -> Option<f64> {
        if self.xx == 0.0 {
            return None;
        }
        let mut rise = self.x * self.xy / self.xx;
        let all_finite = self.x.is_finite() && self.xy.is_finite() && self.xx.is_finite();
        if (rise == 0.0 || rise.is_infinite()) && all_finite {
            // The product went out of range: their mantissas and exponents apart.
            let ((x, nx), (xy, nxy), (xx, nxx)) = (split(self.x), split(self.xy), split(self.xx));
            let exponent = nx + nxy - nxx;
            let step = exponent.clamp(-1000, 1000);
            rise = x * xy / xx * 2f64.powi(step) * 2f64.powi(exponent - step);
        }
        Some((self.y - rise) / self.n)
    }
}

/// A finite number as one between a half and one and a power of two.
fn split(value: f64) -> (f64, i32) {
    if value == 0.0 {
        return (value, 0);
    }
    let biased = |v: f64| ((v.to_bits() >> 52) & 0x7ff) as i32;
    let (value, less) = if biased(value) == 0 { (value * 2f64.powi(64), 64) } else { (value, 0) };
    let mantissa = f64::from_bits(value.to_bits() & !(0x7ff << 52) | (1022 << 52));
    (mantissa, biased(value) - 1022 - less)
}

/// Registers the functions.
pub(super) fn register(table: &mut FnTable) {
    /// A function of the first state, null with fewer rows than these.
    macro_rules! of_one {
        ($name:literal, $least:literal, |$n:ident, $sum:ident, $squares:ident| $result:expr) => {
            ($name, |_, c| {
                let [$n, $sum, $squares] = read::<3>(c, 0, $name)?;
                let _ = ($sum, $squares);
                if $n < $least { Ok(None) } else { ok($result) }
            })
        };
    }
    /// A function of the state of two variables, null without rows.
    macro_rules! of_two {
        ($name:literal, $least:literal, |$p:ident| $result:expr) => {
            ($name, |_, c| {
                let $p = Pairs::read(c, 0, $name)?;
                if $p.n < $least { Ok(None) } else { Ok($result.map(Datum::from)) }
            })
        };
    }
    table.add(&[
        ("float4_accum", |_, c| accumulate::<f32>(c, "float4_accum")),
        ("float8_accum", |_, c| accumulate::<f64>(c, "float8_accum")),
        ("float8_combine", |_, c| combine(c)),
        of_one!("float8_avg", 1.0, |n, sum, squares| sum / n),
        of_one!("float8_var_pop", 1.0, |n, sum, squares| squares / n),
        of_one!("float8_var_samp", 2.0, |n, sum, squares| squares / (n - 1.0)),
        of_one!("float8_stddev_pop", 1.0, |n, sum, squares| (squares / n).sqrt()),
        of_one!("float8_stddev_samp", 2.0, |n, sum, squares| (squares / (n - 1.0)).sqrt()),
        ("float8_regr_accum", |_, c| {
            let state = Pairs::read(c, 0, "float8_regr_accum")?;
            state.add(get(c.args, 1)?, get(c.args, 2)?)?.write()
        }),
        ("float8_regr_combine", |_, c| {
            let state = Pairs::read(c, 0, "float8_regr_combine")?;
            state.combine(&Pairs::read(c, 1, "float8_regr_combine")?)?.write()
        }),
        of_two!("float8_regr_sxx", 1.0, |p| Some(p.xx)),
        of_two!("float8_regr_syy", 1.0, |p| Some(p.yy)),
        of_two!("float8_regr_sxy", 1.0, |p| Some(p.xy)),
        of_two!("float8_regr_avgx", 1.0, |p| {
            Some(if p.common_x.is_nan() { p.x / p.n } else { p.common_x })
        }),
        of_two!("float8_regr_avgy", 1.0, |p| {
            Some(if p.common_y.is_nan() { p.y / p.n } else { p.common_y })
        }),
        of_two!("float8_covar_pop", 1.0, |p| Some(p.xy / p.n)),
        of_two!("float8_covar_samp", 2.0, |p| Some(p.xy / (p.n - 1.0))),
        of_two!("float8_corr", 1.0, |p| p.correlation()),
        of_two!("float8_regr_r2", 1.0, |p| p.r2()),
        of_two!("float8_regr_slope", 1.0, |p| (p.xx != 0.0).then(|| p.xy / p.xx)),
        of_two!("float8_regr_intercept", 1.0, |p| p.intercept()),
    ]);
}
