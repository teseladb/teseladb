// Origin: 1d19d1fc8a697fc30e44b5707f38906e89500bfd118212bd4fe49661c12e24d7
//! The activation after a product or a convolution (026 FR-081, FR-117), from the original's `MlasActivation`
//! (`activate.cpp`): on `m` rows of `n` columns with leading dimension `ldc`, the bias of each row added, then the
//! activation. The element-wise activations take the original's scalar forms of its vectors (its comparisons decide
//! where a NaN goes); the hyperbolic tangent and the logistic function run the vectorized functions of this module on
//! each row once its bias is added, as the original calls them.

use super::{logistic_in_place, tanh_in_place};
use crate::inplace::StridedMut;
use crate::platform::FloatKernel;

/// The activations of the original's `MLAS_ACTIVATION`, with their parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Activation {
    /// The value as it is.
    Identity,
    /// The value if it is greater than zero, zero otherwise.
    Relu,
    /// The value if it is not negative, `alpha` times it otherwise.
    LeakyRelu {
        /// The slope below zero.
        alpha: f32,
    },
    /// The hyperbolic tangent.
    Tanh,
    /// The logistic function.
    Logistic,
    /// The value held between `minimum` and `maximum`.
    Clip {
        /// The lower bound.
        minimum: f32,
        /// The upper bound.
        maximum: f32,
    },
    /// `alpha * x + beta` held between 0 and 1.
    HardSigmoid {
        /// The slope.
        alpha: f32,
        /// The offset.
        beta: f32,
    },
}

/// The original's `MlasMultiplyAddFloat32x4`: fused on AArch64, a product then a sum on the SSE2 build of x86_64.
fn multiply_add(a: f32, b: f32, c: f32) -> f32 {
    if cfg!(target_arch = "aarch64") { a.mul_add(b, c) } else { a * b + c }
}

/// The original's `MlasMaximumFloat32x4(a, b)`: `a` where `a > b`, `b` otherwise (a NaN `b` stays).
fn maximum(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

/// The original's `MlasMinimumFloat32x4(a, b)`: `a` where `a < b`, `b` otherwise (a NaN `b` stays).
fn minimum(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

impl Activation {
    /// The element-wise activation of one value; the identity for the hyperbolic tangent and the logistic function,
    /// which run on whole rows.
    fn element(self, x: f32) -> f32 {
        match self {
            Activation::Identity | Activation::Tanh | Activation::Logistic => x,
            Activation::Relu => maximum(0.0, x),
            Activation::LeakyRelu { alpha } => {
                if 0.0 <= x {
                    x
                } else {
                    x * alpha
                }
            }
            Activation::Clip { minimum: low, maximum: high } => minimum(high, maximum(low, x)),
            Activation::HardSigmoid { alpha, beta } => {
                maximum(0.0, minimum(1.0, multiply_add(x, alpha, beta)))
            }
        }
    }
}

/// The original's `MlasActivation`: on `m` rows of `n` columns of `buffer`, `ldc` apart, the bias of each row (one per
/// row) added, then `activation`.
///
/// # Panics
///
/// If `buffer` holds fewer than `(m - 1) * ldc + n` elements, `bias` fewer than `m`, or `n` is greater than `ldc`.
pub fn activation(
    kernel: FloatKernel,
    activation: Activation,
    buffer: &mut [f32],
    bias: Option<&[f32]>,
    m: usize,
    n: usize,
    ldc: usize,
) {
    if m == 0 || n == 0 {
        return;
    }
    assert!(n <= ldc, "a row of {n} columns is wider than its leading dimension {ldc}");
    let mut region = StridedMut::new(buffer, m, n, ldc)
        .unwrap_or_else(|_| panic!("the buffer is shorter than {m} rows of {n}, {ldc} apart"));
    activation_strided(kernel, activation, &mut region, bias);
}

/// [`activation`] on the region `buffer` of an output, in place: the bias of each of its rows added, then
/// `activation`.
///
/// # Panics
///
/// If `bias` holds fewer elements than the region has rows.
pub fn activation_strided(
    kernel: FloatKernel,
    activation: Activation,
    buffer: &mut StridedMut<'_, f32>,
    bias: Option<&[f32]>,
) {
    if activation == Activation::Identity && bias.is_none() {
        return;
    }
    for row in 0..buffer.rows() {
        let values = buffer.row_mut(row);
        let add = bias.map(|b| b[row]);
        for v in values.iter_mut() {
            let x = match add {
                Some(add) => *v + add,
                None => *v,
            };
            *v = activation.element(x);
        }
        match activation {
            Activation::Tanh => tanh_in_place(kernel, values),
            Activation::Logistic => logistic_in_place(kernel, values),
            _ => {}
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn run(a: Activation, values: &[f32], bias: Option<&[f32]>, m: usize, ldc: usize) -> Vec<f32> {
        let mut buffer = values.to_vec();
        let n = values.len().min(ldc);
        activation(FloatKernel::detect(), a, &mut buffer, bias, m, n, ldc);
        buffer
    }

    #[test]
    fn the_bias_of_each_row_comes_before_the_activation() {
        let got = run(Activation::Relu, &[1.0, -2.0, 3.0, -4.0], Some(&[-2.0, 5.0]), 2, 2);
        assert_eq!(got, [0.0, 0.0, 8.0, 1.0]);
    }

    #[test]
    fn the_columns_past_each_row_keep_their_values() {
        let mut buffer = [-1.0, -1.0, 7.0, -1.0, -1.0, 7.0];
        activation(FloatKernel::scalar(), Activation::Relu, &mut buffer, None, 2, 2, 3);
        assert_eq!(buffer, [0.0, 0.0, 7.0, 0.0, 0.0, 7.0]);
    }

    #[test]
    fn each_element_wise_activation_takes_its_parameters() {
        let x = [-2.0, -0.5, 0.0, 0.5, 2.0];
        let leaky = run(Activation::LeakyRelu { alpha: 0.1 }, &x, None, 1, 5);
        assert_eq!(leaky, [-0.2, -0.05, 0.0, 0.5, 2.0]);
        let clip = run(Activation::Clip { minimum: -1.0, maximum: 1.0 }, &x, None, 1, 5);
        assert_eq!(clip, [-1.0, -0.5, 0.0, 0.5, 1.0]);
        let hard = run(Activation::HardSigmoid { alpha: 0.2, beta: 0.5 }, &x, None, 1, 5);
        let expected = [0.1f32, 0.4, 0.5, 0.6, 0.9];
        for (g, e) in hard.iter().zip(expected) {
            assert!((g - e).abs() < 1e-6, "{g} against {e}");
        }
    }

    #[test]
    fn a_nan_stays_through_clip_and_relu() {
        let clip = run(Activation::Clip { minimum: -1.0, maximum: 1.0 }, &[f32::NAN], None, 1, 1);
        assert!(clip[0].is_nan());
        let relu = run(Activation::Relu, &[f32::NAN], None, 1, 1);
        assert!(relu[0].is_nan());
    }

    #[test]
    fn tanh_and_logistic_run_on_each_row_after_its_bias() {
        let got = run(Activation::Tanh, &[0.5, 9.0, 1.0, 9.0], Some(&[0.0, -1.0]), 2, 2);
        assert!((got[0] - 0.5f32.tanh()).abs() < 1e-6);
        assert!((got[2] - 0.0).abs() < 1e-6);
        let got = run(Activation::Logistic, &[0.0, 2.0], None, 1, 2);
        assert!((got[0] - 0.5).abs() < 1e-6);
        assert!((got[1] - 1.0 / (1.0 + (-2.0f32).exp())).abs() < 1e-6);
    }
}
