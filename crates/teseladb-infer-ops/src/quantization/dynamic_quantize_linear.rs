// Origin: 8a7838a93c61859b05d40ae19f6f763af1111e3faceb8dfa897c3a095dff5393
// Origin: 736e88432b4bcbbfba892113c4a172a93733a377139f0679f3f078974de40dac
//! DynamicQuantizeLinear of the standard domain (026 T260, FR-117), from the original's `dynamicquantizelinear.cc`
//! and `.h`: the scale and zero point of `u8` from the minimum and maximum of the input, widened to hold zero (the
//! original's `GetQuantizationParameter`), then the input quantized with them (`ParQuantizeLinearStd`, that is
//! `MlasQuantizeLinear`). `GetQuantizationParameter` lives in `core/util/qmath.h`, which the pinned source tree does
//! not hold: its arithmetic, written here, takes the minimum and maximum with `MlasFindMinMaxElement`, a scale of 1
//! when both are equal, and the zero point rounded to the nearest even integer.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, TensorShape};
use teseladb_infer_math::func::min_max;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::quant::quantize_linear;

use super::common::{def, invalid};

/// The kernel of DynamicQuantizeLinear.
struct DynamicQuantizeLinear {
    kernel: FloatKernel,
}

/// The original's `GetQuantizationParameter<uint8_t>`: the scale and zero point that map the range of `data`, widened
/// to hold zero, onto `[0, 255]`.
fn quantization_parameter(kernel: FloatKernel, data: &[f32]) -> (f32, u8) {
    let (min, max) = if data.is_empty() { (0.0, 0.0) } else { min_max(kernel, data) };
    let (min, max) = (min.min(0.0), max.max(0.0));
    let (qmin, qmax) = (f32::from(u8::MIN), f32::from(u8::MAX));
    let scale = if max == min { 1.0 } else { (max - min) / (qmax - qmin) };
    let initial_zero_point = qmin - min / scale;
    let zero_point = qmax.min(initial_zero_point).max(qmin).round_ties_even() as u8;
    (scale, zero_point)
}

impl OpKernel for DynamicQuantizeLinear {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let x_data = x.as_slice::<f32>()?;
        let (scale, zero_point) = quantization_parameter(self.kernel, x_data);
        let scalar = TensorShape::new(&[]).map_err(|e| KernelError::Tensor(e.into()))?;
        ctx.required_output(1, scalar)?.as_mut_slice::<f32>()?[0] = scale;
        ctx.required_output(2, scalar)?.as_mut_slice::<u8>()?[0] = zero_point;
        let y = ctx.required_output(0, *x.shape())?.as_mut_slice::<u8>()?;
        quantize_linear(self.kernel, x_data, y, scale, zero_point)
            .map_err(|e| invalid(format!("{e:?}")))
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(DynamicQuantizeLinear { kernel: crate::cpu::float_kernel(info) }))
}

/// Registers the kernel of DynamicQuantizeLinear.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    registry.register(def("DynamicQuantizeLinear", (11, None), &[("T2", &[DataType::U8])]), create)
}
