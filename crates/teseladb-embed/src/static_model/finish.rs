//! From the integer accumulators to the float32 vector, steps 3 to 5 of `contracts/static-model.md` (026 FR-025,
//! FR-026).
//!
//! Normalized: `s = Σ acc[d]²` in f64, adding in increasing `d`, each square rounded before it is added (Rust never
//! fuses a multiplication and an addition unless `mul_add` asks for it); no vector if `s` is 0; `norm = √s`; and
//! `out[d] = acc[d] / norm` in f64, rounded to float32. The mean is not computed: the normalization cancels it.
//!
//! Not normalized: `out[d] = acc[d] / (Σ weights × scale)` in f64, rounded to float32, which is the mean of the
//! dequantized rows; no vector if the weights add up to 0.
//!
//! Only the operations whose result IEEE 754 fixes run here: the conversion of an i32 or a float32 to f64 (exact),
//! multiplication, addition, division, the conversion of f64 to float32 (rounded to the nearest, ties to even) and the
//! square root. `f64::sqrt` is allowed because IEEE 754 requires it to be correctly rounded, like the division, and
//! Rust lowers it to the instruction of each CPU (`fsqrt` on AArch64, `sqrtsd` on x86_64), which is. No function of
//! the math library whose last bit may differ between platforms (`powf`, `exp`, `ln`, `hypot`) is used.

use super::StaticTableView;
use super::pool::Pool;

/// The vector of a model that normalizes, or `None` if the sum has norm zero.
#[must_use]
pub fn normalized(acc: &[i32]) -> Option<Vec<f32>> {
    let norm = norm(acc)?;
    Some(acc.iter().map(|&a| (f64::from(a) / norm) as f32).collect())
}

/// The vector of a model that does not normalize, or `None` if the weights add up to 0.
#[must_use]
pub fn unnormalized(acc: &[i32], weight_sum: u32, scale: f32) -> Option<Vec<f32>> {
    if weight_sum == 0 {
        return None;
    }
    let divisor = f64::from(weight_sum) * f64::from(scale);
    Some(acc.iter().map(|&a| (f64::from(a) / divisor) as f32).collect())
}

/// The vector of the tokens of the pool as the model asks, or `None` for a text without tokens.
#[must_use]
pub fn finish(pool: &Pool, table: &StaticTableView<'_>) -> Option<Vec<f32>> {
    let mut out = Vec::new();
    finish_into(pool, table, &mut out).then_some(out)
}

/// [`finish`] into `out`, which it clears first and reuses: false, and `out` empty, when the text has no vector.
pub fn finish_into(pool: &Pool, table: &StaticTableView<'_>, out: &mut Vec<f32>) -> bool {
    out.clear();
    if pool.tokens() == 0 {
        return false;
    }
    let acc = pool.accumulators();
    if table.normalize() {
        let Some(norm) = norm(acc) else {
            return false;
        };
        out.extend(acc.iter().map(|&a| (f64::from(a) / norm) as f32));
    } else {
        if pool.weight_sum() == 0 {
            return false;
        }
        let divisor = f64::from(pool.weight_sum()) * f64::from(table.scale());
        out.extend(acc.iter().map(|&a| (f64::from(a) / divisor) as f32));
    }
    true
}

/// `√(Σ acc[d]²)` in the order of step 3, or `None` when the sum is 0.
fn norm(acc: &[i32]) -> Option<f64> {
    let mut s = 0.0f64;
    for &a in acc {
        let wide = f64::from(a);
        let square = wide * wide;
        s += square;
    }
    (s != 0.0).then(|| s.sqrt())
}
