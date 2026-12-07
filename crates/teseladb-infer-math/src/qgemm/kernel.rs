// Origin: de474fd9cb3ba38ab02c9f6d97400038d719f63e80d7d2dd583bca03f7ed81da
// Origin: 93f4874452958eedbc6a532031b93c8fb572d39afe101436f04dbd79a0fb0d73
// Origin: db59b5283754d7e323a96d8f4014c4e2c3ba78e892062185091fe66e378c821c
//! The kernels of the 8-bit products and which one runs each combination of signs, as the original's
//! `MlasGemmQuantGetDispatch` and the dispatch tables its platform fills for each instruction set.
//!
//! A [`QuantKernel`] is one level of the instruction sets of the CPU, with the two x86_64 extensions that the original
//! checks apart from its ladder (AVX-VNNI-INT8 and AMX); with the signs of `A` and `B` it gives a [`Path`], the kernel
//! that runs the product. Each level takes what the original's level takes and leaves the rest where the original
//! leaves it:
//!
//! - aarch64, NEON: unsigned `A` by any `B`, and signed by signed; a signed `A` by an unsigned `B` goes to the
//!   portable kernel. With the dot instructions: signed by signed with `SDOT`, the rest with `UDOT`. With I8MM:
//!   signed by signed with `SMMLA`, an unsigned `A` with `UMMLA`, a signed `A` by an unsigned `B` with `UDOT`.
//! - x86_64, SSE2: an unsigned `A` by any `B`; a signed `A` goes to the portable kernel on every x86_64 level. SSE4.1
//!   and AVX2 take an unsigned `A` by a signed `B` with `pmaddubsw`, AVX-VNNI and AVX-512 VNNI with `vpdpbusd`,
//!   AVX-512 (core) with the 512-bit `vpmaddubsw`; an unsigned `B` goes to the AVX2 kernel of 16-bit products, and
//!   from AVX-512 (core) up to its 512-bit one.
//! - x86_64 with AVX2 and AVX-VNNI-INT8 (checked after AVX-512, as the original does): unsigned by unsigned with
//!   `vpdpbuud`, signed by signed with `vpdpbssd`, a signed `A` by an unsigned `B` with `vpdpbsud`; an unsigned `A` by a
//!   signed `B` stays on its level. With AMX on top (checked last), an unsigned `A` by a signed `B` goes to `tdpbusd`,
//!   once the Linux kernel allows the process its tiles.
//!
//! `pmaddubsw` adds two products into 16 bits with saturation, and the original keeps that: those kernels saturate
//! ([`QuantKernel::saturates`]). The kernels that need both operands of one sign take a byte of the other sign with
//! its top bit flipped and its zero point moved by 128, which gives the same differences `x - zero point`.

use std::fmt;

/// The levels of instruction sets of the 8-bit products.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum QuantChoice {
    /// The portable kernel.
    Scalar,
    /// aarch64 NEON.
    #[cfg(target_arch = "aarch64")]
    Neon,
    /// aarch64 NEON with `UDOT` and `SDOT`.
    #[cfg(target_arch = "aarch64")]
    Dot,
    /// aarch64 NEON with `UMMLA` and `SMMLA`.
    #[cfg(target_arch = "aarch64")]
    I8mm,
    /// x86_64 SSE2.
    #[cfg(target_arch = "x86_64")]
    Sse2,
    /// x86_64 SSE4.1.
    #[cfg(target_arch = "x86_64")]
    Sse41,
    /// x86_64 AVX2.
    #[cfg(target_arch = "x86_64")]
    Avx2,
    /// x86_64 AVX-VNNI.
    #[cfg(target_arch = "x86_64")]
    AvxVnni,
    /// x86_64 AVX-512 F, BW, DQ and VL.
    #[cfg(target_arch = "x86_64")]
    Avx512Core,
    /// x86_64 AVX-512 with VNNI.
    #[cfg(target_arch = "x86_64")]
    Avx512Vnni,
}

