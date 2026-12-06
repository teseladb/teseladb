// Origin: 21125ef35934430887e9afbd023287020cf447eb8a101e55ac97d1efe0c319ed
// Origin: 70b680ea3ec0e631f382a53ace790e6012fd6e95dc3b468f20ff91095d6bfd72
// Origin: 896aca0843e4781909481e0c26855a9fda2426df1900c208ed294f3e5f677783
//! Dynamic quantization (026 T297, FR-127): the original's tests of its quantization tool that need no file, translated:
//! the 8-bit cases of `compute_scale_zp`, `ONNXModel.topological_sort` and the quantizer without a value type. The
//! cases quantized by the original's tool, which are files, are in the crate's `tests/quantize.rs`.

use std::collections::BTreeSet;

use super::onnx_model::{QNode, topological_sort};
use super::quant_utils::{compute_scale_zp, get_qmin_qmax};
use super::{DynamicOptions, QuantizeError, WeightType, quantize_dynamic};
use crate::model::{Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight};
use crate::tensor::{DataType, Dim, SymbolicShape};

/// Domain of the original's contrib operators.
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// test_quant_util.py, test_compute_scale_zp, its 8-bit cases.
#[test]
fn compute_scale_zp_of_the_original() {
    let s8 = get_qmin_qmax(WeightType::Int8.data_type(), false, true);
    let u8_range = get_qmin_qmax(DataType::U8, false, false);
    assert_eq!(s8, (-127, 127));
    assert_eq!(u8_range, (0, 255));
    assert_eq!(compute_scale_zp(0.0, 0.0, -127, 127, true), (0, 1.0));
    assert_eq!(compute_scale_zp(1.0, -1.0, -127, 127, true), (0, 1.0));
    assert_eq!(compute_scale_zp(0.0, 0.0, 0, 255, true), (0, 1.0));
    assert_eq!(compute_scale_zp(1.0, -1.0, 0, 255, true), (0, 1.0));
    assert_eq!(compute_scale_zp(-1.0, 2.0, -127, 127, true), (0, 2.0_f32 / 127.0));
    assert_eq!(compute_scale_zp(-1.0, 2.0, -127, 127, false), (-42, 3.0_f32 / 254.0));
    assert_eq!(compute_scale_zp(-1.0, 2.0, 0, 255, true), (128, 4.0_f32 / 255.0));
    assert_eq!(compute_scale_zp(-1.0, 2.0, 0, 255, false), (85, 3.0_f32 / 255.0));
    let tiny = f32::MIN_POSITIVE * 0.1;
    assert_eq!(compute_scale_zp(-tiny, tiny, 0, 255, true), (0, 1.0));
    assert_eq!(compute_scale_zp(-tiny, 0.0, 0, 255, false), (0, 1.0));
}

/// test_quant_util.py, test_compute_scale_zp_large_finite_range, its single-precision cases: a range whose width
/// overflows single precision gives a finite scale, the difference being taken in double precision.
#[test]
fn compute_scale_zp_large_finite_range() {
    const MAGNITUDE: f32 = 3e38;
    for (qmin, qmax) in [(-128, 127), (0, 255), (-32768, 32767), (0, 65535)] {
        for symmetric in [false, true] {
            let (rmin, rmax) = (-0.75 * MAGNITUDE, MAGNITUDE);
            let (zero_point, scale) = compute_scale_zp(rmin, rmax, qmin, qmax, symmetric);
            let real_min = if symmetric { -f64::from(rmax) } else { f64::from(rmin) };
            let expected_scale = (f64::from(rmax) - real_min) / (f64::from(qmax) - f64::from(qmin));
            let expected_zero = if symmetric {
                (f64::from(qmax + qmin) / 2.0).round_ties_even()
            } else {
                (f64::from(qmin) - real_min / expected_scale).round_ties_even()
            };
            let case = format!("{qmin}..{qmax} symmetric {symmetric}");
            assert!(scale.is_finite(), "{case}");
            assert_eq!(scale, expected_scale as f32, "{case}");
            assert_eq!(f64::from(zero_point), expected_zero, "{case}");
        }
    }
}

