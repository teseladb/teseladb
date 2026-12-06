//! The tests of the original for the fused activations and products of its own domain, and for the old experimental
//! operators it registers in the standard domain (026 T263, FR-117, FR-128), translated from its `test/contrib_ops`,
//! one part per file of the original: `activation_op_test.cc` (ScaledTanh, ParametricSoftplus, Gelu, QuickGelu and
//! ThresholdedRelu of versions 1 to 9), `dynamic_slice_op_test.cc`, `element_wise_ops_test.cc` (Affine, Scale and
//! BiasGelu), `fastgelu_op_test.cc`, `fused_conv_test.cc` and `fused_matmul_op_test.cc` (FusedMatMul; TransposeMatMul
//! has no test of its own in the original, so its test runs the same cases against the plain product). The original has no test of FusedGemm on the CPU; its comparison with a
//! plain reference is with the kernels. The tests the original runs at opset 1 of the standard domain (DynamicSlice
//! and ThresholdedRelu of versions 1 to 9) run at the lowest opset the executor loads, 7, where the same versions
//! resolve.
//! Out with their type (16-bit floats and bfloat16 are not element types of the executor, nor are strings, and
//! `import/runtime-ops.tsv` keeps these operators of float, of double for FusedMatMul): Gelu_bfloat16,
//! FastGeluWithBias_bfloat16, FastGeluWithoutBias_bfloat16, FastGeluWithBiasFloat16_2 to _8,
//! FastGeluWithoutBiasFloat16_2 to _8, FastGeluWithBias_BFloat16, BiasGeluTest.MLFloat16, BiasGeluTest.BFloat16,
//! Float16_NoTranspose, BFloat16_NoTranspose, ComplexMul_fp16, ComplexMulConj_fp16; the string run of
//! dynamic_slice_varied_types; and the run of 16-bit floats of each call of `RunConvOp`.
//! Out with their execution provider (they run only on CUDA, DNNL or with KleidiAI's channels-last convolution):
//! FastGeluWithBias_Double, ComplexMul, ComplexMulConj, Conv2D_Bias_Z_Relu, Cpu_NhwcConv2D_Bias_Z_Relu,
//! Cpu_NhwcConv2D_Z_Relu_Batch2, Cpu_NhwcConv2D_AutoPadSameUpper, Cpu_NhwcDepthwiseConv2D_SymmetricPadding,
//! Cpu_NhwcDepthwiseConv2D_Relu_NegativePreActivation.

mod activation_op;
mod dynamic_slice_op;
mod element_wise_ops;
mod fastgelu_op;
mod fused_conv;
mod fused_matmul_op;