/// The kernel that runs one product.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Path {
    /// The portable kernel (`MlasGemmQuantDispatchDefault`).
    Scalar,
    /// NEON, 16-bit products (`QgemmU8X8KernelNeon`, `QgemmS8S8KernelNeon`).
    #[cfg(target_arch = "aarch64")]
    NeonWiden,
    /// `UDOT` (`QgemmU8X8KernelUdot`).
    #[cfg(target_arch = "aarch64")]
    Udot,
    /// `SDOT` (`QgemmS8S8KernelSdot`).
    #[cfg(target_arch = "aarch64")]
    Sdot,
    /// `UMMLA` (`QgemmU8X8KernelUmmla`).
    #[cfg(target_arch = "aarch64")]
    Ummla,
    /// `SMMLA` (`QgemmS8S8KernelSmmla`).
    #[cfg(target_arch = "aarch64")]
    Smmla,
    /// SSE2, 16-bit products (`qgemm_kernel_sse.cpp`).
    #[cfg(target_arch = "x86_64")]
    Sse2Widen,
    /// SSE4.1 `pmaddubsw` (`qgemm_kernel_sse41.cpp`).
    #[cfg(target_arch = "x86_64")]
    Sse41Maddubs,
    /// AVX2 `vpmaddubsw` (`QgemmU8S8KernelAvx2`).
    #[cfg(target_arch = "x86_64")]
    Avx2Maddubs,
    /// AVX2, 16-bit products (`QgemmU8U8KernelAvx2`).
    #[cfg(target_arch = "x86_64")]
    Avx2Widen,
    /// AVX-VNNI `vpdpbusd` (`MlasGemmU8S8KernelAvxVnni`).
    #[cfg(target_arch = "x86_64")]
    AvxVnni,
    /// AVX-512 `vpmaddubsw` (`QgemmU8X8KernelAvx512Core`).
    #[cfg(target_arch = "x86_64")]
    Avx512Maddubs,
    /// AVX-512 `vpdpbusd` (`MlasGemmU8S8KernelAvx512Vnni`).
    #[cfg(target_arch = "x86_64")]
    Avx512Vnni,
    /// AVX-512, 16-bit products (`MlasGemmU8U8KernelAvx512Core`).
    #[cfg(target_arch = "x86_64")]
    Avx512Widen,
    /// AVX-VNNI-INT8 `vpdpbuud` (`MlasGemmU8U8KernelAvx2Vnni`).
    #[cfg(target_arch = "x86_64")]
    VnniInt8Uu,
    /// AVX-VNNI-INT8 `vpdpbssd` (`MlasGemmS8S8KernelAvx2Vnni`).
    #[cfg(target_arch = "x86_64")]
    VnniInt8Ss,
    /// AVX-VNNI-INT8 `vpdpbsud` (`MlasGemmS8U8KernelAvx2Vnni`).
    #[cfg(target_arch = "x86_64")]
    VnniInt8Su,
    /// AMX `tdpbusd` (`MlasGemmU8S8DispatchAmx`).
    #[cfg(target_arch = "x86_64")]
    Amx,
}

/// The signs the kernel of a path multiplies, `(A, B)`; `None` for the portable kernel, which takes them as they are.
impl Path {
    pub(crate) fn domain(self) -> Option<(bool, bool)> {
        match self {
            Path::Scalar => None,
            #[cfg(target_arch = "aarch64")]
            Path::NeonWiden | Path::Sdot | Path::Smmla => Some((true, true)),
            #[cfg(target_arch = "aarch64")]
            Path::Udot | Path::Ummla => Some((false, false)),
            #[cfg(target_arch = "x86_64")]
            Path::Sse2Widen | Path::Avx2Widen | Path::Avx512Widen | Path::VnniInt8Uu => {
                Some((false, false))
            }
            #[cfg(target_arch = "x86_64")]
            Path::VnniInt8Ss => Some((true, true)),
            #[cfg(target_arch = "x86_64")]
            Path::VnniInt8Su => Some((true, false)),
            #[cfg(target_arch = "x86_64")]
            Path::Sse41Maddubs
            | Path::Avx2Maddubs
            | Path::AvxVnni
            | Path::Avx512Maddubs
            | Path::Avx512Vnni
            | Path::Amx => Some((false, true)),
        }
    }

