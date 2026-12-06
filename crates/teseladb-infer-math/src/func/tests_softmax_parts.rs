//! The steps of the softmax on their own, as the original's kernel bench calls them (T233).

use super::tests::{Lcg, close, lengths};
use super::{FuncError, reduce_max, softmax_scale, softmax_sum_exp};
use crate::platform::FloatKernel;

#[test]
fn the_sum_of_exponentials_writes_each_term_on_every_kernel() {
    for kernel in FloatKernel::available() {
        for n in lengths() {
            let input = Lcg::new(n).fill(n, -1.0, 1.0);
            let negative_maximum = -reduce_max(kernel, &input);
            let mut output = vec![0.0f32; n];
            let sum = softmax_sum_exp(kernel, &input, &mut output, negative_maximum).expect("runs");
            let want: Vec<f32> =
                input.iter().map(|&x| (f64::from(x + negative_maximum)).exp() as f32).collect();
            for (i, (&got, &w)) in output.iter().zip(&want).enumerate() {
                assert!(close(got, w), "{} n={n} [{i}]: {got} vs {w}", kernel.name());
            }
            let total: f32 = want.iter().sum();
            assert!(close(sum, total), "{} n={n}: {sum} vs {total}", kernel.name());
        }
    }
}

#[test]
fn the_sum_of_exponentials_refuses_an_output_of_another_length() {
    let kernel = FloatKernel::detect();
    let mut output = vec![0.0f32; 3];
    assert_eq!(
        softmax_sum_exp(kernel, &[1.0, 2.0], &mut output, 0.0),
        Err(FuncError::Length { expected: 2, found: 3 })
    );
}

#[test]
fn the_last_step_scales_every_element_on_every_kernel() {
    for kernel in FloatKernel::available() {
        for n in lengths() {
            let input = Lcg::new(n + 7).fill(n, 0.0, 1.0);
            let mut buffer = input.clone();
            softmax_scale(kernel, &mut buffer, 0.25);
            for (i, (&got, &x)) in buffer.iter().zip(&input).enumerate() {
                assert!(close(got, x * 0.25), "{} n={n} [{i}]: {got}", kernel.name());
            }
        }
    }
}
