// Origin: 54b2c2dcff469b472d8d68bf34c226daad54af507c0bad0c0dcbc2c878d5d3b7
// Origin: 843ce12c5ca22558aa515814b88963f975e9629add8f1a27ef3758799ab381e6
// Origin: a3e9288ed61f9a749b81cc2b57fa0a4b74de38aaa058f4f0639ddf4c46d5efa1
// Origin: 0a81bbc2a7d648e885f45cd184c89cef25ecb51d36f05d0e88e9eb0330eeb61e
// Origin: 8869928eedae77e9b5bf8a9d046ea553c1ecbe8bbe7b1912405b09b22b7f96c9
// Origin: 8f69d9287af6020026ce3243b46641a3d853c91d4a25bb0526193a7c06e7a659
// Origin: dccd3e6e3e27cdd1662988fc1698dfa6fe1503e146ee14a7a131f7da741e0ce3
// Origin: c9538094ed6be50ca0de0e8dc27aca018a88f49dc7c91517be96445470423b18
// Origin: d53f2d8bfe2dfa1f7b2b3f4dbd16a7295f9baab8332ab24001dcfa051380521f
//! The x86_64 kernels of groups of 4, all with an unsigned `A` (the original takes a signed `A` to its portable
//! kernel on x86_64):
//!
//! - SSE2 and AVX2 with 16-bit products (`qgemm_kernel_sse.cpp`, `QgemmU8U8KernelAvx2`): both operands widened to 16
//!   bits, multiplied and added in pairs into 32 (`pmaddwd`), the pairs of each column added; both operands unsigned,
//!   a signed `B` flipped by the packing. No sum saturates.
//! - SSE4.1, AVX2 and AVX-512 with `pmaddubsw` (`qgemm_kernel_sse41.cpp`, `QgemmU8S8KernelAvx2`,
//!   `QgemmU8X8KernelAvx512Core`): an unsigned `A` by a signed `B`, two products added into 16 bits with saturation,
//!   then the two pairs of each column added into 32 (`pmaddwd` by ones). The original keeps the saturation and only
//!   counts it (`saturation_check`); so do these kernels.
//! - AVX-VNNI and AVX-512 VNNI with `vpdpbusd` (`MlasGemmU8S8KernelAvxVnni`, `MlasGemmU8S8KernelAvx512Vnni`): the 4
//!   products of each column added into its lane in 32 bits, without saturation.
//! - AVX-512 with 16-bit products of two unsigned operands (`MlasGemmU8U8KernelAvx512Core`), and AVX-VNNI-INT8 with
//!   `vpdpbuud`, `vpdpbssd` and `vpdpbsud`, which take `A` and `B` in their own signs (also a signed `A`).
//!
//! One vector holds 4, 8 or 16 columns. `unsafe`: the loads and stores through raw pointers, inside the bounds that
//! [`super::run`] checks.

/// Writes `zero`, `zero_b`, `load` and `store` for one vector type and feature.
macro_rules! x86_vector_ops {
    ($feature:literal, $v:ty, $zero:ident, $load:ident, $store:ident) => {
        #[target_feature(enable = $feature)]
        fn zero() -> $v {
            $zero()
        }

        #[target_feature(enable = $feature)]
        fn zero_b() -> $v {
            $zero()
        }

        /// # Safety
        ///
        /// `p` holds one vector of bytes.
        #[target_feature(enable = $feature)]
        unsafe fn load(p: *const u8) -> $v {
            // SAFETY: the caller's contract; an unaligned load.
            unsafe { $load(p.cast()) }
        }

        /// # Safety
        ///
        /// `p` holds one vector of 32-bit elements.
        #[target_feature(enable = $feature)]
        unsafe fn store(p: *mut i32, v: $v) {
            // SAFETY: the caller's contract; an unaligned store.
            unsafe { $store(p.cast(), v) }
        }
    };
}

