//! Dynamic quantization (026 FR-127) of graphs made by hand: the cases the original's tool takes that its reference
//! files do not reach (a Gemm that stays, operators left in floats, refusals, nested subgraphs, tensors outside the
//! table).

use std::collections::BTreeSet;

use super::onnx_model::topological_sort;
use super::quant_utils::{compute_data_quant_params, np_maximum, np_minimum};
use super::{DynamicOptions, OUTSIDE_TABLE, QuantizeError, quantize_dynamic};
use crate::model::{
    AttrValue, Attribute, Graph, Initializer, Model, Node, Opset, TensorValue, Value, ValueType,
    Weight,
};
use crate::tensor::{DataType, Dim, SymbolicShape};

const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

type Table = Vec<Weight<'static>>;
type Quantized = Result<(Model, Table), QuantizeError>;

fn f32_type(dims: &[usize]) -> ValueType {
    ValueType {
        dtype: DataType::F32,
        shape: Some(
            SymbolicShape::new(dims.iter().map(|&d| Dim::Value(d)).collect()).expect("a shape"),
        ),
    }
}

/// The value of a name, added without a type when the graph has none.
fn val(g: &mut Graph, name: &str) -> u32 {
    if let Some(v) = g.value_id(name) {
        return v;
    }
    g.values.push(Value { name: name.to_string(), ty: None });
    u32::try_from(g.values.len() - 1).expect("an index")
}

fn typed(g: &mut Graph, name: &str, ty: ValueType) -> u32 {
    let v = val(g, name);
    g.values[v as usize].ty = Some(ty);
    v
}

fn input(g: &mut Graph, name: &str, ty: Option<ValueType>) {
    let v = val(g, name);
    g.values[v as usize].ty = ty;
    g.inputs.push(v);
}

fn output(g: &mut Graph, name: &str) {
    let v = val(g, name);
    g.outputs.push(v);
}

fn ramp(n: usize) -> Vec<f32> {
    (0..n).map(|k| (k as f32 - 3.5) * 0.25).collect()
}

/// A float weight of `g` with its tensor at the end of the table.
fn weight(g: &mut Graph, table: &mut Table, name: &str, dims: &[usize], data: &[f32]) {
    let v = typed(g, name, f32_type(dims));
    let tensor = u32::try_from(table.len()).expect("an index");
    table.push(Weight {
        name: name.to_string(),
        dtype: DataType::F32,
        dims: dims.to_vec(),
        data: data.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>().into(),
    });
    g.initializers.push(Initializer { value: v, tensor });
}

fn node(g: &mut Graph, op: &str, name: &str, ins: &[&str], outs: &[&str], attrs: Vec<Attribute>) {
    let domain = match op {
        "Attention" | "EmbedLayerNormalization" => CONTRIB,
        _ => "",
    };
    let inputs = ins.iter().map(|n| (!n.is_empty()).then(|| val(g, n))).collect();
    let outputs = outs.iter().map(|n| Some(val(g, n))).collect();
    g.nodes.push(Node {
        name: name.to_string(),
        domain: domain.to_string(),
        op_type: op.to_string(),
        overload: String::new(),
        version: if domain.is_empty() { 18 } else { 1 },
        inputs,
        outputs,
        attributes: attrs,
    });
}

fn attr(name: &str, value: AttrValue) -> Attribute {
    Attribute { name: name.to_string(), value }
}

fn model(g: Graph) -> Model {
    let opsets = vec![
        Opset { domain: String::new(), version: 18 },
        Opset { domain: CONTRIB.to_string(), version: 1 },
    ];
    Model { opsets, graph: g, functions: Vec::new() }
}

fn run(g: Graph, table: &Table, options: &DynamicOptions) -> Quantized {
    quantize_dynamic(&model(g), table, &BTreeSet::new(), options)
}

fn ops(g: &Graph) -> Vec<&str> {
    g.nodes.iter().map(|n| n.op_type.as_str()).collect()
}

