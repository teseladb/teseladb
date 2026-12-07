//! The tests of the quantization operators of the standard domain (026 T259, FR-117, FR-128): the original's tests,
//! translated one file each with its name (`quantize_linear_test.cc`), and the routines of QLinearConv
//! (`qlinearconv_paths`).

mod constant_inputs;
mod conv_integer;
mod dynamic_quantize_linear;
mod matmul_integer;
mod matmul_integer_edges;
mod qlinearconv_edges;
mod qlinearconv_op;
mod qlinearconv_paths;
mod quant_params;
mod quantize_linear;
mod quantize_linear_edges;
mod quantize_linear_matmul;
mod split;
