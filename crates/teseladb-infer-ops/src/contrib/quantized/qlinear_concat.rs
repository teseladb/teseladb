// Origin: 87063971ff5a4d12be66bb7e6fca5d5575c2109cdb6a7b03442013b7fcaf130a
// Origin: 1caba52bb31355dcf2a9de03479aade43e01d9dd9e2b90b9008e571ccae8d0ff
//! QLinearConcat (026 T266, FR-117), from the original's kernel on the CPU (`qlinear_concat.cc`, `qlinear_concat.h`):
//! Y's scale and zero point, then a (tensor, scale, zero point) triple for each input; each input is requantized to
//! Y's parameters through a lookup table (a copy when they are the same) and the inputs are joined along `axis` as
//! Concat joins them. An input's table is built with the kernel when its parameters and Y's are weights of the graph
//! (through [`KernelInfo::try_get_constant_input`]), else at each run.

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{DataType, Tensor, TensorError, TensorShape};
use teseladb_infer_math::platform::FloatKernel;

use super::common::{has_same_scale, has_same_zero_point, invalid};
use super::qlinear_lookup_table::{TABLE_SIZE, build_lookup_table};
use crate::quantization::common::bytes;
use crate::tensor::layout::concat_shape;

/// How one input reaches Y: as it is, or through a table.
#[derive(Clone)]
enum Mapping {
    Copy,
    Table(Box<[u8; TABLE_SIZE]>),
}

/// The mapping of an input with `x_scale` and `x_zero_point` to Y's parameters.
fn mapping(
    kernel: FloatKernel,
    x_scale: &Tensor<'_>,
    x_zero_point: &Tensor<'_>,
    y_scale: &Tensor<'_>,
    y_zero_point: &Tensor<'_>,
) -> Result<Mapping, KernelError> {
    let signed = y_zero_point.dtype() == DataType::I8;
    let same_zero_point = if signed {
        has_same_zero_point::<i8>(Some(x_zero_point), Some(y_zero_point))?
    } else {
        has_same_zero_point::<u8>(Some(x_zero_point), Some(y_zero_point))?
    };
    if has_same_scale(x_scale, y_scale)? && same_zero_point {
        return Ok(Mapping::Copy);
    }
    let identity = |x: &[f32], y: &mut [f32]| {
        y.copy_from_slice(x);
        Ok(())
    };
    let table = if signed {
        build_lookup_table::<i8>(
            kernel,
            x_scale,
            Some(x_zero_point),
            y_scale,
            Some(y_zero_point),
            &identity,
        )?
    } else {
        build_lookup_table::<u8>(
            kernel,
            x_scale,
            Some(x_zero_point),
            y_scale,
            Some(y_zero_point),
            &identity,
        )?
    };
    Ok(Mapping::Table(Box::new(table)))
}

/// The kernel of QLinearConcat.
struct QLinearConcat {
    axis: i64,
    kernel: FloatKernel,
    /// Each input's mapping built with the kernel, `None` for one built at each run.
    fixed: Vec<Option<Mapping>>,
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let input_def_count = info.input_count();
    if input_def_count < 5 || !(input_def_count - 2).is_multiple_of(3) {
        return Err(invalid("Each input must be (tensor, scale, zero_point) tuple!"));
    }
    let axis = info.attr_int("axis")?;
    let kernel = crate::cpu::float_kernel(info);
    let input_count = (input_def_count - 2) / 3;
    let mut fixed = vec![None; input_count];
    if let (Some(y_scale), Some(y_zp)) =
        (info.try_get_constant_input(0), info.try_get_constant_input(1))
    {
        for (input_idx, slot) in fixed.iter_mut().enumerate() {
            let def_index = 2 + 3 * input_idx;
            let (Some(x_scale), Some(x_zp)) = (
                info.try_get_constant_input(def_index + 1),
                info.try_get_constant_input(def_index + 2),
            ) else {
                continue;
            };
            if x_scale.dtype() != DataType::F32 {
                return Err(invalid(format!(
                    "Input scale is not float for input def @{}",
                    def_index + 1
                )));
            }
            if x_zp.dtype() != y_zp.dtype() {
                return Err(invalid(format!(
                    "Wrong input type encountered for zero point input def @{}",
                    def_index + 2
                )));
            }
            *slot = Some(mapping(kernel, x_scale, x_zp, y_scale, y_zp)?);
        }
    }
    Ok(Box::new(QLinearConcat { axis, kernel, fixed }))
}

impl OpKernel for QLinearConcat {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let y_scale = ctx.required_input(0)?;
        let y_zp = ctx.required_input(1)?;
        let mut inputs = Vec::with_capacity(self.fixed.len());
        let mut mappings = Vec::with_capacity(self.fixed.len());
        for (input_index, fixed) in self.fixed.iter().enumerate() {
            let tuple_start = 2 + input_index * 3;
            inputs.push(ctx.required_input(tuple_start)?);
            let m = match fixed {
                Some(m) => m.clone(),
                None => {
                    let x_scale = ctx.required_input(tuple_start + 1)?;
                    let x_zp = ctx.required_input(tuple_start + 2)?;
                    if x_scale.dtype() != DataType::F32 {
                        return Err(invalid(format!(
                            "Input scale is not float for quantized input @{}",
                            tuple_start + 1
                        )));
                    }
                    if x_zp.dtype() != y_zp.dtype() {
                        return Err(invalid(format!(
                            "Wrong input type encountered for zero point of quantized input @{}",
                            tuple_start + 2
                        )));
                    }
                    mapping(self.kernel, x_scale, x_zp, y_scale, y_zp)?
                }
            };
            mappings.push(m);
        }
        if inputs.iter().any(|t| t.dtype() != y_zp.dtype()) {
            return Err(invalid("The type of an input differs from the output's"));
        }
        let (out_dims, axis) = concat_shape(&inputs, self.axis)?;
        let output_axis_pitch: usize = out_dims[axis..].iter().product();
        let total: usize = out_dims.iter().product();
        let mut out = vec![0u8; total];
        let mut initial_output_offset = 0;
        for (input, m) in inputs.iter().zip(&mappings) {
            let data = bytes(input)?;
            if data.is_empty() {
                continue;
            }
            let input_axis_pitch: usize = input.shape().dims()[axis..].iter().product();
            for (run, start) in data
                .chunks(input_axis_pitch)
                .zip((initial_output_offset..).step_by(output_axis_pitch))
            {
                let target = &mut out[start..start + input_axis_pitch];
                match m {
                    Mapping::Copy => target.copy_from_slice(run),
                    Mapping::Table(table) => {
                        for (o, &b) in target.iter_mut().zip(run) {
                            *o = table[usize::from(b)];
                        }
                    }
                }
            }
            initial_output_offset += input_axis_pitch;
        }
        let shape =
            TensorShape::new(&out_dims).map_err(TensorError::from).map_err(KernelError::Tensor)?;
        let y = ctx.required_output(0, shape)?;
        if y_zp.dtype() == DataType::I8 {
            for (o, &b) in y.as_mut_slice::<i8>()?.iter_mut().zip(&out) {
                *o = b as i8;
            }
        } else {
            y.as_mut_slice::<u8>()?.copy_from_slice(&out);
        }
        Ok(())
    }
}
