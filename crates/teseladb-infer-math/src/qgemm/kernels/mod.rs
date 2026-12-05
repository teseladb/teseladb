// Origin: 9130cd6c69f2358d75bb09de981f725b70fac76fdf4838c59c65bdf30ffd0901
// Origin: 54b2c2dcff469b472d8d68bf34c226daad54af507c0bad0c0dcbc2c878d5d3b7
//! The SIMD kernels of the 8-bit products (D-151), each with the portable one beside it ([`super::scalar`]).
//!
//! Every kernel takes [`ROWS`] packed rows of `A` and one panel of `B` ([`super::pack`]) and gives the plain sums
//! `Σ a · b` of the [`ROWS`] × [`PANEL`] outputs in 32 bits. Most step through the depth one group of 4 at a time:
//! the 4 bytes of a row of `A` against the 4 bytes of each column, one vector holding the groups of 4, 8 or 16
//! columns. The I8MM kernels step 8 at a time on tiles of 2 rows by 2 columns, and the AMX one 64 at a time on tiles
//! of the whole block (module `amx`).
//!
//! `unsafe` here (D-151 of the architecture decisions): the calls of the kernels, which are functions of their target
//! feature reading and writing through raw pointers. [`run`] checks before any call that the slices hold every byte
//! the kernel reads and the outputs it writes, and only a [`Path`] of a kernel the CPU has reaches it.
#![allow(unsafe_code)]

use super::kernel::Path;
use super::pack::{GROUP_BYTES, K_ALIGN, PANEL, ROWS};

/// Writes the kernel of groups of 4 of one instruction set from its operations, which the invoking module defines
/// with its target feature: `zero()`, `zero_b()`, `load(p)` (one vector of `B` from `p`), `dot4(acc, a4, b)` (each lane of `acc`
/// plus the sum of the 4 products of the bytes of `a4` by the 4 bytes of its column in `b`) and `store(p, acc)`.
macro_rules! group4_kernel {
    (feature = $feature:literal, acc = $acc:ty, bvec = $bv:ty, lanes = $w:literal) => {
        use $crate::qgemm::pack::{GROUP_BYTES, PANEL, ROWS};

        const VECS: usize = PANEL / $w;

        /// The sums of [`ROWS`] rows of `a` by the panel `b`, into `out` ([`ROWS`] × [`PANEL`]).
        ///
        /// # Safety
        ///
        /// `a` holds `ROWS` rows of `kp` bytes, `b` holds `kp / 4` groups of the panel, `out` holds `ROWS · PANEL`
        /// elements, `kp` is a multiple of 4; the CPU has the instructions of the feature.
        #[target_feature(enable = $feature)]
        pub(in super::super) unsafe fn raw(a: *const u8, kp: usize, b: *const u8, out: *mut i32) {
            let mut acc: [[$acc; VECS]; ROWS] = [[zero(); VECS]; ROWS];
            for g in 0..kp / 4 {
                let mut bv: [$bv; VECS] = [zero_b(); VECS];
                for (j, v) in bv.iter_mut().enumerate() {
                    // SAFETY: group `g < kp / 4` of the panel, bytes `4 · lanes · j` to `4 · lanes · (j + 1) ≤ 64`.
                    *v = unsafe { load(b.add(g * GROUP_BYTES + j * $w * 4)) };
                }
                for (r, row) in acc.iter_mut().enumerate() {
                    // SAFETY: bytes `4g..4g + 4 ≤ kp` of row `r < ROWS` of `a`.
                    let a4 = unsafe { a.add(r * kp + g * 4).cast::<u32>().read_unaligned() };
                    for (x, bj) in row.iter_mut().zip(&bv) {
                        *x = dot4(*x, a4, *bj);
                    }
                }
            }
            for (r, row) in acc.iter().enumerate() {
                for (j, x) in row.iter().enumerate() {
                    // SAFETY: outputs `r · PANEL + lanes · j` to `+ lanes`, inside `ROWS · PANEL`.
                    unsafe { store(out.add(r * PANEL + j * $w), *x) };
                }
            }
        }
    };
}

/// Runs the kernel of `path` on [`ROWS`] packed rows of `a` and one panel `b` of depth `kp`, into `out`.
///
/// # Panics
///
/// If `kp` is 0 or not a multiple of [`K_ALIGN`], or a slice is shorter than the shape: the products never call it
/// so. Also for [`Path::Scalar`], which runs in safe code.
pub(crate) fn run(path: Path, a: &[u8], kp: usize, b: &[u8], out: &mut [i32; ROWS * PANEL]) {
    assert!(kp > 0 && kp.is_multiple_of(K_ALIGN), "a depth of whole groups");
    assert!(a.len() >= ROWS * kp, "rows of A shorter than the depth");
    assert!(b.len() >= kp / 4 * GROUP_BYTES, "panel of B shorter than the depth");
    let (a, b, out) = (a.as_ptr(), b.as_ptr(), out.as_mut_ptr());
    // SAFETY: the assertions above are the bounds of every kernel (it reads `ROWS` rows of `kp` bytes of `a`, the
    // `kp / 4` groups of `b`, and writes the `ROWS · PANEL` outputs); a path other than `Scalar` comes only from a
    // `QuantKernel` built after detecting its instructions.
    unsafe {
        match path {
            Path::Scalar => unreachable!("the portable kernel runs in safe code"),
            #[cfg(target_arch = "aarch64")]
            Path::NeonWiden => neon::widen::raw(a, kp, b, out),
            #[cfg(target_arch = "aarch64")]
            Path::Udot => neon::udot::raw(a, kp, b, out),
            #[cfg(target_arch = "aarch64")]
            Path::Sdot => neon::sdot::raw(a, kp, b, out),
            #[cfg(target_arch = "aarch64")]
            Path::Ummla => i8mm::raw::<false>(a, kp, b, out),
            #[cfg(target_arch = "aarch64")]
            Path::Smmla => i8mm::raw::<true>(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::Sse2Widen => x86::sse2_widen::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::Sse41Maddubs => x86::sse41_maddubs::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::Avx2Maddubs => x86::avx2_maddubs::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::Avx2Widen => x86::avx2_widen::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::AvxVnni => x86::avx_vnni::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::Avx512Maddubs => x86::avx512_maddubs::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::Avx512Vnni => x86::avx512_vnni::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::Avx512Widen => x86::avx512_widen::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::VnniInt8Uu => x86::vnni_int8_uu::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::VnniInt8Ss => x86::vnni_int8_ss::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::VnniInt8Su => x86::vnni_int8_su::raw(a, kp, b, out),
            #[cfg(target_arch = "x86_64")]
            Path::Amx => amx::raw(a, kp, b, out),
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) mod amx;
#[cfg(target_arch = "aarch64")]
mod i8mm;
#[cfg(target_arch = "aarch64")]
mod neon;
#[cfg(target_arch = "x86_64")]
mod x86;
