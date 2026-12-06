// Origin: 4eca1fc7affc68a1dc76c39a02e24db0d1544c2e9ff26242a034a7f62453adb2
//! QuantizeLinear and DequantizeLinear of the standard domain (026 T260, FR-117), from the original's
//! `quantize_linear.cc` of `core/providers/cpu/quantization`, on the types of `import/runtime-ops.tsv`: `u8`, `i8`,
//! `u16`, `i16` (and `i32` for DequantizeLinear) with `f32` values. The 2-bit, 4-bit and 8-bit float types and the
//! 16-bit float values stay out with the inventory.
//!
//! Both take the original's three layouts of the scale (`PrepareForQDQ`): one for the tensor, one per value of an
//! axis, or blocks of `block_size` values along an axis. DequantizeLinear is the original's loop of `(x - zp) · scale`.
//! QuantizeLinear quantizes each run of values that share a scale with `teseladb-infer-math`'s `quantize_linear` (the
//! original's `MlasQuantizeLinear` through `ParQuantizeLinearStd`); a block along an axis that is not the last one
//! has one scale per value, and each value is quantized as `MlasQuantizeLinear` quantizes it. The original's helpers
//! of `core/util/qmath.h` that do this are not in the pinned source tree; their arithmetic is that of
//! `MlasQuantizeLinear`, which this file calls. The `saturate` attribute only applies to 8-bit floats.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, ShapeError, Tensor, TensorShape};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::quant::{QuantInt, quantize_linear};

use super::common::{def, invalid, is_scalar_or_1_element_vector};

const FLOAT: &[DataType] = &[DataType::F32];
/// The quantized types of DequantizeLinear before opset 21.
const DQ_TYPES_8: &[DataType] = &[DataType::U8, DataType::I8, DataType::I32];
/// The quantized types of DequantizeLinear from opset 21.
const DQ_TYPES: &[DataType] =
    &[DataType::U8, DataType::I8, DataType::U16, DataType::I16, DataType::I32];
/// The quantized types of QuantizeLinear before opset 21.
const Q_TYPES_8: &[DataType] = &[DataType::U8, DataType::I8];
/// The quantized types of QuantizeLinear from opset 21.
const Q_TYPES: &[DataType] = &[DataType::U8, DataType::I8, DataType::U16, DataType::I16];

/// The layout of the scale of a quantization: `count` runs of `broadcast_dim` slices of `block` values.
struct Layout {
    count: usize,
    broadcast_dim: usize,
    block: usize,
}

/// The original's `HandleNegativeAxis`.
fn handle_negative_axis(axis: i64, rank: usize) -> Result<usize, KernelError> {
    let r = rank as i64;
    if axis < -r || axis >= r {
        return Err(invalid(format!("axis {axis} is not in valid range [-{r},{}]", r - 1)));
    }
    Ok(if axis < 0 { axis + r } else { axis } as usize)
}

fn enforce(condition: bool, message: &str) -> Result<(), KernelError> {
    if condition { Ok(()) } else { Err(invalid(message)) }
}