fn names(g: &Graph, ids: &[u32]) -> Vec<String> {
    ids.iter().map(|&v| g.values[v as usize].name.clone()).collect()
}

fn weight_of<'t>(g: &Graph, table: &'t Table, name: &str) -> Option<&'t Weight<'static>> {
    let v = g.value_id(name)?;
    g.initializers.iter().find(|i| i.value == v).map(|i| &table[i.tensor as usize])
}

/// A graph whose input `X` is a typed float of `[1, 4]`.
fn with_x() -> (Graph, Table) {
    let mut g = Graph { name: "g".to_string(), ..Graph::default() };
    input(&mut g, "X", Some(f32_type(&[1, 4])));
    (g, Table::new())
}

#[test]
fn gemm_that_is_no_matmul_stays_a_gemm() {
    for (alpha, beta) in [(2.0, 1.0), (1.0, 0.5)] {
        let (mut g, mut table) = with_x();
        weight(&mut g, &mut table, "W", &[4, 4], &ramp(16));
        let attrs =
            vec![attr("alpha", AttrValue::Float(alpha)), attr("beta", AttrValue::Float(beta))];
        node(&mut g, "Gemm", "gemm", &["X", "W"], &["Y"], attrs);
        output(&mut g, "Y");
        let (q, _) = run(g, &table, &DynamicOptions::default()).expect("quantized");
        assert_eq!(ops(&q.graph), ["Gemm"], "alpha {alpha} beta {beta}");
    }
}

#[test]
fn gemm_cases_become_matmul() {
    let (mut g, mut table) = with_x();
    // transB 0, no C, no name: one MatMul without a name.
    weight(&mut g, &mut table, "W0", &[4, 4], &ramp(16));
    node(&mut g, "Gemm", "", &["X", "W0"], &["Y0"], Vec::new());
    // transB 1 of a graph input: a Transpose named after the Gemm.
    input(&mut g, "B", Some(f32_type(&[4, 4])));
    node(&mut g, "Gemm", "g1", &["X", "B"], &["Y1"], vec![attr("transB", AttrValue::Int(1))]);
    // transB 1 of a weight of three dimensions: the weight is left as it is.
    weight(&mut g, &mut table, "W3", &[1, 4, 4], &ramp(16));
    node(&mut g, "Gemm", "g3", &["X", "W3"], &["Y3"], vec![attr("transB", AttrValue::Int(1))]);
    // With C and an output without a type: the MatMul output takes no type.
    weight(&mut g, &mut table, "W4", &[4, 4], &ramp(16));
    weight(&mut g, &mut table, "C4", &[4], &ramp(4));
    node(&mut g, "Gemm", "", &["X", "W4", "C4"], &["Y4"], Vec::new());
    for y in ["Y0", "Y1", "Y3", "Y4"] {
        output(&mut g, y);
    }
    let options = DynamicOptions {
        op_types_to_quantize: vec!["Conv".to_string()],
        ..DynamicOptions::default()
    };
    let (q, q_table) = run(g, &table, &options).expect("quantized");
    let g = &q.graph;
    let named: Vec<(&str, &str)> =
        g.nodes.iter().map(|n| (n.op_type.as_str(), n.name.as_str())).collect();
    assert_eq!(
        named,
        [
            ("Transpose", "g1_Transpose"),
            ("MatMul", ""),
            ("MatMul", "g3_MatMul"),
            ("MatMul", ""),
            ("MatMul", "g1_MatMul"),
            ("Add", "")
        ]
    );
    assert_eq!(weight_of(g, &q_table, "W3").expect("W3").dims, vec![1, 4, 4]);
    let matmul_out = g.value_id("Y4_MatMul").expect("the MatMul output");
    assert_eq!(g.values[matmul_out as usize].ty, None);
}

