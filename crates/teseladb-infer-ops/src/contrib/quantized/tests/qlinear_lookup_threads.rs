//! The lookup-table operators over the job's threads and their refusals of the quantization parameters (026 T374).

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// QLinearSigmoid of `n` bytes on `threads` threads, with X's scale of `x_scale_dims`.
fn sigmoid(n: usize, threads: usize, x_scale_dims: &[usize]) -> Result<Vec<u8>, String> {
    let mut t = OpTester::with_domain("QLinearSigmoid", 1, ONNX_DOMAIN_CONTRIB);
    t.set_threads(threads);
    let x: Vec<u8> = (0..n).map(|i| (i * 37 % 256) as u8).collect();
    t.add_input::<u8>(&[n], &x);
    t.add_input::<f32>(x_scale_dims, &vec![0.05; x_scale_dims.iter().product()]);
    t.add_input::<u8>(&[], &[128]);
    t.add_input::<f32>(&[], &[1.0 / 256.0]);
    t.add_input::<u8>(&[], &[0]);
    t.add_output::<u8>(&[n], &vec![0; n]);
    Ok(t.outputs()?[0].to_vec::<u8>().expect("u8"))
}

#[test]
fn a_long_input_over_threads_gives_the_bytes_of_one_thread() {
    let n = 3 * 16 * 1024 + 5;
    assert_eq!(sigmoid(n, 4, &[]).expect("four threads"), sigmoid(n, 1, &[]).expect("one"));
}

#[test]
fn a_scale_of_two_values_is_refused() {
    let err = sigmoid(4, 1, &[2]).expect_err("scale");
    assert!(err.contains("input X_scale must be a scalar or 1D tensor of size 1"), "{err}");
}