    /// The rows of the output one call of the kernel computes, the `StrideM` of the original's dispatch the path
    /// runs under: the portable one 16, `MlasGemmU8X8DispatchNeon` and `MlasGemmX8S8DispatchNeon` 4, `UDOT`, `SDOT`,
    /// `UMMLA` and `SMMLA` 8, SSE2 and SSE4.1 1, the AVX2 dispatches (also with the AVX-VNNI and AVX-512 kernels) 6,
    /// AVX-VNNI-INT8 4 and AMX 32.
    pub(crate) fn stride_m(self) -> usize {
        match self {
            Path::Scalar => 16,
            #[cfg(target_arch = "aarch64")]
            Path::NeonWiden => 4,
            #[cfg(target_arch = "aarch64")]
            Path::Udot | Path::Sdot | Path::Ummla | Path::Smmla => 8,
            #[cfg(target_arch = "x86_64")]
            Path::Sse2Widen | Path::Sse41Maddubs => 1,
            #[cfg(target_arch = "x86_64")]
            Path::Avx2Maddubs
            | Path::Avx2Widen
            | Path::AvxVnni
            | Path::Avx512Maddubs
            | Path::Avx512Vnni
            | Path::Avx512Widen => 6,
            #[cfg(target_arch = "x86_64")]
            Path::VnniInt8Uu | Path::VnniInt8Ss | Path::VnniInt8Su => 4,
            #[cfg(target_arch = "x86_64")]
            Path::Amx => 32,
        }
    }

    /// Whether the kernel adds the products of each pair of `K` in 16 bits with saturation.
    pub(crate) fn saturates(self) -> bool {
        #[cfg(target_arch = "x86_64")]
        if matches!(self, Path::Sse41Maddubs | Path::Avx2Maddubs | Path::Avx512Maddubs) {
            return true;
        }
        let _ = self;
        false
    }
}

/// The x86_64 extensions the original checks apart from its ladder; both `false` on any other machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Extras {
    /// AVX-VNNI-INT8.
    pub(crate) vnni_int8: bool,
    /// AMX-TILE and AMX-INT8, with the tiles allowed to the process.
    pub(crate) amx: bool,
}

/// One kernel of the 8-bit products, built only for instructions the CPU has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QuantKernel {
    level: QuantChoice,
    ext: Extras,
}

impl fmt::Display for QuantKernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl QuantKernel {
    /// The names of every kernel on any machine.
    pub const NAMES: [&'static str; 12] = [
        "scalar",
        "neon",
        "dot",
        "i8mm",
        "sse2",
        "sse41",
        "avx2",
        "avxvnni",
        "avx512core",
        "avx512vnni",
        "avxvnniint8",
        "amx",
    ];

    /// The portable kernel.
    #[must_use]
    pub fn scalar() -> QuantKernel {
        QuantKernel { level: QuantChoice::Scalar, ext: Extras::default() }
    }

    /// The fastest kernel of this CPU.
    #[must_use]
    pub fn detect() -> QuantKernel {
        Self::available().into_iter().last().unwrap_or_else(Self::scalar)
    }