#[test]
fn unused_weight_that_is_a_graph_input_goes_with_its_input() {
    let (mut g, mut table) = with_x();
    weight(&mut g, &mut table, "W", &[4, 4], &ramp(16));
    weight(&mut g, &mut table, "Unused", &[4], &ramp(4));
    let unused = g.value_id("Unused").expect("a value");
    g.inputs.push(unused);
    node(&mut g, "MatMul", "m", &["X", "W"], &["Y"], Vec::new());
    typed(&mut g, "Y", f32_type(&[1, 4]));
    output(&mut g, "Y");
    let (q, _) = run(g, &table, &DynamicOptions::default()).expect("quantized");
    assert_eq!(names(&q.graph, &q.graph.inputs), ["X"]);
}

#[test]
fn values_nothing_gives_are_refused() {
    // Read by an operator left in floats: the cleaning of the weights finds it.
    let (mut g, table) = with_x();
    node(&mut g, "Relu", "r", &["ghost"], &["Y"], Vec::new());
    output(&mut g, "Y");
    let err = run(g, &table, &DynamicOptions::default()).expect_err("unknown");
    assert_eq!(err, QuantizeError::UnknownTensors { names: vec!["ghost".to_string()] });
    // Quantized as an activation.
    let (mut g, mut table) = with_x();
    weight(&mut g, &mut table, "W", &[4, 4], &ramp(16));
    node(&mut g, "MatMul", "m", &["ghost", "W"], &["Y"], Vec::new());
    output(&mut g, "Y");
    let err = run(g, &table, &DynamicOptions::default()).expect_err("unknown");
    assert_eq!(err, QuantizeError::UnknownTensors { names: vec!["ghost".to_string()] });
}

#[test]
fn a_cycle_is_no_dag() {
    let a =
        super::onnx_model::QNode::make("Relu", vec!["b".into()], vec!["a".into()], "", Vec::new());
    let b =
        super::onnx_model::QNode::make("Relu", vec!["a".into()], vec!["b".into()], "", Vec::new());
    assert_eq!(topological_sort(&[a, b], &[], &[]).expect_err("a cycle"), QuantizeError::NotADag);
    assert_eq!(QuantizeError::NotADag.to_string(), "graph is not a DAG");
}

#[test]
fn weight_read_by_a_loop_body_stays() {
    let (mut g, mut table) = with_x();
    weight(&mut g, &mut table, "W", &[4, 4], &ramp(16));
    let mut body = Graph { name: "body".to_string(), ..Graph::default() };
    input(&mut body, "i", None);
    input(&mut body, "cond", None);
    node(&mut body, "Add", "", &["X", "W"], &["s"], Vec::new());
    node(&mut body, "Identity", "", &["cond"], &["cond_out"], Vec::new());
    // A Gemm of a weight of the body that is also one of its inputs: the input goes with the transposition.
    weight(&mut body, &mut table, "i", &[4, 2], &ramp(8));
    node(&mut body, "Gemm", "", &["X", "i"], &["t"], vec![attr("transB", AttrValue::Int(1))]);
    output(&mut body, "cond_out");
    output(&mut body, "s");
    output(&mut body, "t");
    input(&mut g, "n", None);
    input(&mut g, "c", None);
    let attrs = vec![attr("body", AttrValue::Graph(body))];
    node(&mut g, "Loop", "loop", &["n", "c"], &["Y", "T"], attrs);
    output(&mut g, "Y");
    let (q, q_table) = run(g, &table, &DynamicOptions::default()).expect("quantized");
    assert!(weight_of(&q.graph, &q_table, "W").is_some());
    let AttrValue::Graph(body) = &q.graph.nodes[0].attributes[0].value else { panic!("a body") };
    assert_eq!(names(body, &body.inputs), ["cond"]);
    assert_eq!(weight_of(body, &q_table, "i").expect("i").dims, vec![2, 4]);
}

