//! The selectors of groups the manager registers and the transformer of level 2 does not: each takes its group and
//! refuses one change of it (a missing DQ or Q, a type that differs, a type its flags refuse).

use super::groups::{Group, In, Out, group, group21};
use crate::model::AttrValue;
use crate::optimize::node_unit::NodeGroup;
use crate::optimize::qdq::{
    BatchNormalizationNodeGroupSelector, ClipNodeGroupSelector, EinsumNodeGroupSelector,
    NodeGroupSelector, ReciprocalNodeGroupSelector, SelectorManager, all_node_units,
};
use crate::tensor::DataType::{self, I8, I32, I64, U8, U16};

/// The manager finds the group of the node, with `dq` DQ nodes and `q` Q nodes.
fn managed(g: &Group, dq: usize, q: usize) {
    let found = g.managed().expect("the manager takes the group");
    assert_eq!((found.dq_nodes.len(), found.q_nodes.len()), (dq, q));
    assert_eq!(found.redundant_clip, None);
}

fn refused(g: &Group) {
    assert_eq!(g.managed(), None);
}

#[test]
fn clip_takes_one_type_and_refuses_16bit_when_told() {
    let x = &[4][..];
    managed(&group21("Clip", &[In::Dq(U8, x)], &[Out::Q(U8)]), 1, 1);
    refused(&group21("Clip", &[In::Dq(U8, x)], &[Out::Q(I8)]));
    refused(&group21("Clip", &[In::Dq(U8, x)], &[Out::Graph]));
    let no_16bit = ClipNodeGroupSelector { allow_16bit: false };
    assert!(group21("Clip", &[In::Dq(U8, x)], &[Out::Q(U8)]).takes(&no_16bit));
    let wide = group21("Clip", &[In::Dq(U16, x)], &[Out::Q(U16)]);
    assert!(!wide.takes(&no_16bit));
    assert!(wide.takes(&ClipNodeGroupSelector::default()));
}

/// The cases of a selector whose Q is optional: `make(allow_int8, allow_16bit)` is the selector, `ins(dtype)` the
/// inputs of the node, all DQ nodes of `dtype`.
fn optional_q_cases(
    op: &str,
    attrs: &[(&str, AttrValue)],
    ins: &dyn Fn(DataType) -> Vec<In<'static>>,
    make: &dyn Fn(bool, bool) -> Box<dyn NodeGroupSelector>,
) {
    let build = |dtype, out| group(21, op, &ins(dtype), &[out], attrs);
    let n = ins(U8).len();
    managed(&build(U8, Out::Q(U8)), n, 1);
    managed(&build(U8, Out::Graph), n, 0);
    refused(&build(U8, Out::Q(I8)));
    managed(&build(I8, Out::Q(I8)), n, 1);
    assert!(!build(I8, Out::Q(I8)).takes(make(false, true).as_ref()));
    assert!(build(U8, Out::Q(U8)).takes(make(false, false).as_ref()));
    assert!(!build(U16, Out::Q(U16)).takes(make(true, false).as_ref()));
    assert!(build(U16, Out::Q(U16)).takes(make(true, true).as_ref()));
}

#[test]
fn einsum_and_reciprocal_take_an_optional_q() {
    let einsum = [("equation", AttrValue::String(b"ij,jk->ik".to_vec()))];
    optional_q_cases(
        "Einsum",
        &einsum,
        &|d| vec![In::Dq(d, &[2, 3]), In::Dq(d, &[3, 4])],
        &|allow_int8, allow_16bit| Box::new(EinsumNodeGroupSelector { allow_int8, allow_16bit }),
    );
    optional_q_cases("Reciprocal", &[], &|d| vec![In::Dq(d, &[4])], &|allow_int8, allow_16bit| {
        Box::new(ReciprocalNodeGroupSelector { allow_int8, allow_16bit })
    });
    // One input of Einsum without its DQ.
    let one_dq =
        group(21, "Einsum", &[In::Dq(U8, &[2, 3]), In::Float(&[3, 4])], &[Out::Q(U8)], &einsum);
    refused(&one_dq);
}

#[test]
fn pad_takes_a_dq_of_the_constant_value_of_its_type() {
    let pads = In::Const(I64, &[4], &[0.0, 1.0, 0.0, 1.0]);
    let data = In::Dq(U8, &[1, 4]);
    managed(&group21("Pad", &[data, pads], &[Out::Q(U8)]), 1, 1);
    refused(&group21("Pad", &[data, pads], &[Out::Graph]));
    refused(&group21("Pad", &[data, pads], &[Out::Q(I8)]));
    managed(&group21("Pad", &[data, pads, In::Dq(U8, &[])], &[Out::Q(U8)]), 2, 1);
    refused(&group21("Pad", &[data, pads, In::Dq(I8, &[])], &[Out::Q(U8)]));
}

