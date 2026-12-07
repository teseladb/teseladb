// Origin: 0682c9e6ec4f90aa03eae82290afbf97a37ad0c9b7089e3eef915fe8e9c29bd5
// Origin: 7258e553d43c4915c4480032890156ccd4f929dc5c73379d405e1acba7feb9f1
//! Transpose (026 T244, FR-117), from the original's kernel on the CPU (`transpose` of `core/providers/cpu/tensor`).
//!
//! Output dimension `i` is input dimension `perm[i]`; without `perm` the dimensions are reversed. As the original, a
//! permutation that keeps the dimensions larger than 1 in their order is a copy, and the other cases move blocks: the
//! axes at the end that stay in place form a block copied whole, and the others are walked in the output's order. A
//! permutation that swaps two runs of axes with nothing after them, a batch of matrices, runs on
//! `teseladb_infer_math::func::transpose` for the elements of 8, 16 and 32 bits, the original's `MlasTranspose`.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};
use teseladb_infer_math::func::{self, TransposeElement};

use super::{Range, T, copy_elements, def, shape_of};

const TRANSPOSE_RANGES: &[Range] =
    &[(1, Some(12)), (13, Some(20)), (21, Some(22)), (23, Some(23)), (24, Some(24)), (25, None)];

/// Whether `perm` keeps the dimensions of `dims` larger than 1 in their order, so that the transpose is a copy.
pub(super) fn is_transpose_reshape(perm: &[usize], dims: &[usize]) -> bool {
    let mut last = 0;
    for &p in perm {
        if dims[p] == 1 {
            continue;
        }
        if p < last {
            return false;
        }
        last = p;
    }
    true
}

/// The kernel of Transpose: its attribute `perm`, when given.
struct Transpose {
    perm: Option<Vec<usize>>,
}

fn create_transpose(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let Some(_) = info.attribute("perm") else { return Ok(Box::new(Transpose { perm: None })) };
    let values = info.attr_ints("perm")?;
    let rank = values.len();
    let mut perm = Vec::with_capacity(rank);
    for (i, &v) in values.iter().enumerate() {
        match usize::try_from(v) {
            Ok(v) if v < rank => perm.push(v),
            _ => {
                return Err(KernelError::Invalid(format!(
                    "Attribute perm of Transpose has an invalid value. Value {i} is outside range."
                )));
            }
        }
    }
    let mut seen = vec![false; rank];
    for &p in &perm {
        if seen[p] {
            return Err(KernelError::Invalid(format!(
                "Attribute perm of Transpose has an invalid value. Value {p} is repeated."
            )));
        }
        seen[p] = true;
    }
    Ok(Box::new(Transpose { perm: Some(perm) }))
}

/// The plan of a transpose that is not a copy: for each axis of the output before the block, its size and its stride
/// in the input (in blocks), and the size of the block.
struct Plan {
    axes: Vec<(usize, usize)>,
    block: usize,
}

fn plan(dims: &[usize], perm: &[usize]) -> Plan {
    let rank = dims.len();
    // The axes at the end that stay in place form the block.
    let mut prefix = rank;
    while prefix > 0 && perm[prefix - 1] == prefix - 1 {
        prefix -= 1;
    }
    let block: usize = dims[prefix..].iter().product();
    let mut strides = vec![1usize; rank];
    for i in (0..rank.saturating_sub(1)).rev() {
        strides[i] = strides[i + 1] * dims[i + 1];
    }
    let axes = perm[..prefix].iter().map(|&p| (dims[p], strides[p] / block.max(1))).collect();
    Plan { axes, block }
}

/// The transpose of `input` into `output` along `plan`, block after block in the output's order.
fn move_blocks<E: Element>(input: &[E], output: &mut [E], plan: &Plan) {
    let block = plan.block;
    if block == 0 || output.is_empty() {
        return;
    }
    let mut index = vec![0usize; plan.axes.len()];
    let mut source = 0usize;
    for target in output.chunks_exact_mut(block) {
        let start = source * block;
        target.copy_from_slice(&input[start..start + block]);
        for k in (0..index.len()).rev() {
            let (size, stride) = plan.axes[k];
            index[k] += 1;
            source += stride;
            if index[k] < size {
                break;
            }
            source -= stride * size;
            index[k] = 0;
        }
    }
}

