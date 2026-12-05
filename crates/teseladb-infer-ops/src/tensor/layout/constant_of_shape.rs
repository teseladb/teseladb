// Origin: eba67d3cfed1240dbbf2ea34dd03affbc245e15afbb6bbef939a74cd677639d9
// Origin: 33598599d0c8bdfd85aa849052482d07383f2160919dd5306c51c7579d96138f
//! ConstantOfShape (026 T244, FR-117), from the original's kernel on the CPU (`constant_of_shape` of
//! `core/providers/cpu/generator`): a tensor of the shape its int64 input gives, every element the single element of
//! the attribute `value`, or a float 0 without it.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::model::{AttrValue, TensorValue};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{Range, T1, def, shape_of};

/// The type constraint of the output.
const T2: &str = "T2";

const RANGES: &[Range] =
    &[(9, Some(19)), (20, Some(20)), (21, Some(22)), (23, Some(23)), (24, Some(24)), (25, None)];

/// The kernel of ConstantOfShape: the type of its value and its bytes, little-endian.
struct ConstantOfShape {
    dtype: DataType,
    value: Vec<u8>,
}

fn create_constant_of_shape(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let (dtype, value) = match info.attribute("value") {
        None => (DataType::F32, 0f32.to_le_bytes().to_vec()),
        Some(AttrValue::Tensor(TensorValue::Inline { dtype, dims, data })) => {
            if dims.iter().any(|&d| d != 1) {
                return Err(KernelError::Invalid(
                    "The value attribute of ConstantOfShape must be a single-element tensor".into(),
                ));
            }
            (*dtype, data.clone())
        }
        Some(_) => {
            return Err(KernelError::Invalid(
                "The value attribute of ConstantOfShape must be a tensor kept in the node".into(),
            ));
        }
    };
    if value.len() != dtype.size() {
        return Err(KernelError::Invalid(format!(
            "Unsupported value attribute datatype with size: {}",
            value.len()
        )));
    }
    Ok(Box::new(ConstantOfShape { dtype, value }))
}

/// Every element of `output` set to `value`.
fn fill<E: Element>(output: &mut Tensor<'static>, value: E) -> Result<(), KernelError> {
    output.as_mut_slice::<E>()?.fill(value);
    Ok(())
}

/// `N` bytes of the value.
fn bytes<const N: usize>(value: &[u8]) -> Result<[u8; N], KernelError> {
    value.try_into().map_err(|_| KernelError::Invalid(format!("a value of {} bytes", value.len())))
}

impl OpKernel for ConstantOfShape {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let shape = ctx.required_input(0)?;
        if shape.shape().rank() == 0 {
            return Err(KernelError::Invalid("Must have a valid input shape.".into()));
        }
        let dims: Vec<usize> = shape
            .as_slice::<i64>()?
            .iter()
            .map(|&d| {
                usize::try_from(d).map_err(|_| KernelError::Invalid(format!("dimension {d}")))
            })
            .collect::<Result<_, _>>()?;
        if ctx.output_type(0).is_some_and(|t| t != self.dtype) {
            return Err(KernelError::Invalid(format!(
                "the value is {} and the output {:?}",
                self.dtype,
                ctx.output_type(0)
            )));
        }
        let output = ctx.required_output(0, shape_of(&dims)?)?;
        let v = &self.value;
        match self.dtype {
            DataType::F32 => fill(output, f32::from_le_bytes(bytes(v)?)),
            DataType::F64 => fill(output, f64::from_le_bytes(bytes(v)?)),
            DataType::Bool => fill(output, v[0] != 0),
            DataType::I8 => fill(output, i8::from_le_bytes(bytes(v)?)),
            DataType::U8 => fill(output, u8::from_le_bytes(bytes(v)?)),
            DataType::I16 => fill(output, i16::from_le_bytes(bytes(v)?)),
            DataType::U16 => fill(output, u16::from_le_bytes(bytes(v)?)),
            DataType::I32 => fill(output, i32::from_le_bytes(bytes(v)?)),
            DataType::U32 => fill(output, u32::from_le_bytes(bytes(v)?)),
            DataType::I64 => fill(output, i64::from_le_bytes(bytes(v)?)),
            DataType::U64 => fill(output, u64::from_le_bytes(bytes(v)?)),
        }
    }
}

/// Registers the kernels of ConstantOfShape.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let int64: &[DataType] = &[DataType::I64];
    for &range in RANGES {
        let def = def("ConstantOfShape", range, &[(T1, int64), (T2, &DataType::ALL)]);
        registry.register(def, create_constant_of_shape)?;
    }
    Ok(())
}
