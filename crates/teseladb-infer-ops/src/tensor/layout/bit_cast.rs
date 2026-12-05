// Origin: 2fa7dd77e0231e535ad72bc174686663f83f0a9e036dcea0e5c8199c11bb57bd
// Origin: 99f84ae90959b708239973d55e58ad1ea5d2eb3f2a6cbe1b9886ab976b24c576
//! BitCast (026 T244, FR-117), from the original's kernel on the CPU (`bitcast_op` of `core/providers/cpu/tensor`):
//! the bytes of its input read as elements of the type `to` names, which has the same width. The types are those of
//! the original's registration but its 16-bit floats, out of contracts/graph-runtime.md: float, double and the signed
//! and unsigned integers of 8 to 64 bits.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{T1, def};

/// The type constraint of the output.
const T2: &str = "T2";

const TYPES: &[DataType] = &[
    DataType::F32,
    DataType::F64,
    DataType::I8,
    DataType::I16,
    DataType::I32,
    DataType::I64,
    DataType::U8,
    DataType::U16,
    DataType::U32,
    DataType::U64,
];

/// The kernel of BitCast: the type `to` names.
struct BitCast {
    to: DataType,
}

fn create_bit_cast(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let to = info
        .attr_int("to")
        .map_err(|_| KernelError::Invalid("Attribute 'to' is not set.".into()))?;
    let to = i32::try_from(to)
        .ok()
        .and_then(|code| DataType::from_format_code(code).ok())
        .ok_or_else(|| {
            KernelError::Invalid(format!(
                "BitCast: unsupported target type (enum value of the format: {to})."
            ))
        })?;
    Ok(Box::new(BitCast { to }))
}

/// The elements of `input`, little-endian, one after another.
fn bytes_of<S: Element>(input: &Tensor<'_>) -> Result<Vec<u8>, KernelError> {
    let size = S::DATA_TYPE.size();
    let mut bytes = vec![0u8; input.len() * size];
    for (x, out) in input.as_slice::<S>()?.iter().zip(bytes.chunks_exact_mut(size)) {
        x.write_le(out);
    }
    Ok(bytes)
}

/// `bytes` read as the elements of `output`.
fn fill_from<D: Element>(output: &mut Tensor<'static>, bytes: &[u8]) -> Result<(), KernelError> {
    let size = D::DATA_TYPE.size();
    for (y, chunk) in output.as_mut_slice::<D>()?.iter_mut().zip(bytes.chunks_exact(size)) {
        *y = D::read_le(chunk);
    }
    Ok(())
}

impl OpKernel for BitCast {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let (from, to) = (input.dtype().size(), self.to.size());
        if from != to {
            return Err(KernelError::Invalid(format!(
                "BitCast requires input and output types to have the same bit-width. Input element size: {from} \
                 bytes, output element size: {to} bytes."
            )));
        }
        if ctx.output_type(0).is_some_and(|t| t != self.to) {
            return Err(KernelError::Invalid(format!(
                "BitCast: the output is {:?} and to names {}",
                ctx.output_type(0),
                self.to
            )));
        }
        let source = input.dtype();
        let bytes = with_element!(source, S => bytes_of::<S>(input))?;
        let output = ctx.required_output(0, *input.shape())?;
        let target = self.to;
        with_element!(target, D => fill_from::<D>(output, &bytes))
    }
}

/// Registers the kernel of BitCast.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    registry.register(def("BitCast", (26, None), &[(T1, TYPES), (T2, TYPES)]), create_bit_cast)
}
