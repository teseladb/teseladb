// Origin: 3d579b36e320ee3c226eef5a21af6f6c32e9bd03d8cf644a4cce8997b9169deb
// Origin: aefda6e4cb68bd9d9475a3323021e3ced65b6d274ec3c7adb11385da5739ffd3
//! Tile (026 T244, FR-117), from the original's kernel on the CPU (`tile` of `core/providers/cpu/tensor`): its input
//! repeated `repeats[axis]` times along each axis, `repeats` a vector of int64 as long as the input's rank. A negative
//! repeat is refused, and so is an output past 4 GiB, checked axis by axis without overflowing as the original checks
//! it. Each output element is the input element of its index taken modulo the input's dimensions. The types are those
//! of the original's registration but strings: float, double, the integers of 8 to 64 bits and bool.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{Range, T, T1, def, shape_of};

const RANGES: &[Range] = &[(6, Some(12)), (13, None)];

/// The original's bound on the bytes of the output, 4 GiB.
const MAX_OUTPUT_BYTES: i64 = 4 * 1024 * 1024 * 1024;

/// The kernel of Tile.
struct Tile;

fn create_tile(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Tile))
}

/// The output dimensions of `dims` repeated by `repeats`, within the original's bound for elements of `size` bytes.
fn output_dims(dims: &[usize], repeats: &[i64], size: usize) -> Result<Vec<usize>, KernelError> {
    let exceeds = || {
        KernelError::Invalid(format!(
            "Tile output tensor would require more than {MAX_OUTPUT_BYTES} bytes, which exceeds the supported \
             maximum of {MAX_OUTPUT_BYTES} bytes."
        ))
    };
    let max_elements = MAX_OUTPUT_BYTES / i64::try_from(size).map_err(|_| exceeds())?;
    let mut total: i64 = 1;
    let mut out = Vec::with_capacity(dims.len());
    for (&input_dim, &r) in dims.iter().zip(repeats) {
        if r < 0 {
            return Err(KernelError::Invalid(format!(
                "Tile repeat value must be non-negative, got: {r}"
            )));
        }
        let input_dim = i64::try_from(input_dim).map_err(|_| exceeds())?;
        let dim = if input_dim == 0 || r == 0 {
            0
        } else if input_dim > max_elements / r {
            return Err(exceeds());
        } else {
            input_dim * r
        };
        if dim > 0 && total > max_elements / dim {
            return Err(exceeds());
        }
        total *= dim;
        // Within max_elements, so within usize.
        out.push(dim as usize);
    }
    Ok(out)
}

/// Each element of `y` (of `out` dimensions) the element of `x` (of `dims`) of its index modulo `dims`.
fn tile<E: Element>(
    x: &Tensor<'_>,
    dims: &[usize],
    y: &mut Tensor<'static>,
    out: &[usize],
) -> Result<(), KernelError> {
    let (x, y) = (x.as_slice::<E>()?, y.as_mut_slice::<E>()?);
    let rank = dims.len();
    let mut strides = vec![1; rank];
    for k in (0..rank.saturating_sub(1)).rev() {
        strides[k] = strides[k + 1] * dims[k + 1];
    }
    let mut index = vec![0; rank];
    for value in y.iter_mut() {
        let from: usize = (0..rank).map(|k| index[k] % dims[k] * strides[k]).sum();
        *value = x[from];
        for k in (0..rank).rev() {
            index[k] += 1;
            if index[k] < out[k] {
                break;
            }
            index[k] = 0;
        }
    }
    Ok(())
}

impl OpKernel for Tile {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let repeats = ctx.required_input(1)?;
        if repeats.shape().rank() != 1 {
            return Err(KernelError::Invalid("'repeat' input tensor must be 1 dimensional".into()));
        }
        let dims = x.shape().dims().to_vec();
        if repeats.len() != dims.len() {
            return Err(KernelError::Invalid(
                "'repeat' input tensor must have the same length as the 'input' tensor".into(),
            ));
        }
        let dtype = x.dtype();
        let out = output_dims(&dims, repeats.as_slice::<i64>()?, dtype.size())?;
        let y = ctx.required_output(0, shape_of(&out)?)?;
        with_element!(dtype, E => tile::<E>(x, &dims, y, &out))
    }
}

/// Registers the kernels of Tile.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let int64: &[DataType] = &[DataType::I64];
    for &range in RANGES {
        registry.register(def("Tile", range, &[(T, &DataType::ALL), (T1, int64)]), create_tile)?;
    }
    Ok(())
}