    /// The kernels of this CPU, the portable one first and the fastest last: each level of the ladder, then the top
    /// level with AVX-VNNI-INT8, then with AMX, as far as the CPU has them.
    #[must_use]
    pub fn available() -> Vec<QuantKernel> {
        let mut out = vec![QuantKernel::scalar()];
        let levels = detected();
        out.extend(levels.iter().map(|&level| QuantKernel { level, ext: Extras::default() }));
        // The extensions exist on x86_64 alone; elsewhere they are never found, and their code is built only there.
        #[cfg(target_arch = "x86_64")]
        if let Some(&level) = levels.last() {
            let found = detected_extras();
            if found.vnni_int8 {
                out.push(QuantKernel { level, ext: Extras { vnni_int8: true, amx: false } });
            }
            if found.amx {
                out.push(QuantKernel { level, ext: found });
            }
        }
        out
    }

    /// The kernel of a name of [`QuantKernel::NAMES`], if this CPU has it.
    #[must_use]
    pub fn by_name(name: &str) -> Option<QuantKernel> {
        Self::available().into_iter().find(|k| k.name() == name)
    }

    /// The kernel's name, one of [`QuantKernel::NAMES`].
    #[must_use]
    pub fn name(self) -> &'static str {
        #[cfg(target_arch = "x86_64")]
        if self.ext.amx {
            return Self::NAMES[11];
        }
        #[cfg(target_arch = "x86_64")]
        if self.ext.vnni_int8 {
            return Self::NAMES[10];
        }
        match self.level {
            QuantChoice::Scalar => Self::NAMES[0],
            #[cfg(target_arch = "aarch64")]
            QuantChoice::Neon => Self::NAMES[1],
            #[cfg(target_arch = "aarch64")]
            QuantChoice::Dot => Self::NAMES[2],
            #[cfg(target_arch = "aarch64")]
            QuantChoice::I8mm => Self::NAMES[3],
            #[cfg(target_arch = "x86_64")]
            QuantChoice::Sse2 => Self::NAMES[4],
            #[cfg(target_arch = "x86_64")]
            QuantChoice::Sse41 => Self::NAMES[5],
            #[cfg(target_arch = "x86_64")]
            QuantChoice::Avx2 => Self::NAMES[6],
            #[cfg(target_arch = "x86_64")]
            QuantChoice::AvxVnni => Self::NAMES[7],
            #[cfg(target_arch = "x86_64")]
            QuantChoice::Avx512Core => Self::NAMES[8],
            #[cfg(target_arch = "x86_64")]
            QuantChoice::Avx512Vnni => Self::NAMES[9],
        }
    }

    /// The level of the ladder this kernel stands on, which also picks the symmetric convolution's kernels.
    pub(crate) fn level(self) -> QuantChoice {
        self.level
    }

    /// Whether the product of these signs gives each pair of `K` saturated to 16 bits with this kernel.
    #[must_use]
    pub fn saturates(self, a_signed: bool, b_signed: bool) -> bool {
        self.path(a_signed, b_signed).saturates()
    }

    /// The rows of the output one call of the kernel computes for these signs, the original's
    /// `MlasQgemmGetKernelOutputCnt`.
    #[must_use]
    pub fn kernel_output_count(self, a_signed: bool, b_signed: bool) -> usize {
        self.path(a_signed, b_signed).stride_m()
    }

    /// The kernel that runs a product of these signs.
    pub(crate) fn path(self, a_signed: bool, b_signed: bool) -> Path {
        match self.level {
            QuantChoice::Scalar => Path::Scalar,
            #[cfg(target_arch = "aarch64")]
            QuantChoice::Neon => match (a_signed, b_signed) {
                (true, false) => Path::Scalar,
                _ => Path::NeonWiden,
            },
            #[cfg(target_arch = "aarch64")]
            QuantChoice::Dot => match (a_signed, b_signed) {
                (true, true) => Path::Sdot,
                _ => Path::Udot,
            },
            #[cfg(target_arch = "aarch64")]
            QuantChoice::I8mm => match (a_signed, b_signed) {
                (true, true) => Path::Smmla,
                (true, false) => Path::Udot,
                _ => Path::Ummla,
            },
            #[cfg(target_arch = "x86_64")]
            choice => x86_extension_path(self.ext, a_signed, b_signed)
                .unwrap_or_else(|| x86_path(choice, a_signed, b_signed)),
        }
    }
}

