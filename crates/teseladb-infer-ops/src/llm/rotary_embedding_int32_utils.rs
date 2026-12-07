// Origin: 66808b6aa7ce4a89fa97e97be4ceb7387eb7bc28c7c1f2ec700aa89f28f397f8
//! The checked arithmetic of RotaryEmbedding (`rotary_embedding_int32_utils.h`), shared as in the original by the
//! kernel of the standard domain (`llm::rotary_embedding`) and those of the original's own domain
//! (`contrib::encoder::rotary_embedding` and `mrotary_embedding`): each dimension must fit in the original's 32-bit
//! integers and each offset in its `ptrdiff_t`, with its messages.

use teseladb_infer::exec::KernelError;

fn invalid(message: String) -> KernelError {
    KernelError::Invalid(message)
}

/// The original's `NarrowNonNegativeToInt32`: `value` when it is in `[0, i32::MAX]`.
pub(crate) fn narrow(value: usize, name: &str) -> Result<usize, KernelError> {
    if i32::try_from(value).is_err() {
        return Err(invalid(format!("RotaryEmbedding: {name}={value} is out of range for int32")));
    }
    Ok(value)
}

/// The original's `CheckedMulToInt32`.
pub(crate) fn mul_int32(lhs: usize, rhs: usize, name: &str) -> Result<usize, KernelError> {
    let product = lhs as u128 * rhs as u128;
    if product > i32::MAX as u128 {
        return Err(invalid(format!("RotaryEmbedding: {name}={product} overflows int32")));
    }
    Ok(product as usize)
}

/// The original's `CheckedMulToPtrdiff` and `CheckedPtrdiffMulToPtrdiff`.
pub(crate) fn mul_offset(lhs: usize, rhs: usize, name: &str) -> Result<usize, KernelError> {
    lhs.checked_mul(rhs)
        .filter(|&p| isize::try_from(p).is_ok())
        .ok_or_else(|| invalid(format!("RotaryEmbedding: {name} overflows ptrdiff_t")))
}

/// The original's `CheckedAddToPtrdiff`.
pub(crate) fn add_offset(lhs: usize, rhs: usize, name: &str) -> Result<usize, KernelError> {
    lhs.checked_add(rhs)
        .filter(|&p| isize::try_from(p).is_ok())
        .ok_or_else(|| invalid(format!("RotaryEmbedding: {name} overflows ptrdiff_t")))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn message(result: Result<usize, KernelError>) -> String {
        match result {
            Err(KernelError::Invalid(m)) => m,
            other => panic!("expected an invalid-argument error, got {other:?}"),
        }
    }

    #[test]
    fn narrow_keeps_values_up_to_the_int32_maximum() {
        assert_eq!(narrow(i32::MAX as usize, "n").unwrap(), i32::MAX as usize);
        assert_eq!(
            message(narrow(i32::MAX as usize + 1, "num_heads")),
            "RotaryEmbedding: num_heads=2147483648 is out of range for int32"
        );
    }

    #[test]
    fn mul_int32_fails_past_the_int32_maximum() {
        assert_eq!(mul_int32(65_536, 32_767, "x").unwrap(), 2_147_418_112);
        assert_eq!(
            message(mul_int32(65_536, 32_768, "hidden_size")),
            "RotaryEmbedding: hidden_size=2147483648 overflows int32"
        );
    }

    #[test]
    fn offsets_fail_past_the_ptrdiff_maximum() {
        assert_eq!(mul_offset(3, 4, "o").unwrap(), 12);
        assert_eq!(add_offset(3, 4, "o").unwrap(), 7);
        assert_eq!(
            message(mul_offset(usize::MAX / 2 + 1, 1, "offset")),
            "RotaryEmbedding: offset overflows ptrdiff_t"
        );
        assert_eq!(
            message(add_offset(isize::MAX as usize, 1, "offset")),
            "RotaryEmbedding: offset overflows ptrdiff_t"
        );
    }
}
