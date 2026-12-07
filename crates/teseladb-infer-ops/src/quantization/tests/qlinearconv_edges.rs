//! QLinearConv on the edges of its inputs (026 T374): constants `PrePack` does not take, shapes of the
//! quantization parameters and of the bias the kernel refuses, empty batches, and filters of one input channel and
//! several outputs per group.

use crate::quantization::qlinearconv::{ConvPath, LAST_PATH};
use crate::tests::support::OpTester;

/// A node of QLinearConv: `u8` input, filters of `u8` or `i8`, the shapes and constants of each input.
#[derive(Clone)]
struct Node {
    x_dims: Vec<usize>,
    w_dims: Vec<usize>,
    w_signed: bool,
    group: i64,
    constant_w: bool,
    x_zero_point: (Vec<usize>, bool),
    w_scale_dims: Vec<usize>,
    w_zero_point: (Vec<usize>, bool),
    bias: Option<(Vec<usize>, bool)>,
    y_dims: Vec<usize>,
}

/// Two images of 2 channels of `3 × 3`, two pointwise filters of `u8`.
fn node() -> Node {
    Node {
        x_dims: vec![2, 2, 3, 3],
        w_dims: vec![2, 2, 1, 1],
        w_signed: false,
        group: 1,
        constant_w: false,
        x_zero_point: (vec![], false),
        w_scale_dims: vec![],
        w_zero_point: (vec![], false),
        bias: None,
        y_dims: vec![2, 2, 3, 3],
    }
}

fn count(dims: &[usize]) -> usize {
    dims.iter().product()
}

impl Node {
    fn tester(&self) -> OpTester {
        let mut t = OpTester::with_opset("QLinearConv", 10);
        t.add_attribute_int("group", self.group);
        let x: Vec<u8> = (0..count(&self.x_dims)).map(|i| ((i * 37 + 11) % 251) as u8).collect();
        t.add_input::<u8>(&self.x_dims, &x);
        t.add_input::<f32>(&[], &[0.05]);
        let (zp_dims, zp_constant) = &self.x_zero_point;
        t.add_input_initializer::<u8>(zp_dims, &vec![7; count(zp_dims)], *zp_constant);
        let w_len = count(&self.w_dims);
        let (wz_dims, wz_constant) = &self.w_zero_point;
        if self.w_signed {
            let w: Vec<i8> = (0..w_len).map(|i| ((i * 53 + 5) % 23) as i8 - 11).collect();
            t.add_input_initializer::<i8>(&self.w_dims, &w, self.constant_w);
            t.add_input::<f32>(&self.w_scale_dims, &vec![0.01; count(&self.w_scale_dims)]);
            t.add_input_initializer::<i8>(wz_dims, &vec![0; count(wz_dims)], *wz_constant);
        } else {
            let w: Vec<u8> = (0..w_len).map(|i| ((i * 53 + 5) % 23) as u8 + 120).collect();
            t.add_input_initializer::<u8>(&self.w_dims, &w, self.constant_w);
            t.add_input::<f32>(&self.w_scale_dims, &vec![0.01; count(&self.w_scale_dims)]);
            t.add_input_initializer::<u8>(wz_dims, &vec![128; count(wz_dims)], *wz_constant);
        }
        t.add_input::<f32>(&[], &[0.2]);
        t.add_input::<u8>(&[], &[100]);
        if let Some((dims, constant)) = &self.bias {
            let bias: Vec<i32> = (0..count(dims)).map(|i| i as i32 * 7 - 5).collect();
            t.add_input_initializer::<i32>(dims, &bias, *constant);
        }
        t.add_output::<u8>(&self.y_dims, &vec![0; count(&self.y_dims)]);
        t
    }

    /// The output and the routine of a run, or the refusal.
    fn run(&self) -> Result<(Vec<u8>, Option<ConvPath>), String> {
        LAST_PATH.with(|p| p.set(None));
        let out = self.tester().outputs()?;
        let path = LAST_PATH.with(|p| p.get());
        Ok((out[0].to_vec::<u8>().expect("u8 output"), path))
    }

    fn refusal(&self) -> String {
        self.run().expect_err("a refusal")
    }
}

