// Origin: bb94dce486c8e884c09c84f8c73913d7429e1636bec15eadaf3067604073c9ea
// Origin: 803074ac0ad0a3a2ec45556748e11b75006cbc1d8800d332802fe92ceee7f416
// Origin: ef3fde40a9568fcf1ed4f735b720b61650771ab52a3380f3d2bf1b6cba2ae37d
// Origin: b94d22136e013e6b84eceb0007af17b5745e53b1072fc8b75ef305fa387ee0f1
// Origin: 3b1c0804e0002dd312b4252d16904728ec8221b10743eafd730e5e3d1f494f8d
// Origin: e04999e8e7abf1d6ef2c6f4747e39a7475186f9aa689417b4a7a205c89e2170c
// Origin: 21125ef35934430887e9afbd023287020cf447eb8a101e55ac97d1efe0c319ed
// Origin: 70b680ea3ec0e631f382a53ace790e6012fd6e95dc3b468f20ff91095d6bfd72
// Origin: 896aca0843e4781909481e0c26855a9fda2426df1900c208ed294f3e5f677783
// Origin: 0b73f64fc98856433ce579dcaeb4ab915aba9add81080449e79c335d5747bce3
//! Dynamic quantization (026 T297, FR-127): the original's tests of its quantization tool that cover dynamic
//! quantization, translated.
//!
//! The reference of each case is the graph the original's tool gives (`quantize_dynamic`, its default configuration
//! and the options of `cases.tsv`): teseladb-compat builds the float models with the builders of the original's tests
//! (MatMul, Conv, Gemm, Attention, EmbedLayerNormalization, the per-channel weight read by an Identity) and a few of
//! its own (Gather with Transpose, LSTM, the exclusion options, a MatMul whose B is not a weight, a graph already
//! quantized), quantizes each with the original's tool and pins both files (`scripts/quantize-cases.sha256`, fetched
//! to `.tools/quantize/`). Each case here quantizes the float model and compares the result with the original's: the
//! same nodes in the same order with the same names, values and attributes, and the same weights with the same bytes
//! (8-bit weights, scales and zero points). The original's tests of `quant_utils`, of `ONNXModel.topological_sort` and
//! of the quantizer without a type follow. Its tests of static, QDQ, float 8 and 4-bit quantization, of subgraphs (a
//! downloaded model with `EnableSubgraph`) and of the symmetric flags of calibration are not dynamic quantization in
//! its default configuration and are not translated.

use std::fs;
use std::path::PathBuf;

use super::onnx_model::{QNode, topological_sort};
use super::quant_utils::{compute_scale_zp, get_qmin_qmax};
use super::{DynamicOptions, QuantizeError, WeightType, quantize_dynamic};
use crate::model::section::write_section;
use crate::model::{Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight};
use crate::onnx::{Limits, NoExternalFiles};
use crate::shape::infer::infer_model;
use crate::tensor::{DataType, Dim, SymbolicShape};

/// Where `scripts/fetch-pinned.sh` leaves the cases, from the crate's folder.
const CASES_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.tools/quantize");
/// The list that pins them.
const CASES_LIST: &str = "scripts/quantize-cases.sha256";
/// The float model of a case.
const FLOAT: &str = "float.onnx";
/// The original tool's result.
const QUANTIZED: &str = "quantized.onnx";
/// An empty list in `cases.tsv`.
const NONE: &str = "-";
/// A weight type of `cases.tsv`.
const WEIGHT_U8: &str = "u8";
const WEIGHT_S8: &str = "s8";
/// Domain of the original's contrib operators.
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

fn read(case: &str, file: &str) -> Vec<u8> {
    let path = PathBuf::from(CASES_DIR).join(case).join(file);
    fs::read(&path).unwrap_or_else(|e| {
        panic!("{}: {e}; run scripts/fetch-pinned.sh {CASES_LIST}", path.display())
    })
}