/// The original's `PrepareForQDQ`: the layout of the scale and the checks of the scale and zero point.
fn prepare_for_qdq(
    input_shape: &TensorShape,
    scale: &Tensor<'_>,
    zero_point: Option<&Tensor<'_>>,
    axis: i64,
    quant_block_size: i64,
) -> Result<Layout, KernelError> {
    let size = |r: Result<usize, ShapeError>| r.map_err(|e| KernelError::Tensor(e.into()));
    if is_scalar_or_1_element_vector(scale) {
        enforce(
            zero_point.is_none_or(is_scalar_or_1_element_vector),
            "x_zero_point must be null or a scalar or 1D tensor or size 1.",
        )?;
        enforce(quant_block_size == 0, "block_size must be 0 for per-tensor quantization.")?;
        return Ok(Layout { count: 1, broadcast_dim: 1, block: size(input_shape.size())? });
    }
    let rank = input_shape.rank();
    let axis = handle_negative_axis(axis, rank)?;
    let layout = Layout {
        count: size(input_shape.size_to_dimension(axis))?,
        broadcast_dim: input_shape.dims()[axis],
        block: size(input_shape.size_from_dimension(axis + 1))?,
    };
    let scale_dims = scale.shape().dims();
    if quant_block_size != 0 {
        enforce(
            scale_dims.len() == rank,
            "x_scale and x must have the same rank for blocked quantization",
        )?;
        enforce(
            zero_point.is_none_or(|z| z.shape().rank() == rank),
            "x_zero_point must be null or have the same rank as x for blocked quantization",
        )?;
        let block = quant_block_size as usize;
        for (i, &dim) in input_shape.dims().iter().enumerate() {
            if i == axis {
                enforce(
                    scale_dims[i] == dim.div_ceil(block),
                    "x_scale must be ceil(Di/block_size) on the quantize axis i for blocked quantization",
                )?;
            } else {
                enforce(
                    scale_dims[i] == dim,
                    "x_scale and x must have the same shape despite the quantize axis for blocked quantization",
                )?;
            }
            if let Some(z) = zero_point {
                enforce(
                    z.shape().dims()[i] == scale_dims[i],
                    "x_zero_point and x_scale must have the same shape for blocked quantization",
                )?;
            }
        }
    } else {
        let one_d =
            |t: &Tensor<'_>| t.shape().rank() == 1 && t.shape().dims()[0] == layout.broadcast_dim;
        if !one_d(scale) {
            return Err(invalid(format!(
                "For per axis quantization, scale must be 1D tensor with size {}",
                layout.broadcast_dim
            )));
        }
        if !zero_point.is_none_or(one_d) {
            return Err(invalid(format!(
                "For per axis quantization, x_zero_point must be null or 1D tensor with size {}",
                layout.broadcast_dim
            )));
        }
    }
    Ok(layout)
}

/// The `axis` and `block_size` attributes, `block_size` refused when negative (the original's constructors).
fn axis_and_block_size(info: &KernelInfo<'_>) -> Result<(i64, i64), KernelError> {
    let axis = info.attr_int_or("axis", 1)?;
    let block_size = info.attr_int_or("block_size", 0)?;
    enforce(block_size >= 0, "'block_size' must be non-negative.")?;
    Ok((axis, block_size))
}

// ---------------------------------------------------------------------------------------------------------------------
// DequantizeLinear.

/// A quantized type DequantizeLinear reads: its value as a 32-bit integer.
trait DequantType: Element {
    fn widen(self) -> i32;
}

macro_rules! dequant_type {
    ($($t:ty),*) => {$(
        impl DequantType for $t {
            fn widen(self) -> i32 {
                i32::from(self)
            }
        }
    )*};
}

dequant_type!(u8, i8, u16, i16, i32);

/// The kernel of DequantizeLinear.
struct DequantizeLinear {
    axis: i64,
    block_size: usize,
}

/// The original's `DequantizeLinearApply::op` of the per-tensor and per-axis layouts.
fn dequantize_per_axis<T: DequantType>(
    layout: &Layout,
    input: &[T],
    scale: &[f32],
    zero_point: Option<&[T]>,
    output: &mut [f32],
) {
    let mut chunks = input.chunks(layout.block.max(1)).zip(output.chunks_mut(layout.block.max(1)));
    for _ in 0..layout.count {
        for k in 0..layout.broadcast_dim {
            let Some((x, y)) = chunks.next() else { return };
            let zp = zero_point.map_or(0, |z| z[k].widen());
            let sc = scale[k];
            for (y, &x) in y.iter_mut().zip(x) {
                *y = x.widen().wrapping_sub(zp) as f32 * sc;
            }
        }
    }
}