/// The cases of the operators the other tests leave: a MatMul whose B is no float, a MatMul without its B, a Gather
/// the options leave out, a Gemm without a name reading a B that is no weight.
#[test]
fn operator_edges() {
    let (mut g, table) = with_x();
    input(&mut g, "Bu", None);
    node(&mut g, "MatMul", "m", &["X", "Bu"], &["Y"], Vec::new());
    output(&mut g, "Y");
    let (q, _) = run(g, &table, &DynamicOptions::default()).expect("quantized");
    assert_eq!(ops(&q.graph), ["MatMul"]);

    let (mut g, table) = with_x();
    node(&mut g, "MatMul", "half", &["X"], &["Y"], Vec::new());
    output(&mut g, "Y");
    let options = DynamicOptions { matmul_const_b_only: false, ..DynamicOptions::default() };
    let err = run(g, &table, &options).expect_err("no B");
    assert_eq!(err, QuantizeError::MissingInput { node: "half".to_string(), index: 1 });

    let (mut g, mut table) = with_x();
    weight(&mut g, &mut table, "E", &[4, 4], &ramp(16));
    input(&mut g, "idx", None);
    node(&mut g, "Gather", "gather", &["E", "idx"], &["Y"], Vec::new());
    output(&mut g, "Y");
    let options = DynamicOptions {
        nodes_to_exclude: vec!["gather".to_string()],
        ..DynamicOptions::default()
    };
    let (q, _) = run(g, &table, &options).expect("quantized");
    assert_eq!(ops(&q.graph), ["Gather"]);

    let (mut g, table) = with_x();
    input(&mut g, "B", Some(f32_type(&[4, 4])));
    node(&mut g, "Gemm", "", &["X", "B"], &["Y"], vec![attr("transB", AttrValue::Int(1))]);
    output(&mut g, "Y");
    let options = DynamicOptions {
        op_types_to_quantize: vec!["Conv".to_string()],
        ..DynamicOptions::default()
    };
    let (q, _) = run(g, &table, &options).expect("quantized");
    assert_eq!(ops(&q.graph), ["Transpose", "MatMul"]);
    assert!(q.graph.nodes.iter().all(|n| n.name.is_empty()));
}

#[test]
fn constant_nodes_the_loader_does_not_make_stay_nodes() {
    let (mut g, _) = with_x();
    let value = attr("value", AttrValue::Tensor(TensorValue::Table(0)));
    node(&mut g, "Constant", "two", &[], &["C1", "C2"], vec![value.clone()]);
    node(&mut g, "Constant", "other", &[], &["C3"], vec![value]);
    g.nodes[1].domain = "x".to_string();
    node(&mut g, "Sum", "s", &["X", "C1", "C3"], &["Y"], Vec::new());
    output(&mut g, "Y");
    let mut table = Table::new();
    let mut scratch = Graph::default();
    weight(&mut scratch, &mut table, "T", &[4], &ramp(4));
    let (q, _) = run(g, &table, &DynamicOptions::default()).expect("quantized");
    assert_eq!(ops(&q.graph), ["Constant", "Constant", "Sum"]);
    assert!(q.graph.initializers.is_empty());
}

