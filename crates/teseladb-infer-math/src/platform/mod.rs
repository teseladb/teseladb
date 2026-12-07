// Origin: 93f4874452958eedbc6a532031b93c8fb572d39afe101436f04dbd79a0fb0d73
// Origin: 24f65d23f6ab83b812049c55d19583f27c471bde077a1d66f1db42e0b5e8ab97
//! The instructions of the CPU the node runs on, and the choice of kernels it allows (026 FR-009, FR-081), from the
//! original's platform table.
//!
//! The original fills one table of function pointers when the library loads: each slot starts with the kernel every
//! CPU of the architecture runs and is replaced step by step as the CPU shows more instructions. Here each family of
//! kernels has its choice type, which only [`FloatKernel::available`], [`FloatKernel::detect`] and
//! [`FloatKernel::by_name`] build, so a kernel never runs on a CPU without its instructions. The node keeps the one
//! [`FloatKernel::detect`] gives when it starts; the tests and the gates force each one the CPU has by its name.
//!
//! - [`cpu`], the detection of the instructions.
//! - [`cores`], the aarch64 cores with narrow loads.
//! - [`cache`], the size of the second-level cache, which sizes the blocks of the attention by blocks.
//! - [`FloatKernel`], the kernels of the `f32` and `f64` matrix products, in the original's order: on x86_64 SSE2,
//!   then AVX if the system saves its registers, then FMA3 if the CPU also has AVX2, then AVX-512F inside the FMA3
//!   step; on aarch64 NEON.

pub mod cache;
pub mod cores;
pub mod cpu;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

pub use cpu::CpuFeatures;

pub(crate) use choice::FloatChoice;

mod choice {
    /// The kernels of a family, as the dispatch of [`crate::gemm`] matches them. Its module is private: outside the
    /// crate a kernel is a [`super::FloatKernel`], which only exists for the kernels the CPU has.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum FloatChoice {
        Scalar,
        #[cfg(target_arch = "aarch64")]
        Neon,
        #[cfg(target_arch = "x86_64")]
        Sse2,
        #[cfg(target_arch = "x86_64")]
        Avx,
        #[cfg(target_arch = "x86_64")]
        Fma3,
        #[cfg(target_arch = "x86_64")]
        Avx512F,
    }
}

/// The kernel of the floating-point matrix products (`sgemm`, `dgemm`), among those the CPU has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FloatKernel(FloatChoice);

impl FloatKernel {
    /// The names of every kernel of the family on any architecture, the scalar one first.
    pub const NAMES: [&'static str; 6] = ["scalar", "neon", "sse2", "avx", "fma3", "avx512f"];

    /// The scalar kernel, which every CPU has.
    #[must_use]
    pub fn scalar() -> FloatKernel {
        FloatKernel(FloatChoice::Scalar)
    }

    /// The fastest kernel the CPU has, chosen once when the node starts.
    #[must_use]
    pub fn detect() -> FloatKernel {
        FloatKernel::available().pop().unwrap_or_else(FloatKernel::scalar)
    }

    /// Every kernel the CPU has, the scalar one first and the fastest last.
    #[must_use]
    pub fn available() -> Vec<FloatKernel> {
        FloatKernel::available_with(CpuFeatures::detect())
    }

    /// The kernels a CPU with `features` would have, among those this CPU has: a test asks for fewer instructions
    /// than the CPU has this way, never for more.
    #[must_use]
    pub fn available_with(features: CpuFeatures) -> Vec<FloatKernel> {
        let f = features.intersect(CpuFeatures::detect());
        let mut kernels = vec![FloatKernel::scalar()];
        #[cfg(target_arch = "aarch64")]
        if f.neon {
            kernels.push(FloatKernel(FloatChoice::Neon));
        }
        #[cfg(target_arch = "x86_64")]
        if f.sse2 {
            kernels.push(FloatKernel(FloatChoice::Sse2));
            if f.avx {
                kernels.push(FloatKernel(FloatChoice::Avx));
                if f.fma3 {
                    kernels.push(FloatKernel(FloatChoice::Fma3));
                    if f.avx512f {
                        kernels.push(FloatKernel(FloatChoice::Avx512F));
                    }
                }
            }
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let _ = f;
        kernels
    }

    /// The kernel of that name if the CPU has it: how the tests and the gates force one.
    #[must_use]
    pub fn by_name(name: &str) -> Option<FloatKernel> {
        FloatKernel::available().into_iter().find(|k| k.name() == name)
    }

    /// Its name in the logs and the gates, one of [`FloatKernel::NAMES`].
    #[must_use]
    pub fn name(self) -> &'static str {
        match self.0 {
            FloatChoice::Scalar => "scalar",
            #[cfg(target_arch = "aarch64")]
            FloatChoice::Neon => "neon",
            #[cfg(target_arch = "x86_64")]
            FloatChoice::Sse2 => "sse2",
            #[cfg(target_arch = "x86_64")]
            FloatChoice::Avx => "avx",
            #[cfg(target_arch = "x86_64")]
            FloatChoice::Fma3 => "fma3",
            #[cfg(target_arch = "x86_64")]
            FloatChoice::Avx512F => "avx512f",
        }
    }

    /// The kernel as the dispatch of [`crate::gemm`] matches it.
    pub(crate) fn choice(self) -> FloatChoice {
        self.0
    }
}
