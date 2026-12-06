//! What the quantization kernels share (026 T260): the original's `IsScalarOr1ElementVector`, the bytes of an 8-bit
//! tensor as the original's `DataRaw` reads them, the definitions of the kernels and the checks of the quantization
//! parameters of a matrix `B` (`IsBQuantParamSupported` of `matmul_integer_base.h` and the offsets of
//! `MatMulComputeHelper` for them).

use std::borrow::Cow;

use teseladb_infer::exec::{KernelDef, KernelError};
use teseladb_infer::tensor::{DataType, Tensor, TensorShape};

/// A kernel error with the original's reason.
pub(crate) fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The original's `IsScalarOr1ElementVector`: a scalar or a 1-D tensor of one value.
pub(crate) fn is_scalar_or_1_element_vector(t: &Tensor<'_>) -> bool {
    let dims = t.shape().dims();
    dims.is_empty() || (dims.len() == 1 && dims[0] == 1)
}

/// The bytes of a tensor of `u8` or `i8`, each `i8` as its two's complement byte (the original reads both through
/// `DataRaw`).
pub(crate) fn bytes<'t>(t: &'t Tensor<'_>) -> Result<Cow<'t, [u8]>, KernelError> {
    // A weight of the file is borrowed: its bytes are those of its elements, one per element.
    if let Some(raw) = t.borrowed_bytes()
        && matches!(t.dtype(), DataType::U8 | DataType::I8)
    {
        return Ok(Cow::Borrowed(raw));
    }
    match t.dtype() {
        DataType::U8 => Ok(Cow::Borrowed(t.as_slice::<u8>()?)),
        DataType::I8 => Ok(Cow::Owned(t.as_slice::<i8>()?.iter().map(|&v| v as u8).collect())),
        other => Err(invalid(format!("an 8-bit tensor was expected, not {other:?}"))),
    }
}

/// The first byte of a tensor of `u8` or `i8` (the original's `*static_cast<const uint8_t*>(t->DataRaw())`).
pub(crate) fn first_byte(t: &Tensor<'_>) -> Result<u8, KernelError> {
    bytes(t)?.first().copied().ok_or_else(|| invalid("a quantization parameter has no value"))
}

/// The definition of a kernel of `op` for `range`, with its type constraints.
pub(crate) fn def(
    op: &'static str,
    range: (i64, Option<i64>),
    constraints: &[(&'static str, &[DataType])],
) -> KernelDef {
    let builder = KernelDef::builder(op);
    let mut builder = match range {
        (start, Some(end)) => builder.since_versions(start, end),
        (start, None) => builder.since_version(start),
    };
    for &(name, types) in constraints {
        builder = builder.type_constraint(name, types);
    }
    builder.build()
}

/// The original's `IsBQuantParamSupported`: a scale or zero point of `B` that is a scalar, one value, one value per
/// column of a matrix, or of `B`'s rank with 1 in its second to last dimension and `B`'s dimensions elsewhere.
pub(crate) fn is_b_quant_param_supported(param: &TensorShape, b: &TensorShape) -> bool {
    let (p, d) = (param.dims(), b.dims());
    if p.is_empty() || (p.len() == 1 && p[0] == 1) {
        return true;
    }
    if p.len() == 1 && d.len() == 2 && p[0] == d[1] {
        return true;
    }
    if p.len() != d.len() || p.len() <= 1 || p[p.len() - 2] != 1 {
        return false;
    }
    (0..p.len()).all(|r| r == p.len() - 2 || p[r] == d[r])
}

/// The offsets of a per-column quantization parameter of a batched `B` for each product, as the original's
/// `MatMulComputeHelper::Compute` with the parameter's shape: the offset of the product's `B` over `K` when the
/// parameter has more than one dimension, else 0.
pub(crate) fn quant_param_offsets(
    param: &TensorShape,
    b: &TensorShape,
    right_offsets: &[usize],
    k: usize,
) -> Result<Vec<usize>, KernelError> {
    if param.rank() <= 1 || k == 0 {
        return Ok(vec![0; right_offsets.len()]);
    }
    let size = |s: &TensorShape| s.dims().iter().product::<usize>();
    if param.rank() != b.rank() || size(param) * k != size(b) {
        return Err(invalid(
            "Per-column quantization parameter of batched matrix should have same dimension as the matrix,and its \
             size by K should be equal to the matrix's size.",
        ));
    }
    Ok(right_offsets.iter().map(|&o| o / k).collect())
}