/// SSE2, 16-bit products of two unsigned operands.
pub(super) mod sse2_widen {
    use std::arch::x86_64::{
        __m128i, _mm_add_epi32, _mm_castps_si128, _mm_castsi128_ps, _mm_loadu_si128,
        _mm_madd_epi16, _mm_set1_epi32, _mm_setzero_si128, _mm_shuffle_ps, _mm_storeu_si128,
        _mm_unpackhi_epi8, _mm_unpacklo_epi8,
    };

    x86_vector_ops!("sse2", __m128i, _mm_setzero_si128, _mm_loadu_si128, _mm_storeu_si128);

    #[target_feature(enable = "sse2")]
    fn dot4(acc: __m128i, a4: u32, b: __m128i) -> __m128i {
        let z = _mm_setzero_si128();
        let a16 = _mm_unpacklo_epi8(_mm_set1_epi32(a4 as i32), z);
        let m0 = _mm_castsi128_ps(_mm_madd_epi16(_mm_unpacklo_epi8(b, z), a16));
        let m1 = _mm_castsi128_ps(_mm_madd_epi16(_mm_unpackhi_epi8(b, z), a16));
        let even = _mm_castps_si128(_mm_shuffle_ps::<0b10_00_10_00>(m0, m1));
        let odd = _mm_castps_si128(_mm_shuffle_ps::<0b11_01_11_01>(m0, m1));
        _mm_add_epi32(acc, _mm_add_epi32(even, odd))
    }

    group4_kernel!(feature = "sse2", acc = __m128i, bvec = __m128i, lanes = 4);
}

/// SSE4.1 `pmaddubsw`: unsigned `A` by signed `B`.
pub(super) mod sse41_maddubs {
    use std::arch::x86_64::{
        __m128i, _mm_add_epi32, _mm_loadu_si128, _mm_madd_epi16, _mm_maddubs_epi16, _mm_set1_epi16,
        _mm_set1_epi32, _mm_setzero_si128, _mm_storeu_si128,
    };

    x86_vector_ops!("sse4.1", __m128i, _mm_setzero_si128, _mm_loadu_si128, _mm_storeu_si128);

    #[target_feature(enable = "sse4.1")]
    fn dot4(acc: __m128i, a4: u32, b: __m128i) -> __m128i {
        let pairs = _mm_maddubs_epi16(_mm_set1_epi32(a4 as i32), b);
        _mm_add_epi32(acc, _mm_madd_epi16(pairs, _mm_set1_epi16(1)))
    }

    group4_kernel!(feature = "sse4.1", acc = __m128i, bvec = __m128i, lanes = 4);
}

/// AVX2 `vpmaddubsw`: unsigned `A` by signed `B`.
pub(super) mod avx2_maddubs {
    use std::arch::x86_64::{
        __m256i, _mm256_add_epi32, _mm256_loadu_si256, _mm256_madd_epi16, _mm256_maddubs_epi16,
        _mm256_set1_epi16, _mm256_set1_epi32, _mm256_setzero_si256, _mm256_storeu_si256,
    };

    x86_vector_ops!("avx2", __m256i, _mm256_setzero_si256, _mm256_loadu_si256, _mm256_storeu_si256);

    #[target_feature(enable = "avx2")]
    fn dot4(acc: __m256i, a4: u32, b: __m256i) -> __m256i {
        let pairs = _mm256_maddubs_epi16(_mm256_set1_epi32(a4 as i32), b);
        _mm256_add_epi32(acc, _mm256_madd_epi16(pairs, _mm256_set1_epi16(1)))
    }

    group4_kernel!(feature = "avx2", acc = __m256i, bvec = __m256i, lanes = 8);
}

/// AVX2, 16-bit products of two unsigned operands.
pub(super) mod avx2_widen {
    use std::arch::x86_64::{
        __m256i, _mm_set1_epi32, _mm256_add_epi32, _mm256_castsi256_si128, _mm256_cvtepu8_epi16,
        _mm256_extracti128_si256, _mm256_hadd_epi32, _mm256_loadu_si256, _mm256_madd_epi16,
        _mm256_permute4x64_epi64, _mm256_setzero_si256, _mm256_storeu_si256,
    };

