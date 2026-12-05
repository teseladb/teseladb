// Origin: c51289b2f60967df924f9338a6fd593aa0805e462de331b949942a2859ca19c5
// Origin: bf7f1c26be99e44f662021f7426f400b7936b5f408ce3f2d82d4059db43c13d4
//! EyeLike (026 T244, FR-117), from the original's kernel on the CPU (`eye_like` of `core/providers/cpu/tensor`): a
//! matrix of the shape of its input, zeros with ones on the diagonal `k` (0 by default, above the main one when
//! positive, below it when negative), of the type `dtype` names or, without it, of the input's type. A diagonal past
//! the matrix leaves it all zeros. The types are those the original enables: float, double, uint64, int64 and int32.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor};

use super::{Range, T1, def, shape_of};
use crate::math::binary::num::Num;

/// The type constraint of the output.
const T2: &str = "T2";

const RANGES: &[Range] = &[(9, Some(21)), (22, None)];

/// The element types the original enables for EyeLike.
const TYPES: &[DataType] =
    &[DataType::F32, DataType::F64, DataType::U64, DataType::I64, DataType::I32];

/// The kernel of EyeLike: its diagonal and the type `dtype` names, when given.
struct EyeLike {
    k: i64,
    dtype: Option<DataType>,
}

fn create_eye_like(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let dtype = match info.attribute("dtype") {
        None => None,
        Some(_) => {
            let code = info.attr_int("dtype")?;
            let dtype = i32::try_from(code)
                .ok()
                .and_then(|c| DataType::from_format_code(c).ok())
                .filter(|d| TYPES.contains(d))
                .ok_or_else(|| {
                    KernelError::Invalid(format!("EyeLike : unsupported dtype {code}"))
                })?;
            Some(dtype)
        }
    };
    Ok(Box::new(EyeLike { k: info.attr_int_or("k", 0)?, dtype }))
}

/// Zeros with ones on diagonal `k` of the `rows` x `columns` matrix `output`.
fn fill_diagonal<E: Num>(
    output: &mut Tensor<'static>,
    rows: usize,
    columns: usize,
    k: i64,
) -> Result<(), KernelError> {
    let values = output.as_mut_slice::<E>()?;
    values.fill(E::default());
    // The diagonal starts on row max(-k, 0) and column max(k, 0); one past the matrix leaves it empty.
    let (row, column) = if k >= 0 { (0, k.unsigned_abs()) } else { (k.unsigned_abs(), 0) };
    let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) else {
        return Ok(());
    };
    if row >= rows || column >= columns {
        return Ok(());
    }
    let one = E::from_f64(1.0);
    for i in 0..(rows - row).min(columns - column) {
        values[(row + i) * columns + column + i] = one;
    }
    Ok(())
}

impl OpKernel for EyeLike {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let dims = input.shape().dims().to_vec();
        if dims.len() != 2 {
            return Err(KernelError::Invalid("EyeLike : Input tensor dimension is not 2".into()));
        }
        let dtype = self.dtype.unwrap_or(input.dtype());
        if ctx.output_type(0).is_some_and(|t| t != dtype) {
            return Err(KernelError::Invalid(format!(
                "EyeLike : the output is {:?} and the operator gives {dtype}",
                ctx.output_type(0)
            )));
        }
        let output = ctx.required_output(0, shape_of(&dims)?)?;
        let (rows, columns, k) = (dims[0], dims[1], self.k);
        match dtype {
            DataType::F32 => fill_diagonal::<f32>(output, rows, columns, k),
            DataType::F64 => fill_diagonal::<f64>(output, rows, columns, k),
            DataType::U64 => fill_diagonal::<u64>(output, rows, columns, k),
            DataType::I64 => fill_diagonal::<i64>(output, rows, columns, k),
            DataType::I32 => fill_diagonal::<i32>(output, rows, columns, k),
            other => Err(KernelError::Invalid(format!("EyeLike : unsupported type {other}"))),
        }
    }
}

/// Registers the kernels of EyeLike.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        registry.register(def("EyeLike", range, &[(T1, TYPES), (T2, TYPES)]), create_eye_like)?;
    }
    Ok(())
}