fn qnode(name: &str, op_type: &str, inputs: &[&str], outputs: &[&str]) -> QNode {
    QNode {
        name: name.to_string(),
        domain: String::new(),
        op_type: op_type.to_string(),
        inputs: inputs.iter().map(|s| (*s).to_string()).collect(),
        outputs: outputs.iter().map(|s| (*s).to_string()).collect(),
        attributes: Vec::new(),
    }
}

fn op_types(nodes: &[QNode]) -> Vec<&str> {
    nodes.iter().map(|n| n.op_type.as_str()).collect()
}

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

/// test_onnx_model.py, test_topo_sort.
#[test]
fn topo_sort() {
    let nodes = vec![
        qnode("Conv1", "Conv", &["GRU_O", "W1", "B1"], &["Conv1_O"]),
        qnode("Relu", "Relu", &["Conv1_O"], &["Relu_O"]),
        qnode("Conv2", "Conv", &["GRU_O", "W2", "B2"], &["Conv2_O"]),
        qnode("", "GRU", &["input", "W_GRU", "R_GRU", "", "", "H_GRU"], &["GRU_O"]),
        qnode("Add", "Add", &["Relu_O", "Conv2_O"], &["output"]),
    ];
    let initializers = names(&["W_GRU", "R_GRU", "H_GRU", "W1", "W2", "B1", "B2"]);
    let sorted = topological_sort(&nodes, &initializers, &names(&["input"])).expect("a DAG");
    assert_eq!(op_types(&sorted), ["GRU", "Conv", "Conv", "Relu", "Add"]);
}

/// test_onnx_model.py, test_topo_sort_constant.
#[test]
fn topo_sort_constant() {
    let nodes = vec![
        qnode("Add", "Add", &["input", "const_output"], &["output"]),
        qnode("", "Constant", &[], &["const_output"]),
    ];
    let sorted = topological_sort(&nodes, &[], &names(&["input"])).expect("a DAG");
    assert_eq!(op_types(&sorted), ["Constant", "Add"]);
}

/// test_onnx_model.py, test_topo_sort_empty_input_output.
#[test]
fn topo_sort_empty_input_output() {
    let nodes = vec![
        qnode("op1_1", "Op1", &["input1"], &["", "", "Op1_1_output"]),
        qnode("op1_2", "Op1", &["input2"], &["", "", "Op1_2_output"]),
        qnode("op3", "Op3", &["", "op2_output"], &["output"]),
        qnode("op2", "Op2", &["Op1_1_output", "Op1_2_output"], &["op2_output"]),
    ];
    let sorted = topological_sort(&nodes, &[], &names(&["input1", "input2"])).expect("a DAG");
    assert_eq!(op_types(&sorted), ["Op1", "Op1", "Op2", "Op3"]);
}

/// A graph by hand: values typed only where `typed` says, weights of 4x4 floats.
fn hand_graph(
    nodes: &[(&str, &str, &[&str], &[&str])],
    typed: &[&str],
    weights: &[&str],
) -> (Model, Vec<Weight<'static>>) {
    let mut g = Graph { name: "name".to_string(), ..Graph::default() };
    let f32x = |dims: &[usize]| ValueType {
        dtype: DataType::F32,
        shape: Some(
            SymbolicShape::new(dims.iter().map(|&d| Dim::Value(d)).collect()).expect("a shape"),
        ),
    };
    let id = |g: &mut Graph, name: &str| -> u32 {
        if let Some(v) = g.value_id(name) {
            return v;
        }
        let ty = typed.contains(&name).then(|| f32x(&[1, 4]));
        g.values.push(Value { name: name.to_string(), ty });
        u32::try_from(g.values.len() - 1).expect("an index")
    };
    let mut table = Vec::new();
    for (i, w) in weights.iter().enumerate() {
        let v = id(&mut g, w);
        g.values[v as usize].ty = Some(f32x(&[4, 4]));
        let data: Vec<u8> = (0..16)
            .flat_map(|k| ((k as f32 - 7.5) * 0.1 * (i as f32 + 1.0)).to_le_bytes())
            .collect();
        table.push(Weight {
            name: (*w).to_string(),
            dtype: DataType::F32,
            dims: vec![4, 4],
            data: data.into(),
        });
        g.initializers.push(Initializer { value: v, tensor: u32::try_from(i).expect("an index") });
    }
    for (op, domain, ins, outs) in nodes {
        let inputs = ins.iter().map(|n| Some(id(&mut g, n))).collect();
        let outputs = outs.iter().map(|n| Some(id(&mut g, n))).collect();
        let version = if domain.is_empty() { 18 } else { 1 };
        g.nodes.push(Node {
            name: String::new(),
            domain: (*domain).to_string(),
            op_type: (*op).to_string(),
            overload: String::new(),
            version,
            inputs,
            outputs,
            attributes: Vec::new(),
        });
    }
    let x = id(&mut g, "X");
    g.inputs.push(x);
    let y = id(&mut g, "Y");
    g.outputs.push(y);
    let opsets = vec![
        Opset { domain: String::new(), version: 18 },
        Opset { domain: CONTRIB.to_string(), version: 1 },
    ];
    (Model { opsets, graph: g, functions: Vec::new() }, table)
}

