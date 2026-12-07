//! DynamicQuantizeLSTM refusals the kernel makes itself, run past the schema's inference (026 T374): the shapes of
//! the weights' scales, the zero points per column, constant weights `PrePack` does not take and constant inputs
//! besides the weights.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

const INPUT: usize = 2;
const HIDDEN: usize = 2;

/// A forward node of one step over one row; the weights `u8` or `i8`.
#[derive(Clone)]
struct Node {
    signed: bool,
    w_dims: Vec<usize>,
    constant_w: bool,
    constant_b: bool,
    w_scale_dims: Vec<usize>,
    w_zero_point: Vec<u8>,
    w_zero_point_dims: Vec<usize>,
}

fn node() -> Node {
    Node {
        signed: false,
        w_dims: vec![1, INPUT, 4 * HIDDEN],
        constant_w: false,
        constant_b: false,
        w_scale_dims: vec![1],
        w_zero_point: vec![0],
        w_zero_point_dims: vec![1],
    }
}

fn count(dims: &[usize]) -> usize {
    dims.iter().product()
}

impl Node {
    fn outputs(&self) -> Result<(), String> {
        let mut t = OpTester::with_domain("DynamicQuantizeLSTM", 1, ONNX_DOMAIN_CONTRIB);
        t.add_attribute_int("hidden_size", HIDDEN as i64);
        t.add_input::<f32>(&[1, 1, INPUT], &[0.5, -0.25]);
        let w: Vec<u8> = (0..count(&self.w_dims)).map(|i| (i % 5) as u8).collect();
        let r_dims = [1, HIDDEN, 4 * HIDDEN];
        let r: Vec<u8> = (0..count(&r_dims)).map(|i| (i % 3) as u8).collect();
        let w_zp = &self.w_zero_point;
        if self.signed {
            let as_i8 = |v: &[u8]| v.iter().map(|&b| b as i8).collect::<Vec<i8>>();
            t.add_input_initializer::<i8>(&self.w_dims, &as_i8(&w), self.constant_w);
            t.add_input::<i8>(&r_dims, &as_i8(&r));
        } else {
            t.add_input_initializer::<u8>(&self.w_dims, &w, self.constant_w);
            t.add_input::<u8>(&r_dims, &r);
        }
        t.add_input_initializer::<f32>(&[1, 8 * HIDDEN], &[0.1; 8 * HIDDEN], self.constant_b);
        t.add_optional_input_edge::<i32>();
        t.add_optional_input_edge::<f32>();
        t.add_optional_input_edge::<f32>();
        t.add_optional_input_edge::<f32>();
        t.add_input::<f32>(&self.w_scale_dims, &vec![0.1; count(&self.w_scale_dims)]);
        if self.signed {
            let zp: Vec<i8> = w_zp.iter().map(|&b| b as i8).collect();
            t.add_input::<i8>(&self.w_zero_point_dims, &zp);
            t.add_input::<f32>(&[1], &[0.1]);
            t.add_input::<i8>(&[1], &[0]);
        } else {
            t.add_input::<u8>(&self.w_zero_point_dims, w_zp);
            t.add_input::<f32>(&[1], &[0.1]);
            t.add_input::<u8>(&[1], &[0]);
        }
        t.add_output::<f32>(&[1, 1, 1, HIDDEN], &[0.0; HIDDEN]);
        t.outputs().map(|_| ())
    }
}

#[test]
fn a_weight_scale_of_another_shape_is_refused() {
    for dims in [vec![2], vec![1, 3], vec![2, 8], vec![1, 1, 8]] {
        let err = Node { w_scale_dims: dims.clone(), ..node() }.outputs().expect_err("scale");
        assert!(err.contains("Input W_scale must have shape"), "{dims:?}: {err}");
    }
}

#[test]
fn a_per_column_zero_point_of_i8_weights_must_be_zero() {
    let mut zero_points = vec![0u8; 4 * HIDDEN];
    let n = Node {
        signed: true,
        w_scale_dims: vec![1, 4 * HIDDEN],
        w_zero_point: zero_points.clone(),
        w_zero_point_dims: vec![1, 4 * HIDDEN],
        ..node()
    };
    n.outputs().expect("zero points of zero");
    zero_points[3] = 1;
    let err = Node { w_zero_point: zero_points, ..n }.outputs().expect_err("zero point");
    assert!(err.contains("InputWeight zero point must be zero"), "{err}");
}

#[test]
fn a_per_column_zero_point_of_u8_weights_all_equal_runs() {
    let n = Node {
        w_scale_dims: vec![1, 4 * HIDDEN],
        w_zero_point: vec![3; 4 * HIDDEN],
        w_zero_point_dims: vec![1, 4 * HIDDEN],
        ..node()
    };
    n.outputs().expect("equal zero points");
}

/// Constant weights of another rank, number of directions or columns are not packed; the run refuses them.
#[test]
fn constant_weights_of_another_shape_are_not_packed_and_refused() {
    for dims in [vec![INPUT, 4 * HIDDEN], vec![2, INPUT, 4 * HIDDEN], vec![1, INPUT, 3 * HIDDEN]] {
        let n = Node { w_dims: dims.clone(), constant_w: true, ..node() };
        assert!(n.outputs().is_err(), "{dims:?}");
    }
}

/// A constant bias is not packed: the run gives what the bias as an input gives.
#[test]
fn a_constant_bias_is_not_packed() {
    Node { constant_b: true, constant_w: true, ..node() }.outputs().expect("constant bias");
}