/// A tensor index outside the table: a weight with one is no weight of the result, and an attribute's stays outside
/// the new table instead of taking the place of the next tensor copied there.
#[test]
fn tensors_outside_the_table() {
    let (mut g, mut table) = with_x();
    weight(&mut g, &mut table, "W", &[4], &ramp(4));
    let lost = typed(&mut g, "Lost", f32_type(&[4]));
    g.initializers.push(Initializer { value: lost, tensor: 99 });
    let inline = TensorValue::Inline { dtype: DataType::F32, dims: vec![1], data: vec![0; 4] };
    let attrs = vec![
        attr("a", AttrValue::Tensor(TensorValue::Table(98))),
        attr("b", AttrValue::Tensor(TensorValue::Table(0))),
        attr(
            "c",
            AttrValue::Tensors(vec![TensorValue::Table(0), inline.clone(), TensorValue::Table(97)]),
        ),
    ];
    node(&mut g, "Custom", "c", &["X", "W"], &["Y"], attrs);
    output(&mut g, "Y");
    let (q, q_table) = run(g, &table, &DynamicOptions::default()).expect("quantized");
    assert!(weight_of(&q.graph, &q_table, "Lost").is_none());
    let a = &q.graph.nodes[0].attributes;
    assert_eq!(a[0].value, AttrValue::Tensor(TensorValue::Table(OUTSIDE_TABLE)));
    let AttrValue::Tensor(TensorValue::Table(b)) = a[1].value else { panic!("a table tensor") };
    assert_eq!(q_table[b as usize].name, "W");
    assert_eq!(
        a[2].value,
        AttrValue::Tensors(vec![TensorValue::Table(b), inline, TensorValue::Table(OUTSIDE_TABLE)])
    );
}

#[test]
fn gather_output_read_by_a_float_node_and_by_the_graph() {
    let (mut g, mut table) = with_x();
    weight(&mut g, &mut table, "E", &[4, 4], &ramp(16));
    input(&mut g, "idx", None);
    node(&mut g, "Gather", "gather", &["E", "idx"], &["G"], Vec::new());
    typed(&mut g, "G", f32_type(&[4, 4]));
    // A float node reading the 8-bit G twice gets one DequantizeLinear.
    node(&mut g, "Add", "add", &["G", "G"], &["R"], Vec::new());
    // A Gather of a value that is no weight stays.
    node(&mut g, "Gather", "plain", &["X", "idx"], &["P"], Vec::new());
    // A Gather whose 8-bit output only the graph reads gets its DequantizeLinear at the end.
    weight(&mut g, &mut table, "E2", &[4, 4], &ramp(16));
    node(&mut g, "Gather", "only", &["E2", "idx"], &["G2"], Vec::new());
    typed(&mut g, "G2", f32_type(&[4, 4]));
    for y in ["G", "R", "P", "G2"] {
        output(&mut g, y);
    }
    let (q, _) = run(g, &table, &DynamicOptions::default()).expect("quantized");
    let dq: Vec<&str> = q
        .graph
        .nodes
        .iter()
        .filter(|n| n.op_type == "DequantizeLinear")
        .map(|n| n.name.as_str())
        .collect();
    assert_eq!(dq, ["G_DequantizeLinear", "G2_DequantizeLinear"], "{:?}", ops(&q.graph));
    assert_eq!(ops(&q.graph).iter().filter(|o| **o == "Gather").count(), 3);
}

#[test]
fn conv_cases() {
    // Per channel, the Conv is still quantized per tensor; without a bias there is no Add.
    let (mut g, mut table) = with_x();
    weight(&mut g, &mut table, "Wc", &[4, 4], &ramp(16));
    node(&mut g, "Conv", "conv", &["X", "Wc"], &["Y"], Vec::new());
    typed(&mut g, "Y", f32_type(&[1, 4]));
    output(&mut g, "Y");
    let options = DynamicOptions { per_channel: true, ..DynamicOptions::default() };
    let (q, q_table) = run(g.clone(), &table, &options).expect("quantized");
    assert!(!ops(&q.graph).contains(&"Add"));
    assert_eq!(
        weight_of(&q.graph, &q_table, "Wc_scale").expect("a scale").dims,
        Vec::<usize>::new()
    );
    // Excluded: in floats.
    let options =
        DynamicOptions { nodes_to_exclude: vec!["conv".to_string()], ..DynamicOptions::default() };
    let (q, _) = run(g, &table, &options).expect("quantized");
    assert_eq!(ops(&q.graph), ["Conv"]);
    // A bias with a W that is no weight.
    let (mut g, mut table) = with_x();
    input(&mut g, "Wi", Some(f32_type(&[4, 4])));
    weight(&mut g, &mut table, "Bc", &[4], &ramp(4));
    node(&mut g, "Conv", "conv", &["X", "Wi", "Bc"], &["Y"], Vec::new());
    typed(&mut g, "Y", f32_type(&[1, 4]));
    output(&mut g, "Y");
    let err = run(g, &table, &DynamicOptions::default()).expect_err("no weight");
    assert_eq!(err, QuantizeError::NotAWeight { value: "Wi".to_string() });
}