/// test_quantizer_shape_inference.py, its test of a contrib node: the values after a node whose output has no type have none
/// either; the quantizer cannot type the Cast of a MatMul there and says so, unless a default type is given.
#[test]
fn value_without_type_needs_a_default_type() {
    let nodes: &[(&str, &str, &[&str], &[&str])] = &[
        ("MatMul", "", &["X", "W1"], &["T1"]),
        ("FusedMatMul", CONTRIB, &["T1", "W2"], &["T2"]),
        ("MatMul", "", &["T2", "W3"], &["T3"]),
        ("MatMul", "", &["T3", "W4"], &["Y"]),
    ];
    let (model, weights) = hand_graph(nodes, &["X", "Y", "T1"], &["W1", "W2", "W3", "W4"]);
    let options = DynamicOptions {
        op_types_to_quantize: vec!["MatMul".to_string()],
        ..DynamicOptions::default()
    };
    let none = BTreeSet::new();
    let err =
        quantize_dynamic(&model, &weights, &none, &options).expect_err("a value without type");
    assert!(matches!(err, QuantizeError::UnknownType { ref value } if value == "T3"), "{err}");

    let options = DynamicOptions { default_tensor_type: Some(DataType::F32), ..options };
    let (q, _) = quantize_dynamic(&model, &weights, &none, &options).expect("quantized");
    let mut ops: Vec<&str> = q.graph.nodes.iter().map(|n| n.op_type.as_str()).collect();
    ops.sort_unstable();
    ops.dedup();
    assert_eq!(ops, ["Cast", "DynamicQuantizeLinear", "FusedMatMul", "MatMulInteger", "Mul"]);
}

/// The original's tool converts a model of opset 9 or older to opset 11 before it quantizes; the importer has no
/// converter of versions and refuses such a model with its opset.
#[test]
fn opset_older_than_ten_is_refused() {
    let nodes: &[(&str, &str, &[&str], &[&str])] = &[("MatMul", "", &["X", "W1"], &["Y"])];
    let (mut model, weights) = hand_graph(nodes, &["X", "Y"], &["W1"]);
    model.opsets[0].version = 9;
    let err = quantize_dynamic(&model, &weights, &BTreeSet::new(), &DynamicOptions::default())
        .expect_err("opset 9");
    assert_eq!(err, QuantizeError::OpsetTooOld { version: 9 });
    assert_eq!(
        err.to_string(),
        "OpsetTooOld: opset 9: dynamic quantization needs opset 10 or later; export the model again at opset 10 or later"
    );
}

#[test]
fn default_options_are_the_original_tool_defaults() {
    let o = DynamicOptions::default();
    assert!(!o.per_channel && !o.reduce_range && o.matmul_const_b_only && !o.activation_symmetric);
    assert_eq!(o.weight_type, WeightType::Int8);
    assert!(
        o.op_types_to_quantize.is_empty()
            && o.nodes_to_quantize.is_empty()
            && o.nodes_to_exclude.is_empty()
    );
    assert_eq!(o.weight_symmetric, None);
    assert_eq!(o.default_tensor_type, None);
}
