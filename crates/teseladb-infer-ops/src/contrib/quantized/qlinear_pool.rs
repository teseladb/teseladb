// Origin: f790ff67754a506f3b3d5b6db6b87f7c7f4fce5831cb3b8115a22634eac6f368
// Origin: ab370428a1408005e494f5da6aa4463f8ede8dfdf5ecf66f7dd8bba44c8b3276
//! QLinearAveragePool (026 T266, FR-117), from the original's kernel on the CPU (`qlinear_pool.cc`,
//! `qlinear_pool.h`): X dequantized to floats, each window of 1, 2 or 3 dimensions summed in floats in the order of
//! its axes, divided by its element count (the whole kernel with `count_include_pad`, the part inside the image
//! otherwise) and quantized with `nearbyintf(y / y_scale + y_zero_point)` saturated. A kernel that covers the whole
//! image without padding runs the global average pool. With `channels_last` the channels come after the image.

use std::marker::PhantomData;

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{DataType, TensorError, TensorShape};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::quant::PoolQuant;

use super::common::{Q8, first, invalid, is_scalar_or_1_element_vector};
use super::qlinear_global_average_pool::compute_qlinear_global_avg_pool;
use crate::nn::conv::pool_attributes::PoolAttributes;

/// The original's `quantize_value`.
fn quantize_value<T: Q8>(y: f32, y_scale: f32, y_zero_point: i32) -> T {
    let v = (y / y_scale + y_zero_point as f32).round_ties_even() as i32;
    T::from_i32(v.clamp(T::MIN, T::MAX))
}

/// The kernel of QLinearAveragePool of `T`.
struct QLinearAveragePool<T> {
    attrs: PoolAttributes,
    channels_last: bool,
    kernel: FloatKernel,
    _t: PhantomData<T>,
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    // The original's `PoolBase` takes the name without its `QLinear` prefix, at the node's version.
    let attrs = PoolAttributes::new(info, "AveragePool", 1)?;
    let channels_last = info.attr_int_or("channels_last", 0)? != 0;
    let kernel = crate::cpu::float_kernel(info);
    Ok(match info.input_type(0) {
        Some(DataType::I8) => {
            Box::new(QLinearAveragePool::<i8> { attrs, channels_last, kernel, _t: PhantomData })
        }
        _ => Box::new(QLinearAveragePool::<u8> { attrs, channels_last, kernel, _t: PhantomData }),
    })
}

/// The geometry of a pool over images of up to 3 dimensions (absent ones of size 1).
struct Geometry {
    input: [usize; 3],
    pooled: [usize; 3],
    kernel: [i64; 3],
    strides: [i64; 3],
    pads: [i64; 3],
    kernel_size: i64,
    count_include_pad: bool,
}

impl Geometry {
    /// The average of the window of output `(ph, pw, pd)`, the image's element `i` read by `read(i)`.
    fn average(&self, (ph, pw, pd): (usize, usize, usize), read: &dyn Fn(usize) -> f32) -> f32 {
        let window = |p: usize, a: usize| {
            let start = p as i64 * self.strides[a] - self.pads[a];
            let end = (start + self.kernel[a]).min(self.input[a] as i64);
            (start.max(0), end)
        };
        let ((hs, he), (ws, we), (ds, de)) = (window(ph, 0), window(pw, 1), window(pd, 2));
        let mut sum = 0.0f32;
        for h in hs..he {
            for w in ws..we {
                for d in ds..de {
                    sum += read(
                        ((h as usize * self.input[1]) + w as usize) * self.input[2] + d as usize,
                    );
                }
            }
        }
        let count = if self.count_include_pad {
            self.kernel_size
        } else {
            (he - hs) * (we - ws).max(0) * (de - ds).max(0)
        };
        sum / count as f32
    }
}

