//! SIMD kernels of the static model (D-151), each with its scalar version, under Miri in the gates
//! (`scripts/miri-embed.sh`).
//!
//! A kernel adds a batch of weighted int8 rows to the i32 accumulators: [`neon`] on AArch64, [`sse2`] and [`avx2`] on
//! x86_64, and the scalar sum ([`super::pool::add_row`]) elsewhere. The node chooses one when it starts
//! ([`RowSums::detect`]) and keeps it with the model; the tests and the gates can force each one the CPU has
//! ([`RowSums::available`]). Integer addition is exact and associative, so every kernel gives the same accumulators as
//! the scalar one, and wraps the same way on inputs past [`super::MAX_TOKENS`].
//!
//! `unsafe` here (D-151 of the architecture decisions): the calls of the kernels, which are functions of their target
//! feature. NEON and SSE2 are part of every CPU of their architecture, and only a [`RowSums`] built after detecting AVX2
//! on the CPU calls the AVX2 kernel. The loads and stores of each kernel are in its own file, with their reasons.
#![allow(unsafe_code)]

#[cfg(target_arch = "x86_64")]
mod avx2;
#[cfg(target_arch = "aarch64")]
mod neon;
#[cfg(target_arch = "x86_64")]
mod sse2;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

/// Rows a kernel takes in one call.
pub const BATCH: usize = 32;

/// One row of a batch: its int8 values and the weight of its token.
pub type WeightedRow<'a> = (&'a [i8], u8);

/// The bytes of the `embeddings` tensor of a model file as its int8 values, without copying them: each byte is the
/// two's complement of its value, as the file stores it.
#[must_use]
pub fn int8_rows(bytes: &[u8]) -> &[i8] {
    // SAFETY: `i8` and `u8` have the same size and alignment and every bit pattern is a valid value of both, so the
    // pointer and length of `bytes` describe `bytes.len()` initialized `i8` values for the same lifetime; the result is
    // a shared borrow of `bytes`, which nothing writes while it lives.
    unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<i8>(), bytes.len()) }
}

/// The batched row sum the node runs, among those the CPU has. Only [`RowSums::scalar`], [`RowSums::detect`] and
/// [`RowSums::available`] build one, so a kernel is never run on a CPU without its instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowSums(Choice);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Scalar,
    #[cfg(target_arch = "aarch64")]
    Neon,
    #[cfg(target_arch = "x86_64")]
    Sse2,
    #[cfg(target_arch = "x86_64")]
    Avx2,
}

impl RowSums {
    /// The scalar kernel, which every CPU has.
    #[must_use]
    pub fn scalar() -> RowSums {
        RowSums(Choice::Scalar)
    }

    /// The fastest kernel the CPU has, chosen once when the node starts.
    #[must_use]
    pub fn detect() -> RowSums {
        RowSums::available().pop().unwrap_or_else(RowSums::scalar)
    }

    /// Every kernel the CPU has, the scalar one first and the fastest last.
    #[must_use]
    pub fn available() -> Vec<RowSums> {
        let mut kernels = vec![RowSums::scalar()];
        #[cfg(target_arch = "aarch64")]
        kernels.push(RowSums(Choice::Neon));
        #[cfg(target_arch = "x86_64")]
        {
            kernels.push(RowSums(Choice::Sse2));
            if std::arch::is_x86_feature_detected!("avx2") {
                kernels.push(RowSums(Choice::Avx2));
            }
        }
        kernels
    }

    /// Its name in the logs and the gates.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self.0 {
            Choice::Scalar => "scalar",
            #[cfg(target_arch = "aarch64")]
            Choice::Neon => "neon",
            #[cfg(target_arch = "x86_64")]
            Choice::Sse2 => "sse2",
            #[cfg(target_arch = "x86_64")]
            Choice::Avx2 => "avx2",
        }
    }

    /// Adds `weight × row` of each row of the batch to `acc`, with wrapping i32 arithmetic.
    ///
    /// # Panics
    ///
    /// If a row is not as long as `acc`.
    pub fn add_rows(self, acc: &mut [i32], rows: &[WeightedRow<'_>]) {
        for (row, _) in rows {
            assert_eq!(row.len(), acc.len(), "a row of another length than the accumulators");
        }
        match self.0 {
            Choice::Scalar => {
                for &(row, weight) in rows {
                    super::pool::add_row(acc, row, weight);
                }
            }
            // SAFETY: NEON is part of every AArch64 CPU.
            #[cfg(target_arch = "aarch64")]
            Choice::Neon => unsafe { neon::add_rows(acc, rows) },
            // SAFETY: SSE2 is part of every x86_64 CPU.
            #[cfg(target_arch = "x86_64")]
            Choice::Sse2 => unsafe { sse2::add_rows(acc, rows) },
            // SAFETY: a `Choice::Avx2` is built only by `available`, after detecting AVX2 on the CPU.
            #[cfg(target_arch = "x86_64")]
            Choice::Avx2 => unsafe { avx2::add_rows(acc, rows) },
        }
    }
}
