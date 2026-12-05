//! The conversions of 16-bit floats with the conversion instructions (026 T230): NEON's `FCVTL` and `FCVTN` and
//! F16C's `VCVTPH2PS` and `VCVTPS2PH` give the element loop's bits on every class of value (zeros, subnormals of both
//! widths, normals, the largest finite, the infinities, the NaNs and the ties of the rounding), at every alignment of
//! the buffers. The one difference is the instructions': a signaling NaN of 16 bits becomes a quiet NaN of 32.

use super::tests::Lcg;
use crate::platform::FloatKernel;

const MIRI: bool = cfg!(miri);

/// The quiet bit of an `f32` NaN.
const QUIET: u32 = 0x0040_0000;

/// Every 16-bit pattern, or a sample with every class under Miri.
fn halves() -> Vec<u16> {
    let specials = [
        0x0000, 0x8000, 0x0001, 0x8001, 0x03ff, 0x0400, 0x3c00, 0x7bff, 0xfbff, 0x7c00, 0xfc00,
        0x7c01, 0xfd55, 0x7e00, 0x7fff, 0xfe01,
    ];
    let step = if MIRI { 2_053 } else { 1 };
    (0..=u16::MAX).step_by(step).chain(specials).collect()
}

/// `f32` patterns of every class, with the ties and near-ties of the rounding to 16 bits around sampled halves.
fn floats() -> Vec<u32> {
    let mut bits = vec![
        0x0000_0000,
        0x8000_0000,
        0x0000_0001,
        0x807f_ffff,
        0x3f80_0000,
        0x477f_e000, // 65504, the largest half
        0x477f_efff, // just under the tie to infinity
        0x477f_f000, // 65520, the tie, rounds to infinity
        0xc77f_f000,
        0x3280_0000, // 2^-26, below half of the smallest half: zero
        0x3300_0000, // 2^-25, the tie between 0 and 2^-24: zero (even)
        0x3300_0001, // above it: 2^-24
        0x33c0_0000, // 3 * 2^-25, the tie between 1 and 2 units: 2 (even)
        0x3880_0000, // 2^-14, the smallest normal half
        0x387f_c000, // the largest subnormal half
        0x387f_e000, // the tie between it and the smallest normal
        0x7f80_0000,
        0xff80_0000,
        0x7fc0_0000,
        0x7f80_0001,
        0x7fa1_2345,
        0xffc0_dead,
    ];
    let step = if MIRI { 997 } else { 7 };
    for h in (0..0x7c00u16).step_by(step) {
        let f = super::cast::half_to_float(h).to_bits();
        for delta in [0x0fff, 0x1000, 0x1001] {
            bits.push(f.wrapping_add(delta));
            bits.push(f.wrapping_add(delta) | 0x8000_0000);
        }
    }
    let mut rng = Lcg::new(16);
    let draws = if MIRI { 16 } else { 1 << 14 };
    for _ in 0..draws {
        let hi = (rng.uniform(0.0, 65_536.0) as u32) << 16;
        bits.push(hi | rng.uniform(0.0, 65_536.0) as u32);
    }
    bits
}

/// How many leading elements of a buffer of `n` the kernel converts with an instruction (which quiets a signaling NaN):
/// all with NEON, the whole groups of sixteen with F16C, none with the element loop.
fn by_instruction(kernel: FloatKernel, n: usize) -> usize {
    match kernel.name() {
        "neon" => n,
        #[cfg(target_arch = "x86_64")]
        "fma3" | "avx512f" if std::arch::is_x86_feature_detected!("f16c") => n / 16 * 16,
        _ => 0,
    }
}

fn check_halves(kernel: FloatKernel, input: &[u16]) {
    let mut output = vec![f32::NAN; input.len()];
    super::half_to_float(kernel, input, &mut output).unwrap();
    let quiet = by_instruction(kernel, input.len());
    for (i, (&h, &f)) in input.iter().zip(&output).enumerate() {
        let mut expected = super::cast::half_to_float(h).to_bits();
        if i < quiet && f32::from_bits(expected).is_nan() {
            expected |= QUIET;
        }
        assert_eq!(f.to_bits(), expected, "{} half {h:04x} @{i} of {}", kernel.name(), input.len());
    }
}

fn check_floats(kernel: FloatKernel, input: &[f32]) {
    let mut output = vec![0x5555u16; input.len()];
    super::float_to_half(kernel, input, &mut output).unwrap();
    for (i, (&f, &h)) in input.iter().zip(&output).enumerate() {
        let expected = super::cast::float_to_half(f);
        assert_eq!(
            h,
            expected,
            "{} float {:08x} @{i} of {}",
            kernel.name(),
            f.to_bits(),
            input.len()
        );
    }
}

#[test]
fn halves_to_floats_as_the_element_loop() {
    let input = halves();
    for kernel in FloatKernel::available() {
        check_halves(kernel, &input);
    }
}

#[test]
fn floats_to_halves_as_the_element_loop() {
    let input: Vec<f32> = floats().into_iter().map(f32::from_bits).collect();
    for kernel in FloatKernel::available() {
        check_floats(kernel, &input);
    }
}

/// Every start within a vector's alignment and every length up to past two vectors: the leading and trailing
/// partial vectors of the NEON kernels and the element loop after the groups of F16C.
#[test]
fn every_alignment_and_length() {
    let halves: Vec<u16> =
        (0..40u16).map(|i| if i % 5 == 2 { 0x7c01 } else { 0x3c00 + i * 37 }).collect();
    let floats: Vec<f32> =
        halves.iter().map(|&h| super::cast::half_to_float(h) * 1.000_1).collect();
    let lengths: Vec<usize> = if MIRI { vec![0, 1, 3, 5, 8, 13, 17] } else { (0..=34).collect() };
    for kernel in FloatKernel::available() {
        for offset in 0..4 {
            for &n in &lengths {
                check_halves(kernel, &halves[offset..offset + n]);
                check_floats(kernel, &floats[offset..offset + n]);
            }
        }
    }
}

#[test]
fn conversions_reject_short_buffers() {
    let mut f = [0.0f32; 2];
    let mut h = [0u16; 2];
    assert!(super::half_to_float(FloatKernel::scalar(), &[0; 3], &mut f).is_err());
    assert!(super::float_to_half(FloatKernel::scalar(), &[0.0; 3], &mut h).is_err());
}