#[test]
fn matmul_cases() {
    // Neither input is a float: in floats.
    let mut g = Graph::default();
    input(&mut g, "A", None);
    input(&mut g, "B", None);
    node(&mut g, "MatMul", "m", &["A", "B"], &["Y"], Vec::new());
    output(&mut g, "Y");
    let (q, _) = run(g, &Table::new(), &DynamicOptions::default()).expect("quantized");
    assert_eq!(ops(&q.graph), ["MatMul"]);
    // Two activations, when B need not be a weight.
    let (mut g, table) = with_x();
    input(&mut g, "X2", Some(f32_type(&[4, 4])));
    node(&mut g, "MatMul", "m", &["X", "X2"], &["Y"], Vec::new());
    typed(&mut g, "Y", f32_type(&[1, 4]));
    output(&mut g, "Y");
    let options = DynamicOptions { matmul_const_b_only: false, ..DynamicOptions::default() };
    let (q, _) = run(g, &table, &options).expect("quantized");
    assert!(ops(&q.graph).contains(&"MatMulInteger"));
}

#[test]
fn per_channel_weights_out_of_the_ordinary() {
    let per_channel = DynamicOptions { per_channel: true, ..DynamicOptions::default() };
    // A scalar has no last axis.
    let (mut g, mut table) = with_x();
    weight(&mut g, &mut table, "S", &[], &[1.0]);
    node(&mut g, "MatMul", "m", &["X", "S"], &["Y"], Vec::new());
    output(&mut g, "Y");
    let err = run(g, &table, &per_channel).expect_err("no axis");
    assert_eq!(err, QuantizeError::InvalidAxis { value: "S".to_string(), axis: -1 });
    // A NaN, and channels without elements.
    for (dims, data) in [(vec![2, 2], vec![f32::NAN, 1.0, 2.0, 3.0]), (vec![0, 4], Vec::new())] {
        let (mut g, mut table) = with_x();
        weight(&mut g, &mut table, "W", &dims, &data);
        node(&mut g, "MatMul", "m", &["X", "W"], &["Y"], Vec::new());
        typed(&mut g, "Y", f32_type(&[1, 4]));
        output(&mut g, "Y");
        let (q, q_table) = run(g, &table, &per_channel).expect("quantized");
        let scale = weight_of(&q.graph, &q_table, "W_scale").expect("a scale");
        assert_eq!(scale.dims, vec![dims[1]], "{dims:?}");
    }
}

#[test]
fn nan_and_empty_data_params() {
    assert!(np_minimum(f32::NAN, 1.0).is_nan() && np_minimum(1.0, f32::NAN).is_nan());
    assert!(np_maximum(f32::NAN, 1.0).is_nan() && np_maximum(1.0, f32::NAN).is_nan());
    assert_eq!(np_minimum(1.0, 2.0), 1.0);
    assert_eq!(np_maximum(1.0, 2.0), 2.0);
    assert_eq!(compute_data_quant_params(&[], DataType::U8, false, false), (0, 1.0));
}

#[test]
fn transpose_of_a_float_value_stays() {
    let (mut g, table) = with_x();
    node(&mut g, "Transpose", "t", &["X"], &["Y"], Vec::new());
    output(&mut g, "Y");
    let (q, _) = run(g, &table, &DynamicOptions::default()).expect("quantized");
    assert_eq!(ops(&q.graph), ["Transpose"]);
    assert_eq!(
        names(&q.graph, &q.graph.nodes[0].inputs.iter().flatten().copied().collect::<Vec<_>>()),
        ["X"]
    );
}

