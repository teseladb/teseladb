//! The AVX-512F kernels of the functions (026 T230): run on [`Emulated16`] on every CPU and checked against the
//! scalar kernel and the `f64` references, as the other kernels are; where the CPU has AVX-512F, the instructions'
//! results must be those of the emulation, bit for bit.

use super::avx512;
use super::compute;
use super::lanes::Portable4;
use super::tests::{Lcg, close, erf_reference, lengths, near_scalar};
use super::wide::{Emulated16, Wide};
use crate::platform::FloatKernel;

type Kernel = fn(Emulated16, &[f32], &mut [f32]);

/// The AVX-512F kernel on the emulation, against `reference` within the original's tolerance and against the scalar
/// kernel of the same function within the bound of the other SIMD kernels; the tolerance's absolute part grows with
/// `|x|` when `by_input` (GELU and SiLU, `x` times a function near 1).
fn check(
    name: &str,
    kernel: Kernel,
    scalar: super::tests::Unary,
    reference: fn(f64) -> f64,
    range: (f32, f32),
    by_input: bool,
) {
    for n in lengths() {
        let input = Lcg::new(n).fill(n, range.0, range.1);
        let mut expected = vec![f32::NAN; n];
        scalar(FloatKernel::scalar(), &input, &mut expected).unwrap();
        let mut output = vec![f32::NAN; n];
        Emulated16.run(|w| kernel(w, &input, &mut output));
        for i in 0..n {
            let factor = if by_input { input[i].abs().max(1.0) } else { 1.0 };
            let exact = reference(f64::from(input[i])) as f32;
            assert!(
                close(output[i] / factor, exact / factor),
                "{name} @{i} of {n}: {} gave {}, expecting {exact}",
                input[i],
                output[i]
            );
            assert!(
                near_scalar(output[i] / factor, expected[i] / factor),
                "{name} @{i} of {n}: {} gave {}, the scalar kernel {}",
                input[i],
                output[i],
                expected[i]
            );
        }
    }
}

#[test]
fn avx512_exp_within_tolerance() {
    check("exp", avx512::exp, super::exp, f64::exp, (-10.0, 10.0), false);
}

#[test]
fn avx512_gelu_within_tolerance() {
    let gelu = |x: f64| 0.5 * x * (1.0 + erf_reference(x * std::f64::consts::FRAC_1_SQRT_2));
    check("gelu", avx512::gelu, super::gelu_erf, gelu, (-10.0, 10.0), true);
}

#[test]
fn avx512_silu_within_tolerance() {
    let silu = |x: f64| x / (1.0 + (-x).exp());
    check("silu", avx512::silu, super::silu, silu, (-10.0, 10.0), true);
}

/// Past the range of the other kernels the power of two of `scalef` gives the subnormals, zero and infinity; a NaN
/// stays a NaN, and GELU and SiLU keep the NaN of their input.
#[test]
fn avx512_edges() {
    let input = [-200.0, -100.0, -88.0, 88.5, 100.0, f32::NAN, f32::NEG_INFINITY, 0.0];
    let mut exp = [0.0; 8];
    avx512::exp(Emulated16, &input, &mut exp);
    assert_eq!(exp[0], 0.0);
    let tiny = (-100.0f64).exp() as f32;
    assert!((exp[1] - tiny).abs() <= tiny * 1e-3, "exp(-100) gave {}", exp[1]);
    assert!(close(exp[2], (-88.0f64).exp() as f32), "exp(-88) gave {}", exp[2]);
    assert!(close(exp[3], 88.5f64.exp() as f32), "exp(88.5) gave {}", exp[3]);
    assert_eq!(exp[4], f32::INFINITY);
    assert!(exp[5].is_nan());
    assert_eq!(exp[6], 0.0);
    assert_eq!(exp[7], 1.0);
    let nan = f32::from_bits(0xffc0_1234);
    for kernel in [avx512::gelu as Kernel, avx512::silu] {
        let mut out = [0.0f32; 3];
        kernel(Emulated16, &[nan, f32::INFINITY, -0.0], &mut out);
        assert_eq!(out[0].to_bits(), nan.to_bits());
        assert_eq!(out[2], 0.0);
    }
}

