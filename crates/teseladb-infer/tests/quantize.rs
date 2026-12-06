// Origin: bb94dce486c8e884c09c84f8c73913d7429e1636bec15eadaf3067604073c9ea
// Origin: 803074ac0ad0a3a2ec45556748e11b75006cbc1d8800d332802fe92ceee7f416
// Origin: ef3fde40a9568fcf1ed4f735b720b61650771ab52a3380f3d2bf1b6cba2ae37d
// Origin: b94d22136e013e6b84eceb0007af17b5745e53b1072fc8b75ef305fa387ee0f1
// Origin: 3b1c0804e0002dd312b4252d16904728ec8221b10743eafd730e5e3d1f494f8d
// Origin: e04999e8e7abf1d6ef2c6f4747e39a7475186f9aa689417b4a7a205c89e2170c
// Origin: 0b73f64fc98856433ce579dcaeb4ab915aba9add81080449e79c335d5747bce3
//! Dynamic quantization against the original's tool (026 T297, FR-127): the original's tests of its quantization tool
//! that cover dynamic quantization, translated.
//!
//! The reference of each case is the graph the original's tool gives (`quantize_dynamic`, its default configuration
//! and the options of `cases.tsv`): teseladb-compat builds the float models with the builders of the original's tests
//! (MatMul, Conv, Gemm, Attention, EmbedLayerNormalization, the per-channel weight read by an Identity) and a few of
//! its own (Gather with Transpose, LSTM, the exclusion options, a MatMul whose B is not a weight, a graph already
//! quantized, a MatMul whose B is a Constant node's output, Gemm nodes inside the branches of an If), quantizes each with the original's tool and pins both files (`scripts/quantize-cases.sha256`, fetched
//! to `.tools/quantize/`). Each case here quantizes the float model and compares the result with the original's: the
//! same nodes in the same order with the same names, values and attributes, and the same weights with the same bytes
//! (8-bit weights, scales and zero points). The cases are files, so they live here and not in the crate, which reads
//! none (principle II); `src/quantize/tests.rs` has the original's tests that need no file. Its tests of static, QDQ,
//! float 8 and 4-bit quantization, of subgraphs (a downloaded model with `EnableSubgraph`) and of the symmetric flags
//! of calibration are not dynamic quantization in its default configuration and are not translated.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use teseladb_infer::model::section::write_section;
use teseladb_infer::model::{AttrValue, Graph, Model, Weight};
use teseladb_infer::onnx::{Limits, NoExternalFiles};
use teseladb_infer::quantize::{DynamicOptions, WeightType, quantize_dynamic};
use teseladb_infer::shape::infer::infer_model;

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

/// A model loaded from a file of the format with the types of its values inferred, as the importer's step 5 leaves
/// it, with its weights and the names of those that were Constant nodes.
struct Loaded<'a> {
    model: Model,
    weights: Vec<Weight<'a>>,
    constants: BTreeSet<String>,
}

fn load(bytes: &[u8]) -> Loaded<'_> {
    let loaded =
        teseladb_infer::model::load(bytes, &Limits::default(), &NoExternalFiles).expect("a model");
    let model = infer_model(&loaded.model, &loaded.weights).expect("types inferred");
    Loaded { model, weights: loaded.weights, constants: loaded.constants }
}

