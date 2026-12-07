//! The loops of the poolings by channel (026 T374): over several threads they give the bits and the indices of one
//! thread; and each loop refuses an input of fewer than three dimensions or a pooling of more than three, with the
//! original's message.

use crate::tests::support::{OpTester, uniform};

/// 8 channels of 40 × 40, a window of 3.
const SIDE: usize = 40;
const CHANNELS: usize = 8;

fn max_pool_f64(threads: usize) -> (Vec<f64>, Vec<i64>) {
    let x: Vec<f64> =
        uniform(7, CHANNELS * SIDE * SIDE, -1.0, 1.0).into_iter().map(f64::from).collect();
    let mut t = OpTester::with_opset("MaxPool", 12);
    t.set_threads(threads);
    t.add_attribute_ints("kernel_shape", &[3, 3]);
    t.add_input::<f64>(&[1, CHANNELS, SIDE, SIDE], &x);
    t.add_output::<f64>(&[1], &[0.0]);
    t.add_output::<i64>(&[1], &[0]);
    let outputs = t.outputs().unwrap();
    (outputs[0].as_slice::<f64>().unwrap().to_vec(), outputs[1].as_slice::<i64>().unwrap().to_vec())
}

fn lp_pool(threads: usize, opset: i64) -> Vec<f32> {
    let mut t = OpTester::with_opset("LpPool", opset);
    t.set_threads(threads);
    t.add_attribute_ints("kernel_shape", &[3, 3]);
    t.add_input::<f32>(&[1, CHANNELS, SIDE, SIDE], &uniform(8, CHANNELS * SIDE * SIDE, -1.0, 1.0));
    t.add_output::<f32>(&[1], &[0.0]);
    t.outputs().unwrap()[0].as_slice::<f32>().unwrap().to_vec()
}

#[test]
fn the_channels_over_several_threads_give_the_values_and_indices_of_one() {
    let one = max_pool_f64(1);
    assert_eq!(one.0.len(), CHANNELS * (SIDE - 2) * (SIDE - 2));
    assert_eq!(max_pool_f64(4), one);
    for opset in [11, 18] {
        assert_eq!(lp_pool(4, opset), lp_pool(1, opset), "LpPool {opset}");
    }
}

/// A node of `op` at `opset` over an input of `dims` with a window of `kernel` dimensions, refused with `message`.
fn refused<T: teseladb_infer::tensor::Element + Default>(
    (op, opset): (&'static str, i64),
    dims: &[usize],
    kernel: usize,
    message: &str,
) {
    let mut t = OpTester::with_opset(op, opset);
    t.add_attribute_ints("kernel_shape", &vec![1; kernel]);
    let n = dims.iter().product();
    t.add_input::<T>(dims, &vec![T::default(); n]);
    t.add_output::<T>(&[1], &[T::default()]);
    match t.outputs() {
        Err(e) => {
            assert!(e.contains(message), "{op} {opset} {dims:?}: expected {message:?}, got {e}")
        }
        Ok(_) => panic!("{op} {opset} {dims:?} ran, expected {message}"),
    }
}

#[test]
fn each_loop_refuses_an_input_of_fewer_than_three_dimensions() {
    let message = "Input dimension cannot be less than 3.";
    refused::<f64>(("MaxPool", 12), &[2, 2], 1, message);
    refused::<f32>(("LpPool", 18), &[2, 2], 1, message);
    refused::<f32>(("LpPool", 11), &[2, 2], 1, message);
    refused::<f32>(("AveragePool", 19), &[2, 2], 1, message);
    refused::<f32>(("MaxPool", 12), &[2, 2], 1, message);
}

#[test]
fn each_loop_refuses_a_pooling_of_more_than_three_dimensions() {
    let dims = [1, 1, 1, 1, 1, 1];
    refused::<f32>(("AveragePool", 19), &dims, 4, "Unsupported pooling size.");
    refused::<f32>(("MaxPool", 12), &dims, 4, "Unsupported pooling size.");
    refused::<f32>(
        ("AveragePool", 19),
        &[1, 1, 1, 1],
        1,
        "kernel_shape num_dims is not compatible",
    );
    refused::<f32>(("MaxPool", 12), &[1, 1, 1, 1], 1, "kernel_shape num_dims is not compatible");
    refused::<f64>(("MaxPool", 12), &dims, 4, "Unsupported pooling size : ");
    refused::<f32>(("LpPool", 11), &dims, 4, "Unsupported pooling size : ");
    refused::<f32>(("LpPool", 18), &dims, 4, "Unsupported kernel dimension : 4");
}
