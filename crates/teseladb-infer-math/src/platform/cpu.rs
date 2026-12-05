// Origin: 6db41de705a2ebeffa1cac97e3343a62812e58046878c001e7e7aca9919ffced
// Origin: 2ea1e00c1e2d4801e23db405ff1652c1e4c4582ec7eb68a48e193ecfa76d24ed
//! The instructions of the CPU that decide the kernels (026 FR-009, FR-081), from the original's CPU description.
//!
//! The original reads the identification words of the CPU (`cpuid`) and the register state the operating system
//! saves (`xgetbv`) on x86_64, and the auxiliary vector of the kernel on aarch64. Here the standard library's feature
//! macros make those same reads, with their checks of the saved state: AVX counts only if the system saves the 256-bit
//! registers, and AVX-512F only if it saves the 512-bit ones and the mask registers. The vendor, the
//! microarchitecture and the caches the original also reads choose nothing in the floating-point products, and are
//! not read.

/// What the CPU has among the instructions the kernels use. Each field is a claim about the CPU, after the
/// original's rules for each step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuFeatures {
    /// Advanced SIMD (NEON), part of every aarch64 CPU.
    pub neon: bool,
    /// SSE2, part of every x86_64 CPU.
    pub sse2: bool,
    /// AVX with the 256-bit registers saved by the system.
    pub avx: bool,
    /// FMA3 together with AVX2, the pair the original asks for before it takes its FMA3 kernels.
    pub fma3: bool,
    /// AVX-512F with the 512-bit and mask registers saved by the system.
    pub avx512f: bool,
}

impl CpuFeatures {
    /// The instructions of the CPU this code runs on.
    #[must_use]
    pub fn detect() -> CpuFeatures {
        detect_arch()
    }

    /// The instructions both sets have.
    #[must_use]
    pub fn intersect(self, other: CpuFeatures) -> CpuFeatures {
        CpuFeatures {
            neon: self.neon && other.neon,
            sse2: self.sse2 && other.sse2,
            avx: self.avx && other.avx,
            fma3: self.fma3 && other.fma3,
            avx512f: self.avx512f && other.avx512f,
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn detect_arch() -> CpuFeatures {
    CpuFeatures {
        neon: false,
        sse2: std::arch::is_x86_feature_detected!("sse2"),
        avx: std::arch::is_x86_feature_detected!("avx"),
        fma3: std::arch::is_x86_feature_detected!("fma")
            && std::arch::is_x86_feature_detected!("avx2"),
        avx512f: std::arch::is_x86_feature_detected!("avx512f"),
    }
}

#[cfg(target_arch = "aarch64")]
fn detect_arch() -> CpuFeatures {
    CpuFeatures { neon: std::arch::is_aarch64_feature_detected!("neon"), ..CpuFeatures::default() }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn detect_arch() -> CpuFeatures {
    CpuFeatures::default()
}