/// What a quantized model is, line by line: its opsets, then its main graph.
fn dump(model: &Model, weights: &[Weight<'_>]) -> Vec<String> {
    let mut lines: Vec<String> =
        model.opsets.iter().map(|o| format!("opset '{}' {}", o.domain, o.version)).collect();
    dump_graph(&model.graph, weights, "", &mut lines);
    lines
}

/// A graph by names: inputs, outputs, each node with its name, operator, values and attributes (a subgraph with the
/// same lines, indented, after its node), and each weight with its type, dimensions and bytes.
fn dump_graph(g: &Graph, weights: &[Weight<'_>], indent: &str, lines: &mut Vec<String>) {
    let name = |id: u32| g.values[id as usize].name.clone();
    lines.extend(g.inputs.iter().map(|&v| format!("{indent}input {}", name(v))));
    lines.extend(g.outputs.iter().map(|&v| format!("{indent}output {}", name(v))));
    let inner = format!("{indent}  ");
    for n in &g.nodes {
        let values = |vs: &[Option<u32>]| {
            vs.iter().map(|v| v.map(name).unwrap_or_default()).collect::<Vec<_>>()
        };
        let mut subgraphs: Vec<String> = Vec::new();
        let mut attrs: Vec<String> = Vec::new();
        for a in &n.attributes {
            if let AttrValue::Graph(sub) = &a.value {
                attrs.push(format!("{}=graph '{}'", a.name, sub.name));
                subgraphs.push(format!("{inner}graph {}", a.name));
                dump_graph(sub, weights, &inner, &mut subgraphs);
            } else {
                attrs.push(format!("{}={:?}", a.name, a.value));
            }
        }
        lines.push(format!(
            "{indent}node '{}' '{}' {} v{} {:?} -> {:?} {:?}",
            n.name,
            n.domain,
            n.op_type,
            n.version,
            values(&n.inputs),
            values(&n.outputs),
            attrs
        ));
        lines.extend(subgraphs);
    }
    for i in &g.initializers {
        let w = &weights[i.tensor as usize];
        lines.push(format!(
            "{indent}weight {} {:?} {:?} {:?}",
            name(i.value),
            w.dtype,
            w.dims,
            w.data
        ));
    }
}

/// Quantizes the float model of a case with its options and compares the result with the original tool's.
fn check_case(case: &str) {
    let float = read(case, FLOAT);
    let Loaded { model, weights, constants } = load(&float);
    let (quantized, q_weights) = quantize_dynamic(&model, &weights, &constants, &options_of(case))
        .unwrap_or_else(|e| panic!("{case}: {e}"));
    // The importer infers again after quantizing (`contracts/onnx-import.md`), which gives each node the attributes
    // its schema defaults, as the reference gets them when it is loaded.
    let quantized = infer_model(&quantized, &q_weights)
        .unwrap_or_else(|e| panic!("{case}: inference after quantizing: {e}"));
    let reference = read(case, QUANTIZED);
    let Loaded { model: expected, weights: e_weights, .. } = load(&reference);
    let got = dump(&quantized, &q_weights);
    let want = dump(&expected, &e_weights);
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        assert_eq!(g, w, "{case}: line {i}");
    }
    assert_eq!(got.len(), want.len(), "{case}: {got:#?}");
    // Every weight of the table is a weight of a graph: the float weights that went to 8 bits are gone.
    assert_eq!(
        q_weights.len(),
        weight_count(&quantized.graph),
        "{case}: weights left in the table"
    );
}

/// The weights of a graph and of its subgraphs.
fn weight_count(g: &Graph) -> usize {
    g.initializers.len()
        + g.nodes.iter().flat_map(|n| n.subgraphs()).map(weight_count).sum::<usize>()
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
        matmul_constant_b,
        gemm_in_subgraph,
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
        let Loaded { model, weights, constants } = load(&float);
        let options = options_of(case);
        let (a, wa) = quantize_dynamic(&model, &weights, &constants, &options).expect("quantized");
        let (b, wb) = quantize_dynamic(&model, &weights, &constants, &options).expect("quantized");
        assert_eq!(bytes_of(&a, &wa), bytes_of(&b, &wb), "{case}");
    }
}

#[test]
fn already_quantized_graph_is_left_as_it_is() {
    let float = read("already_quantized", FLOAT);
    let Loaded { model, weights, constants } = load(&float);
    let (quantized, q_weights) =
        quantize_dynamic(&model, &weights, &constants, &DynamicOptions::default())
            .expect("quantized");
    assert_eq!(dump(&quantized, &q_weights), dump(&model, &weights));
}

/// test_quant_issues.py, test_dynamic_quantize_per_channel_emits_axis_attribute: the DequantizeLinear that gives the
/// Identity its float weight back has axis -1 and a scale of one value per column.
#[test]
fn per_channel_dequantize_has_its_axis() {
    let float = read("weight_shared_by_identity", FLOAT);
    let Loaded { model, weights, constants } = load(&float);
    let options = DynamicOptions { per_channel: true, ..DynamicOptions::default() };
    let (q, q_weights) =
        quantize_dynamic(&model, &weights, &constants, &options).expect("quantized");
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
