// Origin: 93f4874452958eedbc6a532031b93c8fb572d39afe101436f04dbd79a0fb0d73
//! The kernel each x86_64 level gives to each combination of signs (026 T224), as the original's platform fills its
//! dispatch tables: AVX-512 (core) moves an unsigned `B` to its 512-bit kernel of 16-bit products; AVX-VNNI-INT8,
//! checked after AVX-512, takes unsigned by unsigned, signed by signed and a signed `A` by an unsigned `B`; AMX,
//! checked last, takes an unsigned `A` by a signed `B`. These tests build every level, whether this CPU has it or
//! not: they check the choice, and the products of [`super::super::tests`] check the bits on the kernels the CPU has.
#![cfg(target_arch = "x86_64")]

use super::{Extras, Path, QuantChoice, QuantKernel};

/// The levels with AVX2, the ones the two extensions sit on.
const AVX2_LEVELS: [QuantChoice; 4] =
    [QuantChoice::Avx2, QuantChoice::AvxVnni, QuantChoice::Avx512Core, QuantChoice::Avx512Vnni];

/// The four combinations of signs, `(A, B)`.
const SIGNS: [(bool, bool); 4] = [(false, false), (false, true), (true, false), (true, true)];

fn kernel(level: QuantChoice, vnni_int8: bool, amx: bool) -> QuantKernel {
    QuantKernel { level, ext: Extras { vnni_int8, amx } }
}

#[test]
fn an_unsigned_b_on_avx512_core_takes_the_512_bit_kernel_of_16_bit_products() {
    for level in [QuantChoice::Avx512Core, QuantChoice::Avx512Vnni] {
        assert_eq!(kernel(level, false, false).path(false, false), Path::Avx512Widen, "{level:?}");
    }
    for level in [QuantChoice::Avx2, QuantChoice::AvxVnni] {
        assert_eq!(kernel(level, false, false).path(false, false), Path::Avx2Widen, "{level:?}");
    }
}

#[test]
fn avx_vnni_int8_takes_both_operands_of_one_sign_and_a_signed_a_by_an_unsigned_b() {
    for level in AVX2_LEVELS {
        let k = kernel(level, true, false);
        assert_eq!(k.path(false, false), Path::VnniInt8Uu, "{level:?}");
        assert_eq!(k.path(true, true), Path::VnniInt8Ss, "{level:?}");
        assert_eq!(k.path(true, false), Path::VnniInt8Su, "{level:?}");
        assert_eq!(k.path(false, true), kernel(level, false, false).path(false, true), "{level:?}");
    }
}

#[test]
fn amx_takes_an_unsigned_a_by_a_signed_b_and_leaves_the_rest() {
    for level in AVX2_LEVELS {
        for vnni_int8 in [false, true] {
            let k = kernel(level, vnni_int8, true);
            for (a, b) in SIGNS {
                let want = if (a, b) == (false, true) {
                    Path::Amx
                } else {
                    kernel(level, vnni_int8, false).path(a, b)
                };
                assert_eq!(k.path(a, b), want, "{level:?} int8 {vnni_int8} signs {a}/{b}");
            }
        }
    }
}

#[test]
fn the_kernels_of_the_extensions_take_their_signs_and_do_not_saturate() {
    let want = [
        (Path::Avx512Widen, (false, false)),
        (Path::VnniInt8Uu, (false, false)),
        (Path::VnniInt8Ss, (true, true)),
        (Path::VnniInt8Su, (true, false)),
        (Path::Amx, (false, true)),
    ];
    for (path, signs) in want {
        assert_eq!(path.domain(), Some(signs), "{path:?}");
        assert!(!path.saturates(), "{path:?}");
    }
}

#[test]
fn the_kernels_of_the_extensions_are_named_by_the_last_one() {
    assert_eq!(kernel(QuantChoice::Avx2, true, false).name(), "avxvnniint8");
    assert_eq!(kernel(QuantChoice::Avx512Vnni, true, true).name(), "amx");
    assert_eq!(kernel(QuantChoice::Avx512Core, false, true).name(), "amx");
    assert_eq!(kernel(QuantChoice::Avx512Core, false, false).name(), "avx512core");
    for name in ["avxvnniint8", "amx"] {
        assert!(QuantKernel::NAMES.contains(&name), "{name}");
    }
}
