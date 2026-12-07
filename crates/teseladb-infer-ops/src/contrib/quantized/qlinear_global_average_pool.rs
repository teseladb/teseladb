// Origin: 15871a003f4f8e51883ea485662ff7b7a07e4f9d4819bd76c84cb406c49c0776
// Origin: 8ae48c4edd4f7f0e4f8023e9066c4a22960e925d97943eafd286fbedb22389f4
//! QLinearGlobalAveragePool (026 T266, FR-117), from the original's kernel on the CPU
//! (`qlinear_global_average_pool.cc`, `qlinear_global_average_pool.h`): the average of each channel's image,
//! requantized, through `MlasQLinearGlobalAveragePoolNchw` and `MlasQLinearGlobalAveragePoolNhwc` of
//! `teseladb-infer-math`. The channels come before the image, or after it with `channels_last`.

use std::marker::PhantomData;

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{DataType, TensorError, TensorShape};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::quant::{
    NhwcShape, PoolQuant, global_average_pool_nchw, global_average_pool_nhwc,
};

use super::common::{Q8, first, invalid, is_scalar_or_1_element_vector, quant_error};

/// The original's `ComputeQLinearGlobalAvgPool`: `n` images of `c` channels of `image_size` values.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_qlinear_global_avg_pool<T: Q8>(
    kernel: FloatKernel,
    x: &[T],
    q: &PoolQuant,
    y: &mut [T],
    (n, c, image_size): (usize, usize, usize),
    channels_last: bool,
) -> Result<(), KernelError> {
    if !channels_last || c == 1 {
        let mut accumulate = vec![0i32; n * c];
        return global_average_pool_nchw(kernel, x, y, q, n * c, image_size, &mut accumulate)
            .map_err(quant_error);
    }
    let mut accumulate = vec![0i32; c];
    let shape = NhwcShape { batch: n, image_size, stride: c, channels: c };
    global_average_pool_nhwc(kernel, x, y, q, shape, &mut accumulate).map_err(quant_error)
}

/// The kernel of QLinearGlobalAveragePool of `T`.
struct QLinearGlobalAveragePool<T> {
    channels_last: bool,
    kernel: FloatKernel,
    _t: PhantomData<T>,
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let channels_last = info.attr_int_or("channels_last", 0)? != 0;
    let kernel = crate::cpu::float_kernel(info);
    Ok(match info.input_type(0) {
        Some(DataType::I8) => {
            Box::new(QLinearGlobalAveragePool::<i8> { channels_last, kernel, _t: PhantomData })
        }
        _ => Box::new(QLinearGlobalAveragePool::<u8> { channels_last, kernel, _t: PhantomData }),
    })
}

impl<T: Q8> OpKernel for QLinearGlobalAveragePool<T> {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let checks = [
            (1, "Input x_scale must be a scalar or 1D tensor of size 1"),
            (2, "input x_zero_point must be a scalar or 1D tensor of size 1 if given"),
            (3, "input y_scale must be a scalar or 1D tensor of size 1"),
            (4, "input y_zero_point must be a scalar or 1D tensor of size 1 if given"),
        ];
        for (index, what) in checks {
            if !is_scalar_or_1_element_vector(ctx.required_input(index)?) {
                return Err(invalid(what));
            }
        }
        let x = ctx.required_input(0)?;
        let x_shape = x.shape().dims().to_vec();
        if x_shape.len() < 3 {
            return Err(invalid("Input dimension cannot be less than 3."));
        }
        let spatial_start = if self.channels_last { 1 } else { 2 };
        let spatial_end = spatial_start + (x_shape.len() - 2);
        let n = x_shape[0];
        let c = if self.channels_last { x_shape[x_shape.len() - 1] } else { x_shape[1] };
        let image_size: usize = x_shape[spatial_start..spatial_end].iter().product();
        let mut output_dims = x_shape.clone();
        output_dims[spatial_start..spatial_end].fill(1);
        let q = PoolQuant {
            input_scale: first::<f32>(ctx.required_input(1)?)?,
            input_zero_point: first::<T>(ctx.required_input(2)?)?.to_i32(),
            output_scale: first::<f32>(ctx.required_input(3)?)?,
            output_zero_point: first::<T>(ctx.required_input(4)?)?.to_i32(),
        };
        let x = x.as_slice::<T>()?;
        let shape = TensorShape::new(&output_dims)
            .map_err(TensorError::from)
            .map_err(KernelError::Tensor)?;
        let y = ctx.required_output(0, shape)?.as_mut_slice::<T>()?;
        compute_qlinear_global_avg_pool(
            self.kernel,
            x,
            &q,
            y,
            (n, c, image_size),
            self.channels_last,
        )
    }
}
