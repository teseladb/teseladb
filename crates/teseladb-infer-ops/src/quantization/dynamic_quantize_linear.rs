// Origin: 8a7838a93c61859b05d40ae19f6f763af1111e3faceb8dfa897c3a095dff5393
// Origin: 736e88432b4bcbbfba892113c4a172a93733a377139f0679f3f078974de40dac
//! DynamicQuantizeLinear of the standard domain (026 T260, FR-117), from the original's `dynamicquantizelinear.cc`
//! and `.h`: the scale and zero point of `u8` from the minimum and maximum of the input, widened to hold zero
//! (`GetQuantizationParameter`), then the input quantized with them (`ParQuantizeLinearStd`). Both helpers come from
//! the original's `core/util/qmath.h`, translated in [`super::qmath`].

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, TensorError, TensorShape};
use teseladb_infer_math::platform::FloatKernel;

use super::common::{def, invalid};
use super::qmath::{get_quantization_parameter, par_quantize_linear_std};

/// The kernel of DynamicQuantizeLinear.
struct DynamicQuantizeLinear {
    kernel: FloatKernel,
}

impl OpKernel for DynamicQuantizeLinear {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let parallel = ctx.parallel();
        let x = ctx.required_input(0)?;
        let x_data = x.as_slice::<f32>()?;
        let (scale, zero_point) = get_quantization_parameter::<u8>(parallel, self.kernel, x_data);
        let scalar =
            TensorShape::new(&[]).map_err(TensorError::from).map_err(KernelError::Tensor)?;
        ctx.required_output(1, scalar)?.as_mut_slice::<f32>()?[0] = scale;
        ctx.required_output(2, scalar)?.as_mut_slice::<u8>()?[0] = zero_point;
        let y = ctx.required_output(0, *x.shape())?.as_mut_slice::<u8>()?;
        par_quantize_linear_std(parallel, self.kernel, x_data, y, scale, zero_point)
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
