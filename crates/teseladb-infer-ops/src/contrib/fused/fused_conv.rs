// Origin: 7589da8d6cba09089097ea25360ec02f1ca0f75d3690d3da90289d0d0cda93f6
//! FusedConv of the original's own domain on float (026 T264, FR-117), the original's `FusedConvFloat`: the kernel of
//! Conv (`nn::conv::convolution`) with the activation of the node ([`fused_activation`]) and its sum input `Z`. The
//! channels-last `NhwcFusedConv`, registered only in builds with KleidiAI, stays out.

use teseladb_infer::exec::{KernelError, KernelInfo, OpKernel};

use super::fused_activation::fused_activation;
use crate::nn::conv::convolution::create_with_activation;

pub(super) fn create_fused_conv(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create_with_activation(info, fused_activation(info)?)
}