#[test]
fn avx512_sum_exp_as_the_other_kernels() {
    for n in lengths().into_iter().chain([48, 95, 96, 100]) {
        let input = Lcg::new(n).fill(n, -10.0, 10.0);
        let maximum = input.iter().copied().fold(f32::MIN, f32::max);
        let mut terms = vec![f32::NAN; n];
        let sum = Emulated16.run(|w| avx512::sum_exp(w, &input, Some(&mut terms), -maximum));
        let without = Emulated16.run(|w| avx512::sum_exp(w, &input, None, -maximum));
        assert_eq!(sum.to_bits(), without.to_bits(), "{n}: the sum depends on the output");
        let mut expected_terms = vec![f32::NAN; n];
        let expected = compute::sum_exp(Portable4, &input, Some(&mut expected_terms), -maximum);
        assert!(close(sum / n as f32, expected / n as f32), "{n}: {sum} against {expected}");
        for i in 0..n {
            let exact = (f64::from(input[i]) - f64::from(maximum)).exp() as f32;
            assert!(close(terms[i], exact), "{n} @{i}: {} against {exact}", terms[i]);
        }
    }
}

#[test]
fn avx512_reduce_max_of_every_length() {
    for n in lengths().into_iter().chain([0, 64, 80, 130]) {
        let mut input = Lcg::new(n).fill(n, -10.0, 10.0);
        if n > 3 {
            input[n / 2] = 11.0;
        }
        let expected = input.iter().copied().fold(f32::MIN, f32::max);
        let got = Emulated16.run(|w| avx512::reduce_max(w, &input));
        assert_eq!(got, expected, "reduce_max of {n}");
    }
}

/// Where the CPU has AVX-512F, the instructions give the emulation's bits; elsewhere the loop has no kernel to run
/// (no CPU of the gates has AVX-512F, nor the emulator of the x86_64 gate).
#[test]
fn avx512_instructions_as_the_emulation() {
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = FloatKernel::by_name("avx512f").and_then(super::wide::Avx512F::new) {
        for n in lengths().into_iter().chain([48, 64, 100]) {
            let input = Lcg::new(n).fill(n, -12.0, 12.0);
            let kernels: [(&str, Kernel); 3] =
                [("exp", avx512::exp), ("gelu", avx512::gelu), ("silu", avx512::silu)];
            for (name, kernel) in kernels {
                let mut emulated = vec![0.0; n];
                kernel(Emulated16, &input, &mut emulated);
                let mut real = vec![0.0; n];
                t.run(|w| match name {
                    "exp" => avx512::exp(w, &input, &mut real),
                    "gelu" => avx512::gelu(w, &input, &mut real),
                    _ => avx512::silu(w, &input, &mut real),
                });
                let same = emulated.iter().zip(&real).all(|(a, b)| a.to_bits() == b.to_bits());
                assert!(same, "{name} of {n}: {real:?} against {emulated:?}");
            }
            let mut real_terms = vec![0.0; n];
            let real = t.run(|w| avx512::sum_exp(w, &input, Some(&mut real_terms), -12.0));
            let mut terms = vec![0.0; n];
            let emulated = Emulated16.run(|w| avx512::sum_exp(w, &input, Some(&mut terms), -12.0));
            assert_eq!(real.to_bits(), emulated.to_bits(), "sum_exp of {n}");
            assert_eq!(real_terms, terms, "sum_exp terms of {n}");
            let real = t.run(|w| avx512::reduce_max(w, &input));
            assert_eq!(real, Emulated16.run(|w| avx512::reduce_max(w, &input)), "max of {n}");
        }
    }
}