    x86_vector_ops!("avx2", __m256i, _mm256_setzero_si256, _mm256_loadu_si256, _mm256_storeu_si256);

    #[target_feature(enable = "avx2")]
    fn dot4(acc: __m256i, a4: u32, b: __m256i) -> __m256i {
        let a16 = _mm256_cvtepu8_epi16(_mm_set1_epi32(a4 as i32));
        let lo = _mm256_madd_epi16(_mm256_cvtepu8_epi16(_mm256_castsi256_si128(b)), a16);
        let hi = _mm256_madd_epi16(_mm256_cvtepu8_epi16(_mm256_extracti128_si256::<1>(b)), a16);
        // Columns 0, 1, 4, 5 | 2, 3, 6, 7, put back in order by 64-bit lanes.
        let sums = _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_hadd_epi32(lo, hi));
        _mm256_add_epi32(acc, sums)
    }

    group4_kernel!(feature = "avx2", acc = __m256i, bvec = __m256i, lanes = 8);
}

/// AVX-VNNI `vpdpbusd`: unsigned `A` by signed `B`.
pub(super) mod avx_vnni {
    use std::arch::x86_64::{
        __m256i, _mm256_dpbusd_avx_epi32, _mm256_loadu_si256, _mm256_set1_epi32,
        _mm256_setzero_si256, _mm256_storeu_si256,
    };

    x86_vector_ops!(
        "avx2,avxvnni",
        __m256i,
        _mm256_setzero_si256,
        _mm256_loadu_si256,
        _mm256_storeu_si256
    );

    #[target_feature(enable = "avx2,avxvnni")]
    fn dot4(acc: __m256i, a4: u32, b: __m256i) -> __m256i {
        _mm256_dpbusd_avx_epi32(acc, _mm256_set1_epi32(a4 as i32), b)
    }

    group4_kernel!(feature = "avx2,avxvnni", acc = __m256i, bvec = __m256i, lanes = 8);
}

/// AVX-512 `vpmaddubsw`: unsigned `A` by signed `B`.
pub(super) mod avx512_maddubs {
    use std::arch::x86_64::{
        __m512i, _mm512_add_epi32, _mm512_loadu_si512, _mm512_madd_epi16, _mm512_maddubs_epi16,
        _mm512_set1_epi16, _mm512_set1_epi32, _mm512_setzero_si512, _mm512_storeu_si512,
    };

    x86_vector_ops!(
        "avx512f,avx512bw",
        __m512i,
        _mm512_setzero_si512,
        _mm512_loadu_si512,
        _mm512_storeu_si512
    );

    #[target_feature(enable = "avx512f,avx512bw")]
    fn dot4(acc: __m512i, a4: u32, b: __m512i) -> __m512i {
        let pairs = _mm512_maddubs_epi16(_mm512_set1_epi32(a4 as i32), b);
        _mm512_add_epi32(acc, _mm512_madd_epi16(pairs, _mm512_set1_epi16(1)))
    }

    group4_kernel!(feature = "avx512f,avx512bw", acc = __m512i, bvec = __m512i, lanes = 16);
}

/// AVX-512, 16-bit products of two unsigned operands (`MlasGemmU8U8KernelAvx512Core`): each half of the vector of
/// `B` widened, multiplied by `A` and added in pairs into 32 bits, then the two pairs of each column added.
pub(super) mod avx512_widen {
    use std::arch::x86_64::{
        __m512i, _mm256_set1_epi32, _mm512_add_epi32, _mm512_castsi512_si256, _mm512_cvtepu8_epi16,
        _mm512_extracti64x4_epi64, _mm512_loadu_si512, _mm512_madd_epi16,
        _mm512_permutex2var_epi32, _mm512_setr_epi32, _mm512_setzero_si512, _mm512_storeu_si512,
    };

