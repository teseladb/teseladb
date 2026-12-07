//! QAttention on the edges of its inputs (026 T374): constant inputs besides the weights, weights the kernel does not
//! pack, heads of size zero, and the refusals of the input's scale and zero point.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// The inputs of a node; the defaults are two heads over `(1, 2, 4)` and weights of `(4, 12)`.
struct Node<'a> {
    heads: i64,
    weights_dims: &'a [usize],
    constant_weights: bool,
    constant_bias: bool,
    input_scale_dims: &'a [usize],
    input_zero_point_dims: &'a [usize],
}

const NODE: Node<'static> = Node {
    heads: 2,
    weights_dims: &[4, 12],
    constant_weights: false,
    constant_bias: false,
    input_scale_dims: &[1],
    input_zero_point_dims: &[1],
};

fn tester(n: &Node<'_>) -> OpTester {
    let columns = n.weights_dims.last().copied().unwrap_or(0);
    let weights_len: usize = n.weights_dims.iter().product();
    let mut t = OpTester::with_domain("QAttention", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_int("num_heads", n.heads);
    t.add_input::<u8>(&[1, 2, 4], &[130, 120, 140, 128, 100, 150, 128, 135]);
    let weights: Vec<u8> = (0..weights_len).map(|i| 120 + (i % 17) as u8).collect();
    t.add_input_initializer::<u8>(n.weights_dims, &weights, n.constant_weights);
    let bias: Vec<f32> = (0..columns).map(|i| i as f32 * 0.01).collect();
    t.add_input_initializer::<f32>(&[columns], &bias, n.constant_bias);
    let scale_len: usize = n.input_scale_dims.iter().product();
    t.add_input::<f32>(n.input_scale_dims, &vec![0.1; scale_len]);
    t.add_input::<f32>(&[1], &[0.05]);
    t.add_optional_input_edge::<i32>();
    let zero_point_len: usize = n.input_zero_point_dims.iter().product();
    t.add_input::<u8>(n.input_zero_point_dims, &vec![128; zero_point_len]);
    t.add_input::<u8>(&[1], &[128]);
    t
}

/// The outputs of the node as bits, or its refusal.
fn run(n: &Node<'_>, output_columns: usize) -> Result<Vec<u32>, String> {
    let mut t = tester(n);
    t.add_output::<f32>(&[1, 2, output_columns], &vec![0.0; 2 * output_columns]);
    let out = t.outputs()?;
    Ok(out[0].as_slice::<f32>().expect("floats").iter().map(|x| x.to_bits()).collect())
}

/// Packed weights and a constant bias give the bits of the weights and bias as inputs; only the weights are packed.
#[test]
fn a_constant_bias_is_not_packed() {
    let plain = run(&NODE, 4).expect("plain");
    let constant = Node { constant_weights: true, constant_bias: true, ..NODE };
    assert_eq!(run(&constant, 4).expect("packed"), plain);
    let mut t = tester(&constant);
    t.add_output::<f32>(&[1, 2, 4], &[0.0; 8]);
    t.outputs().expect("packed");
    assert_eq!(t.pre_packed_weights(), 1);
}

/// Constant weights of no columns are not packed and give an empty output.
#[test]
fn constant_weights_of_no_columns_give_an_empty_output() {
    let node = Node { weights_dims: &[4, 0], constant_weights: true, ..NODE };
    assert_eq!(run(&node, 0).expect("no columns"), Vec::<u32>::new());
    let mut t = tester(&node);
    t.add_output::<f32>(&[1, 2, 0], &[]);
    t.outputs().expect("no columns");
    assert_eq!(t.pre_packed_weights(), 0);
}

/// Constant weights the heads do not divide, of columns not a multiple of 3 or of another rank are not packed, and
/// the inputs' checks refuse them.
#[test]
fn constant_weights_of_another_shape_are_not_packed_and_refused() {
    let cases: [(Node<'_>, &str); 3] = [
        (
            Node { heads: 4, weights_dims: &[4, 6], ..NODE },
            "hidden_size should be divisible by num_heads",
        ),
        (Node { weights_dims: &[4, 7], ..NODE }, "must be a multiple of 3"),
        (Node { weights_dims: &[4, 12, 1], ..NODE }, "weights"),
    ];
    for (node, reason) in cases {
        let node = Node { constant_weights: true, ..node };
        let err = run(&node, 4).expect_err(reason);
        assert!(err.contains(reason), "{reason}: {err}");
    }
}

/// An input scale of more than one element is refused.
#[test]
fn an_input_scale_of_two_elements_is_refused() {
    let err = run(&Node { input_scale_dims: &[2], ..NODE }, 4).expect_err("scale");
    assert!(err.contains("input scale must be a scalar or 1D tensor of size 1"), "{err}");
}

/// An input zero point of more than one element is refused.
#[test]
fn an_input_zero_point_of_two_elements_is_refused() {
    let err = run(&Node { input_zero_point_dims: &[2], ..NODE }, 4).expect_err("zero point");
    assert!(err.contains("input zero point must be a scalar or 1D tensor of size 1"), "{err}");
}