/// The original's `DequantizeLinearApply::op` of the blocked layout: within a block along the axis the scale and zero
/// point are those of the block's row.
fn dequantize_blocked<T: DequantType>(
    layout: &Layout,
    quant_block_size: usize,
    input: &[T],
    scale: &[f32],
    zero_point: Option<&[T]>,
    output: &mut [f32],
) {
    let (k_dim, n_dim) = (layout.broadcast_dim, layout.block);
    let mut i = 0;
    let mut param = 0;
    for _ in 0..layout.count {
        let mut bd = 0;
        while bd < k_dim {
            for _ in 0..quant_block_size.min(k_dim - bd) {
                for bs in 0..n_dim {
                    let zp = zero_point.map_or(0, |z| z[param + bs].widen());
                    output[i] = input[i].widen().wrapping_sub(zp) as f32 * scale[param + bs];
                    i += 1;
                }
            }
            param += n_dim;
            bd += quant_block_size;
        }
    }
}

impl DequantizeLinear {
    fn run<T: DequantType>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let x_scale = ctx.required_input(1)?;
        let x_zero_point = ctx.input(2);
        let layout =
            prepare_for_qdq(x.shape(), x_scale, x_zero_point, self.axis, self.block_size as i64)?;
        let input = x.as_slice::<T>()?;
        let scale = x_scale.as_slice::<f32>()?;
        let zero_point = x_zero_point.map(|z| z.as_slice::<T>()).transpose()?;
        let output = ctx.required_output(0, *x.shape())?.as_mut_slice::<f32>()?;
        if self.block_size != 0 {
            dequantize_blocked(&layout, self.block_size, input, scale, zero_point, output);
        } else {
            dequantize_per_axis(&layout, input, scale, zero_point, output);
        }
        Ok(())
    }
}

impl OpKernel for DequantizeLinear {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        if ctx.input_type(1) != Some(DataType::F32) {
            return Err(invalid("DequantizeLinear only outputs FLOAT16, FLOAT or BFLOAT16."));
        }
        match ctx.input_type(0) {
            Some(DataType::U8) => self.run::<u8>(ctx),
            Some(DataType::I8) => self.run::<i8>(ctx),
            Some(DataType::U16) => self.run::<u16>(ctx),
            Some(DataType::I16) => self.run::<i16>(ctx),
            Some(DataType::I32) => self.run::<i32>(ctx),
            other => Err(invalid(format!("DequantizeLinear does not read {other:?}"))),
        }
    }
}

fn create_dequantize(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let (axis, block_size) = axis_and_block_size(info)?;
    Ok(Box::new(DequantizeLinear { axis, block_size: block_size as usize }))
}

// ---------------------------------------------------------------------------------------------------------------------
// QuantizeLinear.

/// The kernel of QuantizeLinear.
struct QuantizeLinear {
    axis: i64,
    block_size: usize,
    kernel: FloatKernel,
}

/// The value `x` quantized with `scale` and `zero_point` into the range `[min, max]`, as `MlasQuantizeLinear`
/// quantizes one value: divided by the scale, clamped to the range the zero point leaves, rounded to the nearest
/// even integer and moved by the zero point.
fn quantize_value(x: f32, scale: f32, zero_point: i32, (min, max): (i32, i32)) -> i32 {
    let (lo, hi) = ((min - zero_point) as f32, (max - zero_point) as f32);
    let v = x / scale;
    let v = if v.is_nan() { lo } else { v.max(lo) };
    v.min(hi).round_ties_even() as i32 + zero_point
}