impl<T: Q8> OpKernel for QLinearAveragePool<T> {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x_scale = ctx.required_input(1)?;
        if !is_scalar_or_1_element_vector(x_scale) {
            return Err(invalid("Input x_scale must be a scalar or 1D tensor of size 1"));
        }
        if ctx.input(2).is_some_and(|t| !is_scalar_or_1_element_vector(t)) {
            return Err(invalid(
                "input x_zero_point must be a scalar or 1D tensor of size 1 if given",
            ));
        }
        let y_scale = ctx.required_input(3)?;
        if !is_scalar_or_1_element_vector(y_scale) {
            return Err(invalid("input y_scale must be a scalar or 1D tensor of size 1"));
        }
        if ctx.input(4).is_some_and(|t| !is_scalar_or_1_element_vector(t)) {
            return Err(invalid(
                "input y_zero_point must be a scalar or 1D tensor of size 1 if given",
            ));
        }
        let (x_scale, y_scale) = (first::<f32>(x_scale)?, first::<f32>(y_scale)?);
        let x_zero_point = ctx.input(2).map_or(Ok(T::default()), first::<T>)?.to_i32();
        let y_zero_point = ctx.input(4).map_or(Ok(T::default()), first::<T>)?.to_i32();
        let x = ctx.required_input(0)?;
        let mut dims = x.shape().dims().to_vec();
        if dims.len() < 3 {
            return Err(invalid("Input dimension cannot be less than 3."));
        }
        if self.channels_last {
            let channel = dims.pop().unwrap_or(1);
            dims.insert(1, channel);
        }
        let nchw =
            TensorShape::new(&dims).map_err(TensorError::from).map_err(KernelError::Tensor)?;
        let mut pads = self.attrs.pads.clone();
        let mut output_dims = self.attrs.set_output_size(&nchw, dims[1] as i64, &mut pads)?;
        let kernel_shape = &self.attrs.kernel_shape;
        let spatial = kernel_shape.len();
        if !(1..=3).contains(&spatial) {
            return Err(invalid("QLinear Pooling unsupported pooling size!"));
        }
        let (batch, channels) = (dims[0], dims[1]);
        let kernel_size: i64 = kernel_shape.iter().product();
        if self.channels_last {
            let channel = output_dims.remove(1);
            output_dims.push(channel);
        }
        let out_dims: Vec<usize> = output_dims.iter().map(|&d| d as usize).collect();
        let out_shape =
            TensorShape::new(&out_dims).map_err(TensorError::from).map_err(KernelError::Tensor)?;
        let x = x.as_slice::<T>()?;
        let fallback_to_global = dims[2..].iter().zip(kernel_shape).all(|(&d, &k)| d as i64 == k)
            && dims.len() - 2 == spatial
            && pads.iter().all(|&p| p == 0);
        let y = ctx.required_output(0, out_shape)?.as_mut_slice::<T>()?;
        if fallback_to_global {
            let q = PoolQuant {
                input_scale: x_scale,
                input_zero_point: x_zero_point,
                output_scale: y_scale,
                output_zero_point: y_zero_point,
            };
            let shape = (batch, channels, kernel_size as usize);
            return compute_qlinear_global_avg_pool(
                self.kernel,
                x,
                &q,
                y,
                shape,
                self.channels_last,
            );
        }
        let x_f: Vec<f32> =
            x.iter().map(|v| x_scale * (v.to_i32() - x_zero_point) as f32).collect();
        let at = |v: &[usize], a: usize| v.get(2 + a).copied().unwrap_or(1);
        let pooled_nchw: Vec<usize> = if self.channels_last {
            let mut d = out_dims.clone();
            let c = d.pop().unwrap_or(1);
            d.insert(1, c);
            d
        } else {
            out_dims.clone()
        };
        let g = Geometry {
            input: [at(&dims, 0), at(&dims, 1), at(&dims, 2)],
            pooled: [at(&pooled_nchw, 0), at(&pooled_nchw, 1), at(&pooled_nchw, 2)],
            kernel: [
                kernel_shape[0],
                *kernel_shape.get(1).unwrap_or(&1),
                *kernel_shape.get(2).unwrap_or(&1),
            ],
            strides: [
                self.attrs.strides[0],
                *self.attrs.strides.get(1).unwrap_or(&1),
                *self.attrs.strides.get(2).unwrap_or(&1),
            ],
            pads: [
                pads[0],
                if spatial > 1 { pads[1] } else { 0 },
                if spatial > 2 { pads[2] } else { 0 },
            ],
            kernel_size,
            count_include_pad: self.attrs.count_include_pad,
        };
        let x_image = g.input.iter().product::<usize>();
        let y_image = g.pooled.iter().product::<usize>();
        for b in 0..batch {
            for c in 0..channels {
                let read = |i: usize| {
                    if self.channels_last {
                        x_f[(b * x_image + i) * channels + c]
                    } else {
                        x_f[(b * channels + c) * x_image + i]
                    }
                };
                for ph in 0..g.pooled[0] {
                    for pw in 0..g.pooled[1] {
                        for pd in 0..g.pooled[2] {
                            let o = (ph * g.pooled[1] + pw) * g.pooled[2] + pd;
                            let value = quantize_value::<T>(
                                g.average((ph, pw, pd), &read),
                                y_scale,
                                y_zero_point,
                            );
                            let index = if self.channels_last {
                                (b * y_image + o) * channels + c
                            } else {
                                (b * channels + c) * y_image + o
                            };
                            y[index] = value;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
