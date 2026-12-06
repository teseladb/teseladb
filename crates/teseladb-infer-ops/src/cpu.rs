//! The math kernels a kernel computes with (026 FR-081, FR-121): those of the CPU the model is prepared for, which the
//! preparation hands each kernel through [`KernelInfo::cpu`], as the original's kernels read the CPU of their session
//! when they are built. The prepared model, the bound of its memory and its kernels then agree on the layout of every
//! weight.

use teseladb_infer::exec::KernelInfo;
use teseladb_infer::plan::cpu_adjust::CpuTarget;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::QuantKernel;

/// The target of the math kernels `float` and `quant`: whether the product of an unsigned byte by a signed one
/// saturates in 16 bits is the quantized kernel's.
#[must_use]
pub fn cpu_target(float: FloatKernel, quant: QuantKernel) -> CpuTarget {
    CpuTarget::new(float.name(), quant.name(), quant.saturates(false, true))
}

/// The target of the fastest math kernels of this CPU, the one the node prepares its models for.
#[must_use]
pub fn detected_cpu() -> CpuTarget {
    cpu_target(FloatKernel::detect(), QuantKernel::detect())
}

/// The floating-point kernel of the target of `info`; the portable one when this CPU does not have it.
pub(crate) fn float_kernel(info: &KernelInfo<'_>) -> FloatKernel {
    FloatKernel::by_name(info.cpu().float_kernel()).unwrap_or_else(FloatKernel::scalar)
}

/// The 8-bit kernel of the target of `info`; the portable one when this CPU does not have it.
pub(crate) fn quant_kernel(info: &KernelInfo<'_>) -> QuantKernel {
    QuantKernel::by_name(info.cpu().quant_kernel()).unwrap_or_else(QuantKernel::scalar)
}