impl QuantizeLinear {
    fn run<T: QuantInt + Element>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let y_scale = ctx.required_input(1)?;
        let y_zero_point = ctx.input(2);
        let layout =
            prepare_for_qdq(x.shape(), y_scale, y_zero_point, self.axis, self.block_size as i64)?;
        let input = x.as_slice::<f32>()?;
        let scale = y_scale.as_slice::<f32>()?;
        let zero_point = y_zero_point.map(|z| z.as_slice::<T>()).transpose()?;
        let output = ctx.required_output(0, *x.shape())?.as_mut_slice::<T>()?;
        let zp_at = |i: usize| zero_point.map_or(T::from_i32(0), |z| z[i]);
        let quantize = |x: &[f32], y: &mut [T], scale: f32, zp: T| {
            quantize_linear(self.kernel, x, y, scale, zp).map_err(|e| invalid(format!("{e:?}")))
        };
        if self.block_size == 0 {
            // The original's `ComputeLoop`: one call per slice of the axis.
            let block = layout.block.max(1);
            let mut chunks = input.chunks(block).zip(output.chunks_mut(block));
            for _ in 0..layout.count {
                for (bd, &sc) in scale.iter().enumerate().take(layout.broadcast_dim) {
                    let Some((x, y)) = chunks.next() else { return Ok(()) };
                    quantize(x, y, sc, zp_at(bd))?;
                }
            }
            return Ok(());
        }
        let (k_dim, n_dim, quant_block) = (layout.broadcast_dim, layout.block, self.block_size);
        if n_dim > 1 {
            // A block along an axis that is not the last: each value has its own scale.
            let mut i = 0;
            for m in 0..layout.count {
                for k in 0..k_dim {
                    let param_row = (m * k_dim.div_ceil(quant_block) + k / quant_block) * n_dim;
                    for n in 0..n_dim {
                        let zp = zp_at(param_row + n).to_i32();
                        let v =
                            quantize_value(input[i], scale[param_row + n], zp, (T::MIN, T::MAX));
                        output[i] = T::from_i32(v);
                        i += 1;
                    }
                }
            }
            return Ok(());
        }
        // A block along the last axis: one call per block.
        let blocks_per_row = k_dim.div_ceil(quant_block);
        for m in 0..layout.count {
            for b in 0..blocks_per_row {
                let start = m * k_dim + b * quant_block;
                let end = (start + quant_block).min((m + 1) * k_dim);
                let p = m * blocks_per_row + b;
                quantize(&input[start..end], &mut output[start..end], scale[p], zp_at(p))?;
            }
        }
        Ok(())
    }
}

impl OpKernel for QuantizeLinear {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        if ctx.input_type(0) != Some(DataType::F32) {
            return Err(invalid("Unsupported input type."));
        }
        match ctx.output_type(0) {
            Some(DataType::U8) => self.run::<u8>(ctx),
            Some(DataType::I8) => self.run::<i8>(ctx),
            Some(DataType::U16) => self.run::<u16>(ctx),
            Some(DataType::I16) => self.run::<i16>(ctx),
            other => Err(invalid(format!("QuantizeLinear does not write {other:?}"))),
        }
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

fn create_quantize(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let (axis, block_size) = axis_and_block_size(info)?;
    Ok(Box::new(QuantizeLinear {
        axis,
        block_size: block_size as usize,
        kernel: crate::cpu::float_kernel(info),
    }))
}

/// Registers the kernels of QuantizeLinear and DequantizeLinear for the ranges and types the original registers.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for range in [(10, Some(12)), (13, Some(18))] {
        registry
            .register(def("DequantizeLinear", range, &[("T", DQ_TYPES_8)]), create_dequantize)?;
        registry.register(
            def("QuantizeLinear", range, &[("T1", FLOAT), ("T2", Q_TYPES_8)]),
            create_quantize,
        )?;
    }
    registry.register(
        def("DequantizeLinear", (19, Some(20)), &[("T1", DQ_TYPES_8), ("T2", FLOAT)]),
        create_dequantize,
    )?;
    registry.register(
        def("QuantizeLinear", (19, Some(20)), &[("T1", FLOAT), ("T2", Q_TYPES_8)]),
        create_quantize,
    )?;
    registry.register(
        def("QuantizeLinear", (21, Some(22)), &[("T1", FLOAT), ("T2", Q_TYPES)]),
        create_quantize,
    )?;
    for range in [(21, Some(22)), (23, Some(23)), (24, Some(24)), (25, None)] {
        registry.register(
            def("DequantizeLinear", range, &[("T1", DQ_TYPES), ("T2", FLOAT)]),
            create_dequantize,
        )?;
    }
    for range in [(23, Some(23)), (24, Some(24)), (25, None)] {
        registry.register(
            def("QuantizeLinear", range, &[("T1", FLOAT), ("T2", FLOAT), ("T3", Q_TYPES)]),
            create_quantize,
        )?;
    }
    Ok(())
}
