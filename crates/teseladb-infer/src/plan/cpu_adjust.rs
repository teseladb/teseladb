// Origin: fe89df5e8a0c52571c02fc1f50d37c0086965993f0f92658d997db62ca9a6e79
// Origin: 955d74b90d969bc454999db8e630f830517cb398947a3b465176d479cca02fe7
// Origin: a4cb49c2910de97cafffc08413c2b1a6e4a5e6189d34979d04f99ce653df5cfe
// Origin: be1fa41e7074f86fe98afa6cbd77de8fcc149d4dbf3e831eda8357efa28cee4d
//! The CPU a model is prepared for, and the adjustment of its weights to it (026 FR-081, FR-121).
//!
//! The crate reads no CPU: the server gives the math kernels the node chose when it started ([`CpuTarget`]), by the
//! names the math crate gives them, and whether the product of an unsigned byte by a signed one adds each pair of
//! products in 16 bits with saturation there (x86_64 SSE4.1, AVX2 and AVX-512 without VNNI).
//!
//! Where it does, the original turns the constant `i8` weights of the 8-bit products into `u8` before it prepares the
//! model, so that the products run unsigned by unsigned and no sum saturates. It does so only on x86_64, and here too,
//! whatever the target claims. The original does it only when a session option asks for it; the specification asks
//! for it on every such node. Per operator, the input of the weight and that of its zero point:
//!
//! | Operator | Domain | Versions | Weight | Zero point |
//! |----------|--------|----------|--------|------------|
//! | `QAttention` | contrib | 1 | 1 | 7 |
//! | `MatMulIntegerToFloat` | contrib | 1 | 1 | 5 |
//! | `DynamicQuantizeMatMul` | contrib | 1 | 1 | 3 |
//! | `QGemm` | contrib | 1 | 3 | 5 |
//! | `MatMulInteger` | standard | 10 | 1 | 3 |
//! | `QLinearMatMul` | standard | 10 | 3 | 5 |
//! | `QLinearConv` | standard | 10 | 3 | 5 |
//! | `DequantizeLinear` | contrib | 10, 13 | 0 | 2 |
//!
//! A weight converts when it is a constant of `i8` and its zero point, if
//! the node has one, is too; and only when one of its values is outside `[-64, 64]`, since a weight of seven bits
//! cannot make a sum saturate. Each byte gets its top bit flipped, which adds 128; the zero point too, or one of 128
//! when the node had none. `DynamicQuantizeLSTM`, which the original converts with its two weights, is not in the set of
//! operators of the executor.

/// The math kernels of the CPU a model is prepared for, by the names the math crate gives them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CpuTarget {
    float_kernel: &'static str,
    quant_kernel: &'static str,
    u8s8_saturates: bool,
}

/// The name of the portable kernels in both families.
const PORTABLE: &str = "scalar";

impl CpuTarget {
    /// The CPU whose floating-point products run on `float_kernel` and 8-bit products on `quant_kernel`, and where the
    /// product of an unsigned byte by a signed one saturates in 16 bits (`u8s8_saturates`).
    #[must_use]
    pub fn new(
        float_kernel: &'static str,
        quant_kernel: &'static str,
        u8s8_saturates: bool,
    ) -> CpuTarget {
        CpuTarget { float_kernel, quant_kernel, u8s8_saturates }
    }

    /// The portable kernels, which every CPU has and which never saturate.
    #[must_use]
    pub fn portable() -> CpuTarget {
        CpuTarget::new(PORTABLE, PORTABLE, false)
    }

    /// The kernel of the floating-point products.
    #[must_use]
    pub fn float_kernel(&self) -> &'static str {
        self.float_kernel
    }

    /// The kernel of the 8-bit products.
    #[must_use]
    pub fn quant_kernel(&self) -> &'static str {
        self.quant_kernel
    }

    /// Whether the preparation turns the constant `i8` weights of the 8-bit products into `u8`: on x86_64, where the
    /// product of an unsigned byte by a signed one saturates.
    #[must_use]
    pub fn converts_i8_weights(&self) -> bool {
        cfg!(target_arch = "x86_64") && self.u8s8_saturates
    }
}