#[test]
fn instance_and_layer_normalization_take_an_i32_bias() {
    let x = In::Dq(U8, &[1, 2, 3]);
    let scale = In::Dq(U8, &[2]);
    let norm = |ins: &[In<'_>], out| group21("InstanceNormalization", ins, &[out]);
    managed(&norm(&[x, scale, In::Dq(I32, &[2])], Out::Q(U8)), 3, 1);
    refused(&norm(&[x, scale, In::Dq(U8, &[2])], Out::Q(U8)));
    refused(&norm(&[x, scale, In::Dq(I32, &[2])], Out::Q(I8)));
    refused(&norm(&[x, In::Float(&[2]), In::Dq(I32, &[2])], Out::Q(U8)));
    let layer = group(
        21,
        "LayerNormalization",
        &[In::Dq(U8, &[2, 3]), In::Dq(U8, &[3])],
        &[Out::Q(U8)],
        &[],
    );
    managed(&layer, 2, 1);
}

#[test]
fn batch_normalization_takes_three_to_five_dqs_and_int8_when_told() {
    let c = &[2][..];
    let bn = |x: DataType, scale: DataType, rest: In<'static>, out| {
        let ins = [In::Dq(x, &[1, 2, 3]), In::Dq(scale, c), In::Dq(U8, c), rest, rest];
        group21("BatchNormalization", &ins, &[out])
    };
    managed(&bn(U8, U8, In::Dq(U8, c), Out::Q(U8)), 5, 1);
    managed(&bn(U8, U8, In::Float(c), Out::Q(U8)), 3, 1);
    refused(&bn(U8, U8, In::Float(c), Out::Graph));
    refused(&bn(U8, U8, In::Float(c), Out::Q(I8)));
    managed(&bn(I8, I8, In::Float(c), Out::Q(I8)), 3, 1);
    refused(&bn(I8, U8, In::Float(c), Out::Q(I8)));
    let no_int8 = BatchNormalizationNodeGroupSelector { int8_allowed: false };
    assert!(!bn(I8, I8, In::Float(c), Out::Q(I8)).takes(&no_int8));
    assert!(bn(U8, U8, In::Float(c), Out::Q(U8)).takes(&no_int8));
    // Two DQ nodes are too few.
    let two = [In::Dq(U8, &[1, 2, 3]), In::Dq(U8, c), In::Float(c), In::Float(c), In::Float(c)];
    refused(&group21("BatchNormalization", &two, &[Out::Q(U8)]));
}

#[test]
fn comparisons_take_two_dqs_of_one_type() {
    let x = &[4][..];
    managed(&group21("Equal", &[In::Dq(U8, x), In::Dq(U8, x)], &[Out::Graph]), 2, 0);
    refused(&group21("Less", &[In::Dq(U8, x), In::Dq(I8, x)], &[Out::Graph]));
    refused(&group21("Greater", &[In::Dq(U8, x), In::Float(x)], &[Out::Graph]));
}

#[test]
fn topk_takes_a_q_of_the_scale_and_type_of_its_dq() {
    let k = In::Const(I64, &[1], &[2.0]);
    let topk = |x: In<'static>, values| group21("TopK", &[x, k], &[values, Out::Graph]);
    let x = In::Dq(U8, &[4]);
    managed(&topk(x, Out::Q(U8)), 1, 1);
    refused(&topk(x, Out::Q(I8)));
    refused(&topk(x, Out::QScaled(U8, 0.25)));
    refused(&topk(x, Out::Graph));
    refused(&topk(In::Float(&[4]), Out::Q(U8)));
    // A Relu the Q makes redundant is no part of a TopK group.
    refused(&topk(x, Out::ReluQ(U8)));
}

#[test]
fn cumsum_scatter_and_rms_normalization_take_one_type() {
    let x = In::Dq(U8, &[4]);
    let axis = In::Const(I64, &[], &[0.0]);
    managed(&group21("CumSum", &[x, axis], &[Out::Q(U8)]), 1, 1);
    refused(&group21("CumSum", &[x, axis], &[Out::Q(I8)]));
    refused(&group21("CumSum", &[x, axis], &[Out::Graph]));

    let indices = In::Const(I64, &[2], &[0.0, 1.0]);
    let scatter = |updates, out| group21("ScatterElements", &[x, indices, updates], &[out]);
    managed(&scatter(In::Dq(U8, &[2]), Out::Q(U8)), 2, 1);
    refused(&scatter(In::Dq(I8, &[2]), Out::Q(U8)));
    refused(&scatter(In::Dq(U8, &[2]), Out::Q(I8)));
    refused(&scatter(In::Float(&[2]), Out::Q(U8)));

    let rms =
        |scale, out| group(23, "RMSNormalization", &[In::Dq(U8, &[2, 3]), scale], &[out], &[]);
    managed(&rms(In::Dq(U8, &[3]), Out::Q(U8)), 2, 1);
    refused(&rms(In::Dq(U8, &[3]), Out::Q(I8)));
    refused(&rms(In::Float(&[3]), Out::Q(U8)));
}

#[test]
fn the_manager_looks_at_the_versions_and_domains_it_knows() {
    let pool = |opset| {
        let attrs = [("kernel_shape", AttrValue::Ints(vec![1, 1]))];
        group(opset, "MaxPool", &[In::Dq(U8, &[1, 1, 2, 2])], &[Out::Q(U8)], &attrs)
    };
    // MaxPool of version 12 drops its Q and DQ; that of version 11 does not.
    managed(&pool(21), 1, 1);
    refused(&pool(11));
    // A node of the contrib domain is looked at, one of another domain is not.
    let mut g = group21("Relu", &[In::Dq(U8, &[4])], &[Out::Q(U8)]);
    managed(&g, 1, 1);
    g.e.node_mut(g.node).expect("the Relu").domain =
        teseladb_names::ONNX_DOMAIN_CONTRIB.to_string();
    managed(&g, 1, 1);
    g.e.node_mut(g.node).expect("the Relu").domain = teseladb_names::ONNX_DOMAIN_ML.to_string();
    refused(&g);
    assert_eq!(SelectorManager::default().qdq_selections(&g.e, &g.w), Vec::<NodeGroup>::new());
}

#[test]
fn a_node_of_no_group_is_a_unit_alone() {
    let g = group21("Sqrt", &[In::Float(&[4])], &[Out::Q(U8)]);
    let (units, unit_of) = all_node_units(&g.e, &g.w);
    assert_eq!(units.len(), g.e.node_count());
    assert_eq!(unit_of.len(), g.e.node_count());
}