#[test]
fn a_filter_scale_of_rank_two_is_refused() {
    let n = Node { w_scale_dims: vec![1, 2], ..node() };
    assert!(n.refusal().contains("filter scale shape invalid"));
}

#[test]
fn a_bias_of_another_shape_is_refused() {
    for dims in [vec![2, 1], vec![3]] {
        let n = Node { bias: Some((dims.clone(), false)), ..node() };
        assert!(n.refusal().contains("bias shape invalid"), "{dims:?}");
    }
}

#[test]
fn an_empty_batch_gives_an_empty_output() {
    let n = Node { x_dims: vec![0, 2, 3, 3], y_dims: vec![0, 2, 3, 3], ..node() };
    for constant_w in [false, true] {
        let (out, _) = Node { constant_w, ..n.clone() }.run().expect("empty batch");
        assert!(out.is_empty());
    }
}

#[test]
fn constant_filters_prepack_does_not_take_are_refused_by_the_run() {
    // Filters with no spatial axes, and filters that do not split into the groups.
    let cases = [
        Node { w_dims: vec![2, 2], constant_w: true, ..node() },
        Node { group: 0, constant_w: true, ..node() },
        Node {
            w_dims: vec![3, 1, 1, 1],
            group: 2,
            constant_w: true,
            y_dims: vec![2, 3, 3, 3],
            ..node()
        },
    ];
    for (i, n) in cases.iter().enumerate() {
        let refusal = n.refusal();
        assert!(!refusal.is_empty(), "case {i}");
    }
}

#[test]
fn a_constant_input_zero_point_of_two_values_is_refused() {
    let n = Node { x_zero_point: (vec![2], true), constant_w: true, ..node() };
    assert!(n.refusal().contains("input zero point must be a scalar or 1D tensor of size 1"));
}

/// Constant `i8` filters whose input zero point is not a constant take the general product, with the values of the
/// filters given as an input.
#[test]
fn symmetric_filters_without_a_constant_input_zero_point_take_the_general_product() {
    let n = Node { w_signed: true, w_zero_point: (vec![], true), ..node() };
    let (want, _) = n.run().expect("input filters");
    let (got, path) = Node { constant_w: true, ..n }.run().expect("constant filters");
    assert_eq!(path, Some(ConvPath::Gemm));
    assert_eq!(got, want);
}

#[test]
fn a_constant_filter_zero_point_of_rank_two_is_refused() {
    let n = Node {
        w_signed: true,
        constant_w: true,
        x_zero_point: (vec![], true),
        w_zero_point: (vec![1, 1], true),
        ..node()
    };
    assert!(n.refusal().contains("filter zero point shape invalid"));
}

/// Filters the symmetric convolution packs, with a constant bias of another shape: the run refuses the bias.
#[test]
fn a_constant_bias_of_another_shape_is_refused_with_symmetric_filters() {
    let n = Node {
        x_dims: vec![1, 64, 3, 3],
        w_dims: vec![16, 64, 3, 3],
        w_signed: true,
        constant_w: true,
        x_zero_point: (vec![], true),
        w_zero_point: (vec![], true),
        y_dims: vec![1, 16, 1, 1],
        ..node()
    };
    for dims in [vec![16, 1], vec![8]] {
        let n = Node { bias: Some((dims.clone(), true)), ..n.clone() };
        assert!(n.refusal().contains("bias shape invalid"), "{dims:?}");
    }
}

/// One input channel and two filters per group, `u8` and `i8`, constant or not: the values of the filters given as
/// an input to the general product.
#[test]
fn one_input_channel_and_two_filters_per_group() {
    for w_signed in [false, true] {
        let n = Node {
            w_dims: vec![4, 1, 1, 1],
            w_signed,
            group: 2,
            x_zero_point: (vec![], true),
            w_zero_point: (vec![], true),
            y_dims: vec![2, 4, 3, 3],
            ..node()
        };
        let (want, path) = n.run().expect("input filters");
        assert_eq!(path, Some(ConvPath::Gemm));
        let (got, _) = Node { constant_w: true, ..n }.run().expect("constant filters");
        assert_eq!(got, want, "signed: {w_signed}");
    }
}
