// Origin: 8f8fabab2424f10c5f8f600de2bf5d3d77095456af3ed0a7496a2dec23bb9dad
//! FusedMatMul and TransposeMatMul of the original's own domain (026 T264, FR-117): the original registers its
//! `MatMul<float>` and `MatMul<double>` for them, whose attributes `transA`, `transB`, `transBatchA`, `transBatchB` and
//! `alpha` the kernel of MatMul (`math::linalg::matmul`) reads; TransposeMatMul stays for older models, on float.

pub(super) use crate::math::linalg::matmul::create as create_fused_matmul;
