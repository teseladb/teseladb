// Origin: a0789edb9733eb7b183694232106b4501dfcdbad5304694fc086c483c3dd07f5
// Origin: 5de06670361f059a37758140e0fc0dd906154b10dc844bd26a8b4da23af677fc
//! QLinearWhere (026 T266, FR-117), from the original's kernel on the CPU (`qlinear_where.cc`, `qlinear_where.h`):
//! condition, X and Y broadcast; each element of Z is X's element where the condition holds and Y's elsewhere, each
//! requantized to Z's scale and zero point through a lookup table (a copy when the scales and zero points are the
//! same). The tables are built with the kernel when Z's and the input's parameters are weights of the graph (through
//! [`KernelInfo::try_get_constant_input`]), else at each run. The original selects X and Y into two tensors and merges
//! them; here each element is chosen and mapped in one walk, which gives the same values.

use std::marker::PhantomData;

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{Tensor, TensorError, TensorShape};
use teseladb_infer_math::platform::FloatKernel;

use super::common::{Q8, has_same_scale, has_same_zero_point, invalid};
use super::qlinear_lookup_table::{TABLE_SIZE, build_lookup_table};
use crate::math::binary::broadcast::Layout;
use crate::quantization::common::bytes;

/// The inputs of the node: condition, x, x_scale, x_zero_point, y, y_scale, y_zero_point, z_scale, z_zero_point.
const EXPECTED_INPUT_COUNT: usize = 9;

/// How one input reaches Z: as it is, or through a table.
#[derive(Clone)]
enum Mapping {
    Copy,
    Table(Box<[u8; TABLE_SIZE]>),
}

impl Mapping {
    fn apply(&self, byte: u8) -> u8 {
        match self {
            Mapping::Copy => byte,
            Mapping::Table(table) => table[usize::from(byte)],
        }
    }
}

/// The mapping of an input with its scale and zero point to Z's (the original's `is_*_copy` and its table).
fn mapping<T: Q8>(
    kernel: FloatKernel,
    scale: &Tensor<'_>,
    zero_point: &Tensor<'_>,
    z_scale: &Tensor<'_>,
    z_zero_point: &Tensor<'_>,
) -> Result<Mapping, KernelError> {
    if has_same_scale(scale, z_scale)?
        && has_same_zero_point::<T>(Some(zero_point), Some(z_zero_point))?
    {
        return Ok(Mapping::Copy);
    }
    let identity = |x: &[f32], y: &mut [f32]| {
        y.copy_from_slice(x);
        Ok(())
    };
    Ok(Mapping::Table(Box::new(build_lookup_table::<T>(
        kernel,
        scale,
        Some(zero_point),
        z_scale,
        Some(z_zero_point),
        &identity,
    )?)))
}

/// The kernel of QLinearWhere of `T`.
struct QLinearWhere<T> {
    kernel: FloatKernel,
    /// X's mapping built with the kernel, `None` when it is built at each run.
    x_fixed: Option<Mapping>,
    /// Y's mapping built with the kernel.
    y_fixed: Option<Mapping>,
    _t: PhantomData<T>,
}

fn create_typed<T: Q8>(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let kernel = crate::cpu::float_kernel(info);
    let constant = |i: usize| info.try_get_constant_input(i);
    let (mut x_fixed, mut y_fixed) = (None, None);
    if let (Some(z_scale), Some(z_zp)) = (constant(7), constant(8)) {
        let same_types = |a: Option<&Tensor<'_>>| a.is_none_or(|a| a.dtype() == z_zp.dtype());
        if !same_types(constant(3)) || !same_types(constant(6)) {
            return Err(invalid(
                "Wrong input type encountered for zero point input def of x, y, z",
            ));
        }
        if let (Some(scale), Some(zp)) = (constant(2), constant(3)) {
            x_fixed = Some(mapping::<T>(kernel, scale, zp, z_scale, z_zp)?);
        }
        if let (Some(scale), Some(zp)) = (constant(5), constant(6)) {
            y_fixed = Some(mapping::<T>(kernel, scale, zp, z_scale, z_zp)?);
        }
    }
    Ok(Box::new(QLinearWhere::<T> { kernel, x_fixed, y_fixed, _t: PhantomData }))
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    if info.input_count() != EXPECTED_INPUT_COUNT {
        return Err(invalid(format!(
            "There must be {EXPECTED_INPUT_COUNT} inputs! (condition, x, x_scale, x_zero_point, y, y_scale, \
             y_zero_point, z_scale, z_zero_point)"
        )));
    }
    match info.input_type(1) {
        Some(teseladb_infer::tensor::DataType::I8) => create_typed::<i8>(info),
        _ => create_typed::<u8>(info),
    }
}

impl<T: Q8> OpKernel for QLinearWhere<T> {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = |i: usize| ctx.required_input(i);
        let (x_scale, x_zp, y_scale, y_zp, z_scale, z_zp) =
            (input(2)?, input(3)?, input(5)?, input(6)?, input(7)?, input(8)?);
        for (scale, at, what) in
            [(x_scale, 2, "input x"), (y_scale, 5, "input y"), (z_scale, 7, "output z")]
        {
            if scale.dtype() != teseladb_infer::tensor::DataType::F32 {
                return Err(invalid(format!(
                    "Input scale is not float for quantized {what} @ {at}"
                )));
            }
        }
        if x_zp.dtype() != y_zp.dtype() || x_zp.dtype() != z_zp.dtype() {
            return Err(invalid(
                "Wrong input type encountered for zero point of quantized input @368",
            ));
        }
        let x_map = match &self.x_fixed {
            Some(m) => m.clone(),
            None => mapping::<T>(self.kernel, x_scale, x_zp, z_scale, z_zp)?,
        };
        let y_map = match &self.y_fixed {
            Some(m) => m.clone(),
            None => mapping::<T>(self.kernel, y_scale, y_zp, z_scale, z_zp)?,
        };
        let (condition, x, y) = (input(0)?, input(1)?, input(4)?);
        let shapes: [TensorShape; 3] = [*condition.shape(), *x.shape(), *y.shape()];
        let layout = Layout::new(&shapes)?;
        let condition = condition.as_slice::<bool>()?;
        let (x, y) = (bytes(x)?, bytes(y)?);
        let parallel = ctx.parallel();
        let mut z_bytes =
            vec![
                0u8;
                layout.shape().size().map_err(TensorError::from).map_err(KernelError::Tensor)?
            ];
        let pick =
            |o: &[usize]| if condition[o[0]] { x_map.apply(x[o[1]]) } else { y_map.apply(y[o[2]]) };
        // The original's variadic broadcast of Where walks on the calling thread.
        layout.fill(parallel, None, &mut z_bytes, &pick);
        let z = ctx.required_output(0, layout.shape())?.as_mut_slice::<T>()?;
        for (out, &byte) in z.iter_mut().zip(&z_bytes) {
            *out = T::from_i32(i32::from(byte));
        }
        Ok(())
    }
}