/// A batch of matrices: `batch` of `rows` by `columns` in the input, each transposed. The permutation keeps the
/// leading axes and swaps the two runs after them; `None` for any other permutation or a block larger than 1.
fn as_matrices(dims: &[usize], perm: &[usize]) -> Option<(usize, usize, usize)> {
    let rank = dims.len();
    let lead = perm.iter().zip(0..).take_while(|(p, i)| *p == i).count();
    let rest = &perm[lead..];
    let split = rest.first().copied()?;
    // The output runs over the input's axes split..rank, then lead..split. `split` is not `lead`: the leading axes
    // that stay end at the first that moves.
    let expected: Vec<usize> = (split..rank).chain(lead..split).collect();
    if rest != expected.as_slice() {
        return None;
    }
    let batch = dims[..lead].iter().product();
    let rows = dims[lead..split].iter().product();
    let columns = dims[split..].iter().product();
    Some((batch, rows, columns))
}

fn transpose_typed<E: Element>(
    input: &Tensor<'_>,
    output: &mut Tensor<'static>,
    plan: &Plan,
) -> Result<(), KernelError> {
    move_blocks(input.as_slice::<E>()?, output.as_mut_slice::<E>()?, plan);
    Ok(())
}

fn matrices_typed<E: Element + TransposeElement>(
    input: &Tensor<'_>,
    output: &mut Tensor<'static>,
    (batch, rows, columns): (usize, usize, usize),
) -> Result<(), KernelError> {
    let size = rows * columns;
    if size == 0 {
        return Ok(());
    }
    let x = input.as_slice::<E>()?;
    let y = output.as_mut_slice::<E>()?;
    for (a, b) in x.chunks_exact(size).zip(y.chunks_exact_mut(size)).take(batch) {
        func::transpose(a, b, rows, columns).map_err(|e| KernelError::Invalid(e.to_string()))?;
    }
    Ok(())
}

/// Transposes `input` into `output` with `perm`, of rank at least 1 and not a copy.
fn transpose_into(
    input: &Tensor<'_>,
    output: &mut Tensor<'static>,
    perm: &[usize],
) -> Result<(), KernelError> {
    let dims = input.shape().dims();
    if let Some(matrices) = as_matrices(dims, perm) {
        match input.dtype() {
            DataType::F32 => return matrices_typed::<f32>(input, output, matrices),
            DataType::I8 => return matrices_typed::<i8>(input, output, matrices),
            DataType::U8 => return matrices_typed::<u8>(input, output, matrices),
            DataType::I16 => return matrices_typed::<i16>(input, output, matrices),
            DataType::U16 => return matrices_typed::<u16>(input, output, matrices),
            DataType::I32 => return matrices_typed::<i32>(input, output, matrices),
            DataType::U32 => return matrices_typed::<u32>(input, output, matrices),
            DataType::F64 | DataType::I64 | DataType::U64 | DataType::Bool => {}
        }
    }
    let plan = plan(dims, perm);
    match input.dtype() {
        DataType::F32 => transpose_typed::<f32>(input, output, &plan),
        DataType::F64 => transpose_typed::<f64>(input, output, &plan),
        DataType::Bool => transpose_typed::<bool>(input, output, &plan),
        DataType::I8 => transpose_typed::<i8>(input, output, &plan),
        DataType::U8 => transpose_typed::<u8>(input, output, &plan),
        DataType::I16 => transpose_typed::<i16>(input, output, &plan),
        DataType::U16 => transpose_typed::<u16>(input, output, &plan),
        DataType::I32 => transpose_typed::<i32>(input, output, &plan),
        DataType::U32 => transpose_typed::<u32>(input, output, &plan),
        DataType::I64 => transpose_typed::<i64>(input, output, &plan),
        DataType::U64 => transpose_typed::<u64>(input, output, &plan),
    }
}

impl OpKernel for Transpose {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let dims = input.shape().dims().to_vec();
        let rank = dims.len();
        let reversed: Vec<usize> = (0..rank).rev().collect();
        let perm = self.perm.as_deref().unwrap_or(&reversed);
        if perm.len() != rank {
            return Err(KernelError::Invalid(format!(
                "perm size: {} does not match input rank: {rank}",
                perm.len()
            )));
        }
        let out_dims: Vec<usize> = perm.iter().map(|&p| dims[p]).collect();
        let output = ctx.required_output(0, shape_of(&out_dims)?)?;
        if is_transpose_reshape(perm, &dims) {
            return copy_elements(input, output);
        }
        transpose_into(input, output, perm)
    }
}

/// Registers the kernels of Transpose.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in TRANSPOSE_RANGES {
        registry.register(def("Transpose", range, &[(T, &DataType::ALL)]), create_transpose)?;
    }
    Ok(())
}
