// Origin: 67e898f19ad57961eed903c74ffce6e972224412ff83b79b9239c36afdc22d1a
// Origin: 96dbd637ea1939156b6f4a7415d68755fb5c07801949a803045468c227f2e576
//! Symbolic dimensions (026 FR-120), from the format's helpers of shape inference: their arithmetic, the broadcast of
//! several shapes, and the merge and unification of an inferred dimension with a declared one.
//!
//! A dimension is fixed, named or unknown ([`Dim`]). The arithmetic keeps a fixed size when the operands are fixed and
//! gives an unknown one otherwise. The broadcast keeps a name when every operand that is not 1 has that name. A merge
//! prefers a size over a name and a declared name over an inferred one, and refuses two different sizes.

use super::{FailureKind, InferenceFailure};
use crate::tensor::Dim;

/// A failure of shape with the original's message, where the original calls `fail_shape_inference`.
pub(crate) fn fail(message: impl Into<String>) -> InferenceFailure {
    InferenceFailure { kind: FailureKind::Shape, message: message.into() }
}

/// A failure of type with the original's message, where the original calls `fail_type_inference`.
pub(crate) fn fail_type(message: impl Into<String>) -> InferenceFailure {
    InferenceFailure { kind: FailureKind::Type, message: message.into() }
}

/// The fixed size of a dimension.
#[must_use]
pub fn value(d: &Dim) -> Option<i64> {
    match d {
        Dim::Value(v) => i64::try_from(*v).ok(),
        Dim::Param(_) | Dim::Unknown => None,
    }
}

/// A dimension of a size; a negative one is unknown.
#[must_use]
pub fn dim(v: i64) -> Dim {
    usize::try_from(v).map_or(Dim::Unknown, Dim::Value)
}

/// The product of two dimensions: fixed when both are.
#[must_use]
pub fn mul(a: &Dim, b: &Dim) -> Dim {
    match (value(a), value(b)) {
        (Some(x), Some(y)) => x.checked_mul(y).map_or(Dim::Unknown, dim),
        (Some(1), None) => b.clone(),
        (None, Some(1)) => a.clone(),
        _ => Dim::Unknown,
    }
}

/// A dimension times a number.
#[must_use]
pub fn mul_int(a: &Dim, b: i64) -> Dim {
    match value(a) {
        Some(x) => x.checked_mul(b).map_or(Dim::Unknown, dim),
        None if b == 1 => a.clone(),
        None => Dim::Unknown,
    }
}

/// A dimension divided by a number, rounding down.
#[must_use]
pub fn div_int(a: &Dim, b: i64) -> Dim {
    match value(a) {
        Some(x) if b != 0 => dim(x.div_euclid(b)),
        None if b == 1 => a.clone(),
        _ => Dim::Unknown,
    }
}

/// A dimension plus a number.
#[must_use]
pub fn add_int(a: &Dim, b: i64) -> Dim {
    match value(a) {
        Some(x) => x.checked_add(b).map_or(Dim::Unknown, dim),
        None if b == 0 => a.clone(),
        None => Dim::Unknown,
    }
}

/// The product of the dimensions from `from` to `upto`, not included.
#[must_use]
pub fn multiply_dims(dims: &[Dim], from: usize, upto: usize) -> Dim {
    dims[from.min(upto)..upto].iter().fold(Dim::Value(1), |acc, d| mul(&acc, d))
}

/// The shape of several shapes broadcast together, aligned on the right.
///
/// # Errors
///
/// Two fixed sizes that are neither equal nor 1.
pub fn broadcast(shapes: &[&[Dim]]) -> Result<Vec<Dim>, InferenceFailure> {
    let rank = shapes.iter().map(|s| s.len()).max().unwrap_or(0);
    let mut out = Vec::with_capacity(rank);
    for i in 0..rank {
        let mut size: i64 = 1;
        let mut symbolic: Option<&Dim> = None;
        let mut symbolic_count = 0;
        for s in shapes {
            let Some(j) = (i + s.len()).checked_sub(rank) else { continue };
            let d = &s[j];
            if let Some(v) = value(d) {
                if v != 1 {
                    if size != v && size != 1 {
                        return Err(fail("Incompatible dimensions"));
                    }
                    size = v;
                }
            } else if symbolic_count == 0 {
                symbolic = Some(d);
                symbolic_count = 1;
            } else if symbolic.is_some_and(|p| param_of(p) != param_of(d)) {
                symbolic_count += 1;
            }
        }
        out.push(match (size, symbolic_count, symbolic) {
            (s, _, _) if s != 1 => dim(s),
            (_, 0, _) => Dim::Value(1),
            (_, 1, Some(d)) => d.clone(),
            _ => Dim::Unknown,
        });
    }
    Ok(out)
}

/// The name of a dimension as the format keeps it: empty for an unknown one.
fn param_of(d: &Dim) -> &str {
    match d {
        Dim::Param(p) => p,
        Dim::Value(_) | Dim::Unknown => "",
    }
}

/// Merges an inferred dimension into a declared one: a size wins over a name, a declared name over an inferred one.
///
/// # Errors
///
/// Two different sizes.
pub fn merge_dim(source: &Dim, target: &mut Dim, index: usize) -> Result<(), InferenceFailure> {
    match (source, &*target) {
        (Dim::Value(s), Dim::Value(t)) if s != t => Err(fail(format!(
            "Can't merge shape info. Both inferred and declared dimension have values but they differ. \
             Inferred={s} Declared={t} Dimension={index}"
        ))),
        (Dim::Value(_), Dim::Value(_)) => Ok(()),
        (Dim::Value(_), _) => {
            *target = source.clone();
            Ok(())
        }
        (Dim::Param(_), Dim::Unknown) => {
            *target = source.clone();
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Merges an inferred shape into a declared one.
///
/// # Errors
///
/// Different ranks, or two different sizes of a dimension.
pub fn merge_shape(source: &[Dim], target: &mut [Dim]) -> Result<(), InferenceFailure> {
    if source.len() != target.len() {
        return Err(fail(format!(
            "Mismatch between number of inferred and declared dimensions. inferred={} declared={}",
            source.len(),
            target.len()
        )));
    }
    for (i, (s, t)) in source.iter().zip(target.iter_mut()).enumerate() {
        merge_dim(s, t, i)?;
    }
    Ok(())
}

/// Unifies a dimension with another: a known size of the source is copied into an unknown target, and two sizes must
/// be equal.
///
/// # Errors
///
/// Two different sizes.
pub fn unify_dim(source: &Dim, target: &mut Dim) -> Result<(), InferenceFailure> {
    match (value(source), value(target)) {
        (Some(s), Some(t)) if s != t => {
            Err(fail(format!("Dimension mismatch in unification between {s} and {t}")))
        }
        (Some(_), None) => {
            *target = source.clone();
            Ok(())
        }
        (None, None) if matches!(target, Dim::Unknown) => {
            *target = source.clone();
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Unifies a dimension with a size.
///
/// # Errors
///
/// A different size.
pub fn unify_value(target: &mut Dim, v: i64) -> Result<(), InferenceFailure> {
    match value(target) {
        Some(t) if t != v => {
            Err(fail(format!("Dimension mismatch in unification between {t} and {v}")))
        }
        Some(_) => Ok(()),
        None => {
            *target = dim(v);
            Ok(())
        }
    }
}