#[test]
fn attention_without_bias_is_refused() {
    let (mut g, mut table) = with_x();
    weight(&mut g, &mut table, "Wa", &[4, 12], &ramp(48));
    node(&mut g, "Attention", "att", &["X", "Wa"], &["Y"], Vec::new());
    output(&mut g, "Y");
    let err = run(g, &table, &DynamicOptions::default()).expect_err("no bias");
    assert_eq!(err, QuantizeError::MissingInput { node: "att".to_string(), index: 2 });
}

#[test]
fn embed_layer_norm_with_three_outputs_stays() {
    let (mut g, mut table) = with_x();
    for w in ["We", "Wp", "Ws", "G", "B"] {
        weight(&mut g, &mut table, w, &[4, 4], &ramp(16));
    }
    input(&mut g, "ids", None);
    input(&mut g, "seg", None);
    let ins = ["ids", "seg", "We", "Wp", "Ws", "G", "B"];
    node(&mut g, "EmbedLayerNormalization", "e", &ins, &["Y", "M", "S"], Vec::new());
    for y in ["Y", "M", "S"] {
        output(&mut g, y);
    }
    let (q, _) = run(g, &table, &DynamicOptions::default()).expect("quantized");
    assert_eq!(ops(&q.graph), ["EmbedLayerNormalization"]);
}

/// An LSTM of `x` with W and R `[1, 8, 2]` weights named with `tag`.
fn lstm(g: &mut Graph, table: &mut Table, tag: &str, x: &str, w: &str, r: &str) {
    for name in [w, r] {
        if g.value_id(name).is_none() {
            weight(g, table, name, &[1, 8, 2], &ramp(16));
        }
    }
    let y = format!("Y{tag}");
    node(g, "LSTM", &format!("lstm{tag}"), &[x, w, r], &[&y], Vec::new());
    output(g, &y);
}

#[test]
fn lstm_cases() {
    // W, then R, no float weight; W of two dimensions: in floats.
    let mut cases = Vec::new();
    for (w_input, r_input, w_dims) in [(true, false, 3), (false, true, 3), (false, false, 2)] {
        let (mut g, mut table) = with_x();
        for (name, is_input) in [("W", w_input), ("R", r_input)] {
            if is_input {
                input(&mut g, name, Some(f32_type(&[1, 8, 2])));
            } else if w_dims == 2 && name == "W" {
                weight(&mut g, &mut table, name, &[8, 2], &ramp(16));
            } else {
                weight(&mut g, &mut table, name, &[1, 8, 2], &ramp(16));
            }
        }
        lstm(&mut g, &mut table, "", "X", "W", "R");
        let (q, _) = run(g, &table, &DynamicOptions::default()).expect("quantized");
        cases.push(ops(&q.graph).join(","));
    }
    assert_eq!(cases, ["LSTM", "LSTM", "LSTM"]);
    // Two LSTMs that share W and R, the second reading the 8-bit output of a Gather: the weights are quantized once
    // and the Gather's output comes back in floats for the second.
    let (mut g, mut table) = with_x();
    weight(&mut g, &mut table, "E", &[4, 4], &ramp(16));
    input(&mut g, "idx", None);
    node(&mut g, "Gather", "gather", &["E", "idx"], &["G"], Vec::new());
    typed(&mut g, "G", f32_type(&[4, 4]));
    lstm(&mut g, &mut table, "1", "X", "W", "R");
    lstm(&mut g, &mut table, "2", "G", "W", "R");
    let (q, q_table) = run(g, &table, &DynamicOptions::default()).expect("quantized");
    let lstms = ops(&q.graph).iter().filter(|o| **o == "DynamicQuantizeLSTM").count();
    assert_eq!(lstms, 2, "{:?}", ops(&q.graph));
    assert!(ops(&q.graph).contains(&"DequantizeLinear"));
    assert!(weight_of(&q.graph, &q_table, "W_quantized").is_some());
}

