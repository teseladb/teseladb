// Origin: ea7b3ae89f284c3de5948287984bf1ce480ba5bf015299d729246e0a9e570d93
// Origin: 3be33e0c942c5e2bb3ddbc16d00f3cc8d5168dfc0f16d996c4d0c8c5f4cc7d11
//! Expand (026 T244, FR-117), from the original's kernel on the CPU (`expand` of `core/providers/cpu/tensor`): its
//! input broadcast to the shape of its int64 second input. The shape is padded with leading ones to the input's rank;
//! from the last dimension back, a 1 of the shape takes the input's dimension, and a dimension of the input other than
//! 1 must equal the shape's. Each output element is the input element its index broadcasts to. The kernels are
//! registered as the original registers them, one per type and version range (8 to 12, and from 13), for every
//! element type of contracts/graph-runtime.md.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{Range, T, def, shape_of};

const RANGES: &[Range] = &[(8, Some(12)), (13, None)];

/// The kernel of Expand.
struct Expand;

fn create_expand(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Expand))
}

/// The output dimensions of `input` expanded to `shape`, as the original computes them.
fn output_dims(input: &[usize], shape: &[i64]) -> Result<Vec<usize>, KernelError> {
    let invalid = || KernelError::Invalid("invalid expand shape".into());
    let mut out: Vec<usize> = shape
        .iter()
        .map(|&d| usize::try_from(d).map_err(|_| invalid()))
        .collect::<Result<_, _>>()?;
    if input.len() > out.len() {
        out.splice(0..0, std::iter::repeat_n(1, input.len() - out.len()));
    }
    for (o, &i) in out.iter_mut().rev().zip(input.iter().rev()) {
        if *o != i {
            if *o == 1 {
                *o = i;
            } else if i != 1 {
                return Err(invalid());
            }
        }
    }
    Ok(out)
}

/// Each element of `y` (of `out` dimensions) the element of `x` (of `dims`) its index broadcasts to.
fn broadcast<E: Element>(
    x: &Tensor<'_>,
    dims: &[usize],
    y: &mut Tensor<'static>,
    out: &[usize],
) -> Result<(), KernelError> {
    let (x, y) = (x.as_slice::<E>()?, y.as_mut_slice::<E>()?);
    let rank = out.len();
    // The input's strides over the output's dimensions, 0 where the input broadcasts.
    let padded: Vec<usize> =
        std::iter::repeat_n(1, rank - dims.len()).chain(dims.iter().copied()).collect();
    let mut strides = vec![0; rank];
    let mut stride = 1;
    for k in (0..rank).rev() {
        strides[k] = if padded[k] == 1 { 0 } else { stride };
        stride *= padded[k];
    }
    let mut index = vec![0; rank];
    let mut from = 0;
    for value in y.iter_mut() {
        *value = x[from];
        for k in (0..rank).rev() {
            index[k] += 1;
            from += strides[k];
            if index[k] < out[k] {
                break;
            }
            from -= strides[k] * index[k];
            index[k] = 0;
        }
    }
    Ok(())
}

impl OpKernel for Expand {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let shape = ctx.required_input(1)?.as_slice::<i64>()?;
        let dims = x.shape().dims().to_vec();
        let out = output_dims(&dims, shape)?;
        let dtype = x.dtype();
        let y = ctx.required_output(0, shape_of(&out)?)?;
        with_element!(dtype, E => broadcast::<E>(x, &dims, y, &out))
    }
}

/// Registers the kernels of Expand.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        for dtype in DataType::ALL {
            registry.register(def("Expand", range, &[(T, &[dtype])]), create_expand)?;
        }
    }
    Ok(())
}