/// The path that AMX or AVX-VNNI-INT8 takes over from the level, in the original's order: AMX, filled last, wins.
#[cfg(target_arch = "x86_64")]
fn x86_extension_path(ext: Extras, a_signed: bool, b_signed: bool) -> Option<Path> {
    if ext.amx && !a_signed && b_signed {
        return Some(Path::Amx);
    }
    if !ext.vnni_int8 {
        return None;
    }
    match (a_signed, b_signed) {
        (false, false) => Some(Path::VnniInt8Uu),
        (true, true) => Some(Path::VnniInt8Ss),
        (true, false) => Some(Path::VnniInt8Su),
        (false, true) => None,
    }
}

/// The path of an x86_64 level other than the portable one.
#[cfg(target_arch = "x86_64")]
fn x86_path(choice: QuantChoice, a_signed: bool, b_signed: bool) -> Path {
    if a_signed {
        return Path::Scalar;
    }
    match (choice, b_signed) {
        (QuantChoice::Sse2, _) | (QuantChoice::Sse41, false) => Path::Sse2Widen,
        (QuantChoice::Sse41, true) => Path::Sse41Maddubs,
        (QuantChoice::Avx512Core | QuantChoice::Avx512Vnni, false) => Path::Avx512Widen,
        (_, false) => Path::Avx2Widen,
        (QuantChoice::Avx2, true) => Path::Avx2Maddubs,
        (QuantChoice::AvxVnni, true) => Path::AvxVnni,
        (QuantChoice::Avx512Core, true) => Path::Avx512Maddubs,
        (QuantChoice::Avx512Vnni, true) => Path::Avx512Vnni,
        (QuantChoice::Scalar, true) => Path::Scalar,
    }
}

/// The extensions this CPU has, on top of AVX2: AVX-VNNI-INT8, and AMX when the CPU has AMX-TILE and AMX-INT8, the
/// operating system saves the tile state and, on Linux, grants it to the process
/// ([`super::kernels::amx::tiles_allowed`]). The original leaves AMX out on macOS. Under Miri, none: it runs neither.
#[cfg(target_arch = "x86_64")]
fn detected_extras() -> Extras {
    use std::arch::is_x86_feature_detected as has;
    if cfg!(miri) || !has!("avx2") {
        return Extras::default();
    }
    let amx = !cfg!(target_os = "macos") && super::kernels::amx::tiles_allowed();
    Extras { vnni_int8: has!("avxvnniint8"), amx }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "dispatch_tests.rs"]
mod tests;

/// The levels this CPU has, slowest first. Under Miri, only those whose instructions Miri runs.
fn detected() -> Vec<QuantChoice> {
    let mut out = Vec::new();
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            out.push(QuantChoice::Neon);
            if !cfg!(miri) && std::arch::is_aarch64_feature_detected!("dotprod") {
                out.push(QuantChoice::Dot);
                if std::arch::is_aarch64_feature_detected!("i8mm") {
                    out.push(QuantChoice::I8mm);
                }
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::is_x86_feature_detected as has;
        if has!("sse2") {
            out.push(QuantChoice::Sse2);
        }
        if has!("sse4.1") {
            out.push(QuantChoice::Sse41);
        }
        if has!("avx2") {
            out.push(QuantChoice::Avx2);
            if !cfg!(miri) && has!("avxvnni") {
                out.push(QuantChoice::AvxVnni);
            }
            let core = has!("avx512f") && has!("avx512bw") && has!("avx512dq") && has!("avx512vl");
            if !cfg!(miri) && core {
                out.push(QuantChoice::Avx512Core);
                if has!("avx512vnni") {
                    out.push(QuantChoice::Avx512Vnni);
                }
            }
        }
    }
    out
}