/// A graph of nested If nodes whose Gemm nodes read weights of their own graph, of the graphs around them and of the
/// main graph, a value that is no weight, and a weight whose tensor is outside the table.
#[test]
fn gemm_in_nested_subgraphs() {
    let trans_b = || vec![attr("transB", AttrValue::Int(1))];
    let (mut main, mut table) = with_x();
    weight(&mut main, &mut table, "Wm", &[4, 4], &ramp(16));
    input(&mut main, "cond", None);

    let mut g2 = Graph { name: "g2".to_string(), ..Graph::default() };
    node(&mut g2, "Gemm", "deep", &["X", "Wt"], &["d"], trans_b());
    output(&mut g2, "d");

    let mut g1 = Graph { name: "g1".to_string(), ..Graph::default() };
    node(&mut g1, "Gemm", "mid", &["X", "Wt"], &["m"], trans_b());
    let branches = |then: Graph| {
        let mut other = Graph { name: "e".to_string(), ..Graph::default() };
        node(&mut other, "Identity", "", &["X"], &["o"], Vec::new());
        output(&mut other, "o");
        vec![
            attr("then_branch", AttrValue::Graph(then)),
            attr("else_branch", AttrValue::Graph(other)),
        ]
    };
    node(&mut g1, "If", "inner", &["cond"], &["i"], branches(g2));
    output(&mut g1, "m");

    let mut g0 = Graph { name: "g0".to_string(), ..Graph::default() };
    weight(&mut g0, &mut table, "Wt", &[2, 4], &ramp(8));
    weight(&mut g0, &mut table, "Wbad", &[4, 4], &ramp(16));
    g0.initializers.last_mut().expect("Wbad").tensor = 99;
    node(&mut g0, "Gemm", "", &["X", "Wt"], &["h"], trans_b());
    node(&mut g0, "Gemm", "plain", &["X", "Wm"], &["p"], Vec::new());
    node(&mut g0, "Gemm", "main", &["X", "Wm"], &["q"], trans_b());
    node(&mut g0, "Gemm", "bad", &["X", "Wbad"], &["b"], trans_b());
    node(&mut g0, "Gemm", "t1", &["X", "Xb"], &["t1"], trans_b());
    node(&mut g0, "Gemm", "t2", &["X", "Xb"], &["t2"], trans_b());
    node(&mut g0, "If", "outer", &["cond"], &["k"], branches(g1));
    output(&mut g0, "h");

    input(&mut main, "Xb", Some(f32_type(&[4, 4])));
    // The attributes out of order: the node is made again with them sorted.
    let mut attrs = branches(g0);
    attrs.reverse();
    node(&mut main, "If", "top", &["cond"], &["Y"], attrs);
    output(&mut main, "Y");
    let (q, q_table) = run(main, &table, &DynamicOptions::default()).expect("quantized");

    let top = &q.graph.nodes[0];
    assert_eq!(top.attributes[0].name, "else_branch");
    let AttrValue::Graph(g0) = &top.attributes[1].value else { panic!("then_branch") };
    // Transposed three times: here, from one depth down and from two.
    assert_eq!(weight_of(g0, &q_table, "Wt").expect("Wt").dims, vec![4, 2]);
    assert!(weight_of(g0, &q_table, "Wbad").is_none());
    assert_eq!(weight_of(&q.graph, &q_table, "Wm").expect("Wm").dims, vec![4, 4]);
    let transposes: Vec<&str> =
        g0.nodes.iter().filter(|n| n.op_type == "Transpose").map(|n| n.name.as_str()).collect();
    assert_eq!(transposes, ["t1_Transpose", "t2_Transpose"]);
    let unnamed = g0.nodes.iter().find(|n| n.op_type == "MatMul").expect("a MatMul");
    assert_eq!(unnamed.name, "");
}