/// The options of a case, from its row of `cases.tsv`.
fn options_of(case: &str) -> DynamicOptions {
    let table = String::from_utf8(read("", "cases.tsv")).expect("UTF-8");
    let row = table
        .lines()
        .skip(1)
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .find(|cols| cols[0] == case)
        .unwrap_or_else(|| panic!("{case} not in cases.tsv"));
    let names = |col: &str| -> Vec<String> {
        if col == NONE { Vec::new() } else { col.split(',').map(str::to_string).collect() }
    };
    let weight_type = match row[3] {
        WEIGHT_U8 => WeightType::UInt8,
        WEIGHT_S8 => WeightType::Int8,
        other => panic!("weight type {other}"),
    };
    DynamicOptions {
        per_channel: row[1] == "1",
        reduce_range: row[2] == "1",
        weight_type,
        nodes_to_quantize: names(row[4]),
        nodes_to_exclude: names(row[5]),
        op_types_to_quantize: names(row[6]),
        ..DynamicOptions::default()
    }
}

/// Loads a file of the format with the types of its values inferred, as the importer's step 5 leaves it.
fn load(bytes: &[u8]) -> (Model, Vec<Weight<'_>>) {
    let loaded = crate::model::load(bytes, &Limits::default(), &NoExternalFiles).expect("a model");
    let model = infer_model(&loaded.model, &loaded.weights).expect("types inferred");
    (model, loaded.weights)
}

/// What a quantized graph is, line by line: opsets, inputs, outputs, each node with its name, operator, values and
/// attributes, and each weight with its type, dimensions and bytes.
fn dump(model: &Model, weights: &[Weight<'_>]) -> Vec<String> {
    let g = &model.graph;
    let name = |id: u32| g.values[id as usize].name.clone();
    let mut lines: Vec<String> =
        model.opsets.iter().map(|o| format!("opset '{}' {}", o.domain, o.version)).collect();
    lines.extend(g.inputs.iter().map(|&v| format!("input {}", name(v))));
    lines.extend(g.outputs.iter().map(|&v| format!("output {}", name(v))));
    for n in &g.nodes {
        let values = |vs: &[Option<u32>]| {
            vs.iter().map(|v| v.map(name).unwrap_or_default()).collect::<Vec<_>>()
        };
        let attrs: Vec<String> =
            n.attributes.iter().map(|a| format!("{}={:?}", a.name, a.value)).collect();
        lines.push(format!(
            "node '{}' '{}' {} v{} {:?} -> {:?} {:?}",
            n.name,
            n.domain,
            n.op_type,
            n.version,
            values(&n.inputs),
            values(&n.outputs),
            attrs
        ));
    }
    for i in &g.initializers {
        let w = &weights[i.tensor as usize];
        lines.push(format!("weight {} {:?} {:?} {:?}", name(i.value), w.dtype, w.dims, w.data));
    }
    lines
}

/// Quantizes the float model of a case with its options and compares the result with the original tool's.
fn check_case(case: &str) {
    let float = read(case, FLOAT);
    let (model, weights) = load(&float);
    let (quantized, q_weights) = quantize_dynamic(&model, &weights, &options_of(case))
        .unwrap_or_else(|e| panic!("{case}: {e}"));
    let reference = read(case, QUANTIZED);
    let (expected, e_weights) = load(&reference);
    let got = dump(&quantized, &q_weights);
    let want = dump(&expected, &e_weights);
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        assert_eq!(g, w, "{case}: line {i}");
    }
    assert_eq!(got.len(), want.len(), "{case}: {got:#?}");
    // Every weight of the table is a weight of the graph: the float weights that went to 8 bits are gone.
    assert_eq!(
        q_weights.len(),
        quantized.graph.initializers.len(),
        "{case}: weights left in the table"
    );
}

macro_rules! reference_cases {
    ($($case:ident),* $(,)?) => {
        $(
            #[test]
            fn $case() {
                check_case(stringify!($case));
            }
        )*
        /// Every case of `cases.tsv`, for the tests that run them all.
        const ALL_CASES: &[&str] = &[$(stringify!($case)),*];
    };
}

mod reference {
    use super::check_case;