    x86_vector_ops!(
        "avx512f,avx512bw",
        __m512i,
        _mm512_setzero_si512,
        _mm512_loadu_si512,
        _mm512_storeu_si512
    );

    #[target_feature(enable = "avx512f,avx512bw")]
    fn dot4(acc: __m512i, a4: u32, b: __m512i) -> __m512i {
        let a16 = _mm512_cvtepu8_epi16(_mm256_set1_epi32(a4 as i32));
        // Lanes 2j and 2j + 1 of `lo` are the two pairs of column j, those of `hi` of column 8 + j.
        let lo = _mm512_madd_epi16(_mm512_cvtepu8_epi16(_mm512_castsi512_si256(b)), a16);
        let hi = _mm512_madd_epi16(_mm512_cvtepu8_epi16(_mm512_extracti64x4_epi64::<1>(b)), a16);
        let even = _mm512_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30);
        let odd = _mm512_setr_epi32(1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31);
        let sums = _mm512_add_epi32(
            _mm512_permutex2var_epi32(lo, even, hi),
            _mm512_permutex2var_epi32(lo, odd, hi),
        );
        _mm512_add_epi32(acc, sums)
    }

    group4_kernel!(feature = "avx512f,avx512bw", acc = __m512i, bvec = __m512i, lanes = 16);
}

/// Writes the module of one AVX-VNNI-INT8 kernel (`MlasGemmU8U8KernelAvx2Vnni`, `MlasGemmS8S8KernelAvx2Vnni`,
/// `MlasGemmS8U8KernelAvx2Vnni`): the 4 products of each column added into its lane in 32 bits, without saturation,
/// by `$dot` with the bytes of `A` as its first operand.
macro_rules! vnni_int8_kernel {
    ($name:ident, $dot:ident) => {
        pub(super) mod $name {
            use std::arch::x86_64::{
                __m256i, _mm256_loadu_si256, _mm256_set1_epi32, _mm256_setzero_si256,
                _mm256_storeu_si256, $dot,
            };

            x86_vector_ops!(
                "avx2,avxvnniint8",
                __m256i,
                _mm256_setzero_si256,
                _mm256_loadu_si256,
                _mm256_storeu_si256
            );

            #[target_feature(enable = "avx2,avxvnniint8")]
            fn dot4(acc: __m256i, a4: u32, b: __m256i) -> __m256i {
                $dot(acc, _mm256_set1_epi32(a4 as i32), b)
            }

            group4_kernel!(feature = "avx2,avxvnniint8", acc = __m256i, bvec = __m256i, lanes = 8);
        }
    };
}

vnni_int8_kernel!(vnni_int8_uu, _mm256_dpbuud_epi32);
vnni_int8_kernel!(vnni_int8_ss, _mm256_dpbssd_epi32);
vnni_int8_kernel!(vnni_int8_su, _mm256_dpbsud_epi32);

/// AVX-512 `vpdpbusd`: unsigned `A` by signed `B`.
pub(super) mod avx512_vnni {
    use std::arch::x86_64::{
        __m512i, _mm512_dpbusd_epi32, _mm512_loadu_si512, _mm512_set1_epi32, _mm512_setzero_si512,
        _mm512_storeu_si512,
    };

    x86_vector_ops!(
        "avx512f,avx512vnni",
        __m512i,
        _mm512_setzero_si512,
        _mm512_loadu_si512,
        _mm512_storeu_si512
    );

    #[target_feature(enable = "avx512f,avx512vnni")]
    fn dot4(acc: __m512i, a4: u32, b: __m512i) -> __m512i {
        _mm512_dpbusd_epi32(acc, _mm512_set1_epi32(a4 as i32), b)
    }

    group4_kernel!(feature = "avx512f,avx512vnni", acc = __m512i, bvec = __m512i, lanes = 16);
}
