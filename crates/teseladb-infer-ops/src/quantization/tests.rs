//! The tests of the quantization operators of the standard domain (026 T259, FR-117, FR-128): the original's tests,
//! translated one file each with its name (`quantize_linear_test.cc`).

mod conv_integer;
mod dynamic_quantize_linear;
mod matmul_integer;
mod qlinearconv_op;
mod quantize_linear;
mod quantize_linear_matmul;
mod split;