    reference_cases!(
        matmul,
        matmul_per_channel,
        matmul_reduce_range,
        matmul_per_channel_reduce_range,
        matmul_u8,
        matmul_u8_per_channel,
        matmul_opset10,
        conv_u8,
        conv,
        gemm_u8,
        attention,
        attention_per_channel_reduce_range,
        attention_qkv_hidden_sizes,
        embed_layernorm,
        embed_layernorm_empty_segment,
        weight_shared_by_identity,
        weight_shared_by_identity_per_tensor,
        nodes_to_exclude,
        nodes_to_quantize,
        op_types_to_quantize,
        matmul_activation_b,
        gather_transpose_matmul,
        lstm,
        lstm_bidirectional_per_channel,
        lstm_bidirectional_reduce_range,
        already_quantized,
    );

    #[test]
    fn every_case_of_the_table_has_its_test() {
        let table = String::from_utf8(super::read("", "cases.tsv")).expect("UTF-8");
        let names: Vec<&str> = table.lines().skip(1).filter_map(|l| l.split('\t').next()).collect();
        assert_eq!(names, ALL_CASES);
    }

    pub(super) fn all() -> &'static [&'static str] {
        ALL_CASES
    }
}

/// The bytes of a quantized model: its graph section and its weights in order.
fn bytes_of(model: &Model, weights: &[Weight<'_>]) -> Vec<u8> {
    let mut out = write_section(model).expect("a section");
    for w in weights {
        out.extend_from_slice(w.name.as_bytes());
        out.extend_from_slice(&w.data);
    }
    out
}

#[test]
fn two_runs_give_the_same_bytes() {
    for case in reference::all() {
        let float = read(case, FLOAT);
        let (model, weights) = load(&float);
        let options = options_of(case);
        let (a, wa) = quantize_dynamic(&model, &weights, &options).expect("quantized");
        let (b, wb) = quantize_dynamic(&model, &weights, &options).expect("quantized");
        assert_eq!(bytes_of(&a, &wa), bytes_of(&b, &wb), "{case}");
    }
}

#[test]
fn already_quantized_graph_is_left_as_it_is() {
    let float = read("already_quantized", FLOAT);
    let (model, weights) = load(&float);
    let (quantized, q_weights) =
        quantize_dynamic(&model, &weights, &DynamicOptions::default()).expect("quantized");
    assert_eq!(dump(&quantized, &q_weights), dump(&model, &weights));
}

/// test_quant_issues.py, test_dynamic_quantize_per_channel_emits_axis_attribute: the DequantizeLinear that gives the
/// Identity its float weight back has axis -1 and a scale of one value per column.
#[test]
fn per_channel_dequantize_has_its_axis() {
    let float = read("weight_shared_by_identity", FLOAT);
    let (model, weights) = load(&float);
    let options = DynamicOptions { per_channel: true, ..DynamicOptions::default() };
    let (q, q_weights) = quantize_dynamic(&model, &weights, &options).expect("quantized");
    let g = &q.graph;
    let weight_of = |v: u32| {
        g.initializers.iter().find(|i| i.value == v).map(|i| &q_weights[i.tensor as usize])
    };
    let dq = g
        .nodes
        .iter()
        .find(|n| n.op_type == "DequantizeLinear" && n.inputs[0].and_then(weight_of).is_some())
        .expect("a DequantizeLinear of a weight");
    let axis = dq.attribute("axis").and_then(|a| a.as_int());
    assert_eq!(axis, Some(-1));
    let scale = dq.inputs[1].and_then(weight_of).expect("a scale weight");
    assert_eq!(scale.dims, vec![8]);
}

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
    let err = quantize_dynamic(&model, &weights, &options).expect_err("a value without type");
    assert!(matches!(err, QuantizeError::UnknownType { ref value } if value == "T3"), "{err}");

    let options = DynamicOptions { default_tensor_type: Some(DataType::F32), ..options };
    let (q, _) = quantize_dynamic(&model, &weights, &options).expect("quantized");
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
    let err = quantize_dynamic(&model, &weights, &DynamicOptions::default()).expect_err("opset 9");
    assert_eq!(err, QuantizeError::OpsetTooOld { version: 9 });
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
