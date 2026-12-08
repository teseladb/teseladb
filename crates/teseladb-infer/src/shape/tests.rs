// Origin: d3cc399876928552ae0a2ed0daa34ff1ff9c9a2b5d4b879bdf9c5d9d0a7e4b33
// Origin: 8a66ed196756ef7ccfd968bc9ee820aac4daaf877b80b05ea605e725e7a2f9ea
// Origin: 9596b888098bf6fadd3eff2139355aa9e8b50cede7f3b93e283287958bed904f
// Origin: bdda07a5933b13f427e01b9966558dd0454ea2834a8659a2e7eef2614e9ac3eb
// Origin: 29669ee77957e54e9dc535d947f4e79f450caf74d3acf06d31affd41d7fce852
// Origin: aea083e2a524ae9acd22247b27301a8514b4465ec5256bd1ced6097cb7cf7d98
//! Tests of type and shape inference (026 T218), translated from the format's inference tests of the pinned
//! version: every model those tests infer whose operators are in scope, with what the original infers for it with
//! data propagation on (`testdata/inference_cases.txt`, written from the tests by the compat repository's
//! `embed/reference/onnx/shape_cases.py`). Each case must infer the same element type and the same shape for every
//! value, an unknown size where the original names one with a fresh `unk__` name, and must fail where the original
//! fails, naming the same node with the same message. Below them, tests of the engine's own pieces.

use std::collections::BTreeMap;

use super::infer::{check, merge};
use super::symbolic::{broadcast, merge_shape};
use super::{FailureKind, InferenceError, TypeInfo, infer_model};
use crate::model::{AttrValue, Loaded, load};
use crate::onnx::{Limits, NoExternalFiles};
use crate::tensor::{DataType, Dim};

mod constants;
mod context;
mod contrib_quantized;
mod families;
mod formats;
mod generators;
mod nn_cases;
mod propagation;
mod standard_tensor;
mod tensor_bounds;

/// The cases, one block each (format in `shape_cases.py`).
const CASES: &str = include_str!("testdata/inference_cases.txt");
/// Under Miri, every this many cases run; the rest run natively.
const MIRI_STRIDE: usize = 25;

/// What the original infers for a model.
#[derive(Debug, Default)]
struct Case {
    name: String,
    model: Vec<u8>,
    error: Option<String>,
    values: BTreeMap<String, (DataType, Option<Vec<Dim>>)>,
}

fn hex(text: &str) -> Vec<u8> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("not a hex digit: {c}"),
    };
    text.as_bytes().as_chunks::<2>().0.iter().map(|[h, l]| digit(*h) << 4 | digit(*l)).collect()
}

fn dims(text: &str) -> Option<Vec<Dim>> {
    match text {
        "*" => None,
        "-" => Some(Vec::new()),
        _ => Some(
            text.split(',')
                .map(|d| match d {
                    "?" => Dim::Unknown,
                    _ => match d.strip_prefix('$') {
                        Some(name) => Dim::Param(name.to_string()),
                        None => Dim::Value(d.parse().expect("a size")),
                    },
                })
                .collect(),
        ),
    }
}

/// The cases of a file of the format of `shape_cases.py` that run (every case natively, every `stride`-th under
/// Miri, [`crate::miri_sample`]), and how many the file holds. A case that does not run is not decoded.
fn cases(text: &str, stride: usize) -> (Vec<Case>, usize) {
    let mut out = Vec::new();
    let mut case = Case::default();
    let mut index = 0;
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
        let runs = crate::miri_sample::runs(index, stride);
        match key {
            _ if !runs && key != "end" => {}
            "case" => case.name = rest.to_string(),
            "model" => case.model = hex(rest),
            "error" => case.error = Some(rest.to_string()),
            "value" => {
                let mut parts = rest.split(' ');
                let (name, code, shape) = (parts.next(), parts.next(), parts.next());
                let code: i32 = code.and_then(|c| c.parse().ok()).expect("an element type");
                let dtype = DataType::from_format_code(code).expect("a type of the executor");
                case.values.insert(
                    name.expect("a name").to_string(),
                    (dtype, dims(shape.expect("a shape"))),
                );
            }
            "end" => {
                if runs {
                    out.push(std::mem::take(&mut case));
                }
                index += 1;
            }
            _ => panic!("unknown line in the cases: {line}"),
        }
    }
    (out, index)
}

/// The op type, node name and message of the original's error: the message keeps the kind the original puts before
/// it (`[ShapeInferenceError] `, `[TypeInferenceError] `), and loses the `Inference error(s): ` around a node's.
fn original_error(text: &str) -> (Option<String>, Option<String>, String) {
    let Some(start) = text.find("(op_type:") else {
        return (None, None, text.trim().to_string());
    };
    let rest = &text[start + "(op_type:".len()..];
    let close = rest.find("): ").unwrap_or(rest.len());
    let head = &rest[..close];
    let (op, node) = match head.split_once(", node name: ") {
        Some((op, node)) => (op.to_string(), Some(node.to_string())),
        None => (head.to_string(), None),
    };
    let message = rest.get(close + 3..).unwrap_or("");
    (Some(op), node, message.trim().to_string())
}

/// Runs one case and returns what differs from the original, if anything.
fn run(case: &Case) -> Option<String> {
    let loaded: Loaded<'_> = match load(&case.model, &Limits::default(), &NoExternalFiles) {
        Ok(l) => l,
        Err(e) => return Some(format!("the reader refuses the model: {e}")),
    };
    let result = infer_model(&loaded.model, &loaded.weights);
    match (&case.error, result) {
        (Some(expected), Ok(_)) => {
            Some(format!("infers where the original fails with: {expected}"))
        }
        (Some(expected), Err(e)) => compare_error(expected, &e),
        (None, Err(e)) => Some(format!("fails where the original infers: {e}")),
        (None, Ok(model)) => {
            let graph = &model.graph;
            let mut diffs = Vec::new();
            for v in &graph.values {
                let is_input =
                    graph.inputs.iter().any(|&i| graph.value(i).is_some_and(|x| x.name == v.name));
                let is_weight = graph
                    .initializers
                    .iter()
                    .any(|i| graph.value(i.value).is_some_and(|x| x.name == v.name));
                if is_input || is_weight {
                    continue;
                }
                let ours =
                    v.ty.as_ref().map(|t| (t.dtype, t.shape.as_ref().map(|s| s.dims().to_vec())));
                let theirs = case.values.get(&v.name).cloned();
                if ours != theirs {
                    diffs.push(format!("{}: ours {ours:?}, original {theirs:?}", v.name));
                }
            }
            if diffs.is_empty() { None } else { Some(diffs.join("; ")) }
        }
    }
}

fn compare_error(expected: &str, ours: &InferenceError) -> Option<String> {
    let (op, node, message) = original_error(expected);
    let same_node = op.as_deref().is_none_or(|op| op == ours.op_type)
        && node.as_deref().is_none_or(|n| n == ours.node);
    if same_node && message == ours.reason() {
        None
    } else {
        Some(format!("fails with «{ours}» where the original fails with «{expected}»"))
    }
}

#[test]
fn inference_matches_the_original_on_the_translated_tests() {
    assert_cases(CASES, MIRI_STRIDE);
}

/// Runs the cases of a file, every `stride` of them under Miri, and fails with every difference.
pub(super) fn assert_cases(text: &str, stride: usize) {
    let (cases, total) = cases(text, stride);
    assert!(!cases.is_empty());
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|case| run(case).map(|diff| format!("{}: {diff}", case.name)))
        .collect();
    assert!(
        failures.is_empty(),
        "{} of {} cases differ ({total} in the file):\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

fn info(elem: Option<DataType>, shape: Option<Vec<Dim>>) -> TypeInfo {
    TypeInfo { elem, shape }
}

#[test]
fn a_declared_name_takes_an_inferred_size_and_keeps_against_an_unknown() {
    let mut existing =
        info(None, Some(vec![Dim::Param("N".into()), Dim::Unknown, Dim::Param("M".into())]));
    let inferred =
        info(Some(DataType::F32), Some(vec![Dim::Value(2), Dim::Param("K".into()), Dim::Unknown]));
    check(&inferred, &existing).expect("they agree");
    merge(&inferred, &mut existing);
    assert_eq!(
        existing,
        info(
            Some(DataType::F32),
            Some(vec![Dim::Value(2), Dim::Param("K".into()), Dim::Param("M".into())])
        )
    );
}

#[test]
fn a_shape_that_does_not_fit_the_declared_one_is_refused() {
    let declared = info(Some(DataType::F32), Some(vec![Dim::Value(3), Dim::Value(4)]));
    let rank = check(&info(None, Some(vec![Dim::Value(3)])), &declared).expect_err("rank");
    assert_eq!(
        rank.to_string(),
        "[ShapeInferenceError] Inferred shape and existing shape differ in rank: (1) vs (2)"
    );
    let size =
        check(&info(None, Some(vec![Dim::Value(3), Dim::Value(5)])), &declared).expect_err("size");
    assert_eq!(
        size.to_string(),
        "[ShapeInferenceError] Inferred shape and existing shape differ in dimension 1: (5) vs (4)"
    );
    let elem = check(&info(Some(DataType::I64), None), &declared).expect_err("type");
    assert_eq!(
        elem.to_string(),
        "[TypeInferenceError] Inferred elem type differs from existing elem type: (int64) vs (float)"
    );
}

#[test]
fn named_dimensions_broadcast_and_merge() {
    let n = Dim::Param("N".into());
    let a = [n.clone(), Dim::Value(1), Dim::Value(4)];
    let b = [Dim::Value(3), Dim::Value(4)];
    assert_eq!(
        broadcast(&[&a, &b]).expect("broadcast"),
        vec![n.clone(), Dim::Value(3), Dim::Value(4)]
    );
    let c = [Dim::Param("M".into()), Dim::Value(4)];
    assert_eq!(broadcast(&[&a[1..], &c]).expect("broadcast")[0], Dim::Param("M".into()));
    assert_eq!(
        broadcast(&[std::slice::from_ref(&n), &[Dim::Param("M".into())]]).expect("broadcast"),
        vec![Dim::Unknown]
    );
    assert!(broadcast(&[&[Dim::Value(2)], &[Dim::Value(3)]]).is_err());
    let mut target = vec![Dim::Unknown, Dim::Value(4)];
    merge_shape(&[n.clone(), Dim::Value(4)], &mut target).expect("merge");
    assert_eq!(target, vec![n, Dim::Value(4)]);
    assert!(merge_shape(&[Dim::Value(5), Dim::Value(4)], &mut target.clone()).is_ok());
    assert!(merge_shape(&[Dim::Value(5), Dim::Value(3)], &mut target).is_err());
}

#[test]
fn an_error_names_its_node() {
    let e = InferenceError {
        op_type: "Reshape".into(),
        node: "n1".into(),
        kind: Some(FailureKind::Shape),
        message: "m".into(),
    };
    assert_eq!(e.to_string(), "(op_type:Reshape, node name: n1): [ShapeInferenceError] m");
    let e = InferenceError {
        op_type: "Reshape".into(),
        node: String::new(),
        kind: Some(FailureKind::Type),
        message: "m".into(),
    };
    assert_eq!(e.to_string(), "(op_type:Reshape): [TypeInferenceError] m");
    let e = InferenceError {
        op_type: String::new(),
        node: String::new(),
        kind: None,
        message: "m".into(),
    };
    assert_eq!(e.to_string(), "m");
}

/// The element type and shape inferred for a value.
pub(super) type Inferred = (DataType, Option<Vec<Dim>>);

/// An input of the node of a [`OneNode`].
enum Slot {
    /// A graph input of a type and a shape (`None`: a type with no shape).
    Input(&'static str, DataType, Option<Vec<Dim>>),
    /// A weight.
    Weight(&'static str, DataType, Vec<usize>, Vec<u8>),
    /// An optional input the node leaves out.
    Missing,
    /// A graph input without a type.
    Untyped(&'static str),
}

/// A model of one node of the original's own domain (or the standard one), with its inputs in order (typed graph
/// inputs, weights or left out) and untyped outputs (an empty name leaves one out).
pub(super) struct OneNode {
    domain: &'static str,
    op: &'static str,
    inputs: Vec<Slot>,
    outputs: Vec<&'static str>,
    attributes: Vec<crate::model::Attribute>,
    version: i64,
    opset: i64,
    /// Tensors of the model's table that no input reads, after the weights of the inputs.
    table: Vec<crate::model::Weight<'static>>,
}

impl OneNode {
    pub(super) fn new(domain: &'static str, op: &'static str) -> OneNode {
        let version = if domain.is_empty() { 17 } else { 1 };
        OneNode {
            domain,
            op,
            inputs: Vec::new(),
            outputs: vec!["y"],
            attributes: Vec::new(),
            version,
            opset: 17,
            table: Vec::new(),
        }
    }

    /// A tensor of the model's table that no input reads (an attribute may name it by index).
    pub(super) fn table(mut self, dtype: DataType, dims: &[usize], data: Vec<u8>) -> OneNode {
        let name = format!("table{}", self.table.len());
        self.table.push(crate::model::Weight {
            name,
            dtype,
            dims: dims.to_vec(),
            data: data.into(),
        });
        self
    }

    /// The model's opset of the standard domain (17 by default).
    pub(super) fn opset(mut self, v: i64) -> OneNode {
        self.opset = v;
        self
    }

    pub(super) fn input(self, name: &'static str, dtype: DataType, dims: &[usize]) -> OneNode {
        self.input_dims(name, dtype, Some(dims.iter().map(|&d| Dim::Value(d)).collect()))
    }

    /// An input with dimensions of any kind, or no shape.
    pub(super) fn input_dims(
        mut self,
        name: &'static str,
        dtype: DataType,
        dims: Option<Vec<Dim>>,
    ) -> OneNode {
        self.inputs.push(Slot::Input(name, dtype, dims));
        self
    }

    /// An optional input left out.
    pub(super) fn missing(mut self) -> OneNode {
        self.inputs.push(Slot::Missing);
        self
    }

    /// An input of no type.
    pub(super) fn untyped(mut self, name: &'static str) -> OneNode {
        self.inputs.push(Slot::Untyped(name));
        self
    }

    pub(super) fn weight(
        mut self,
        name: &'static str,
        dtype: DataType,
        dims: &[usize],
        data: Vec<u8>,
    ) -> OneNode {
        self.inputs.push(Slot::Weight(name, dtype, dims.to_vec(), data));
        self
    }

    pub(super) fn int(mut self, name: &str, v: i64) -> OneNode {
        self.attributes.push(crate::model::Attribute {
            name: name.into(),
            value: crate::model::AttrValue::Int(v),
        });
        self
    }

    pub(super) fn ints(mut self, name: &str, v: &[i64]) -> OneNode {
        self.attributes.push(crate::model::Attribute {
            name: name.into(),
            value: crate::model::AttrValue::Ints(v.to_vec()),
        });
        self
    }

    /// An attribute of any value.
    pub(super) fn attribute(mut self, name: &str, value: crate::model::AttrValue) -> OneNode {
        self.attributes.push(crate::model::Attribute { name: name.into(), value });
        self
    }

    pub(super) fn attr_string(mut self, name: &str, v: &str) -> OneNode {
        self.attributes.push(crate::model::Attribute {
            name: name.into(),
            value: crate::model::AttrValue::String(v.as_bytes().to_vec()),
        });
        self
    }

    pub(super) fn version(mut self, v: i64) -> OneNode {
        self.version = v;
        self
    }

    pub(super) fn outputs(mut self, names: &[&'static str]) -> OneNode {
        self.outputs = names.to_vec();
        self
    }

    /// The inferred types of the outputs (`None` for one left out or untyped), or the failure.
    pub(super) fn infer(&self) -> Result<Vec<Option<Inferred>>, InferenceError> {
        use crate::model::{Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight};
        use crate::tensor::SymbolicShape;
        let index = |values: &Vec<Value>| u32::try_from(values.len()).expect("few values");
        let mut values = Vec::new();
        let mut graph_inputs = Vec::new();
        let mut initializers = Vec::new();
        let mut weights = Vec::new();
        let mut node_inputs = Vec::new();
        for slot in &self.inputs {
            match slot {
                Slot::Input(name, dtype, dims) => {
                    graph_inputs.push(index(&values));
                    node_inputs.push(Some(index(&values)));
                    let shape = dims.clone().map(|d| SymbolicShape::new(d).expect("a shape"));
                    values.push(Value {
                        name: (*name).into(),
                        ty: Some(ValueType { dtype: *dtype, shape }),
                    });
                }
                Slot::Weight(name, dtype, dims, data) => {
                    let tensor = u32::try_from(weights.len()).expect("few weights");
                    initializers.push(Initializer { value: index(&values), tensor });
                    node_inputs.push(Some(index(&values)));
                    values.push(Value { name: (*name).into(), ty: None });
                    weights.push(Weight {
                        name: (*name).into(),
                        dtype: *dtype,
                        dims: dims.clone(),
                        data: data.clone().into(),
                    });
                }
                Slot::Missing => node_inputs.push(None),
                Slot::Untyped(name) => {
                    graph_inputs.push(index(&values));
                    node_inputs.push(Some(index(&values)));
                    values.push(Value { name: (*name).into(), ty: None });
                }
            }
        }
        weights.extend(self.table.iter().cloned());
        let first_output = values.len();
        let mut node_outputs: Vec<Option<u32>> = Vec::new();
        for name in &self.outputs {
            if name.is_empty() {
                node_outputs.push(None);
            } else {
                node_outputs.push(Some(index(&values)));
                values.push(Value { name: (*name).into(), ty: None });
            }
        }
        let node = Node {
            name: String::new(),
            domain: self.domain.into(),
            op_type: self.op.into(),
            overload: String::new(),
            version: self.version,
            inputs: node_inputs,
            outputs: node_outputs.clone(),
            attributes: self.attributes.clone(),
        };
        let graph = Graph {
            name: "g".into(),
            values,
            inputs: graph_inputs,
            outputs: node_outputs.iter().flatten().copied().collect(),
            initializers,
            nodes: vec![node],
        };
        let opsets = vec![
            Opset { domain: String::new(), version: self.opset },
            Opset { domain: teseladb_names::ONNX_DOMAIN_CONTRIB.into(), version: 1 },
        ];
        let model = infer_model(&Model { opsets, graph, functions: Vec::new() }, &weights)?;
        debug_assert!(first_output <= model.graph.values.len());
        Ok(node_outputs
            .iter()
            .map(|o| {
                let v = &model.graph.values[usize::try_from((*o)?).expect("an index")];
                v.ty.as_ref().map(|t| (t.dtype, t.shape.as_ref().map(|s| s.dims().to_vec())))
            })
            .collect())
    }
}

pub(super) fn fixed(d: &[usize]) -> Option<Vec<Dim>> {
    Some(d.iter().map(|&v| Dim::Value(v)).collect())
}

#[test]
fn fused_matmul_of_the_original_domain_transposes_before_multiplying() {
    let out = OneNode::new(teseladb_names::ONNX_DOMAIN_CONTRIB, "FusedMatMul")
        .input("a", DataType::F32, &[2, 4, 3])
        .input("b", DataType::F32, &[4, 5])
        .int("transA", 1)
        .infer()
        .expect("infers");
    assert_eq!(out, vec![Some((DataType::F32, fixed(&[2, 3, 5])))]);
}

#[test]
fn expand_dims_inserts_one_at_a_negative_axis() {
    let out = OneNode::new(teseladb_names::ONNX_DOMAIN_CONTRIB, "ExpandDims")
        .input("x", DataType::F32, &[2, 3])
        .weight("axis", DataType::I32, &[], (-1_i32).to_le_bytes().to_vec())
        .infer()
        .expect("infers");
    assert_eq!(out, vec![Some((DataType::F32, fixed(&[2, 3, 1])))]);
    let wrong = OneNode::new(teseladb_names::ONNX_DOMAIN_CONTRIB, "ExpandDims")
        .input("x", DataType::F32, &[2, 3])
        .weight("axis", DataType::I64, &[], 0_i64.to_le_bytes().to_vec())
        .infer()
        .expect_err("refused");
    assert_eq!(wrong.message, "Input axis must be a single int32 scalar initializer");
}

#[test]
fn layer_normalization_types_its_statistics_in_both_versions() {
    let build = |v: i64| {
        OneNode::new(teseladb_names::ONNX_DOMAIN_DEFAULT, "LayerNormalization")
            .version(v)
            .input("x", DataType::F32, &[2, 3, 4])
            .input("scale", DataType::F32, &[4])
            .outputs(&["y", "mean", "inv"])
            .infer()
            .expect("infers")
    };
    // From opset 17 the format's own version takes the input's shape; before, the original's takes only the type of
    // the scale for the output.
    let standard = build(17);
    assert_eq!(standard[0], Some((DataType::F32, fixed(&[2, 3, 4]))));
    assert_eq!(standard[1], Some((DataType::F32, fixed(&[2, 3, 1]))));
    let own = build(13);
    assert_eq!(own[0], Some((DataType::F32, None)));
    assert_eq!(own[2], Some((DataType::F32, fixed(&[2, 3, 1]))));
}

#[test]
fn inverse_refuses_a_matrix_that_is_not_square() {
    let e = OneNode::new(teseladb_names::ONNX_DOMAIN_CONTRIB, "Inverse")
        .input("x", DataType::F32, &[2, 3])
        .infer()
        .expect_err("refused");
    assert_eq!(e.op_type, "Inverse");
    assert_eq!(
        e.message,
        "The inner-most 2 dimensions must have the same size (mat_w:3 != mat_h:2)."
    );
}

#[test]
fn a_channels_last_quantized_convolution_keeps_its_layout() {
    let build = |channels_last: i64| {
        OneNode::new(teseladb_names::ONNX_DOMAIN_CONTRIB, "QLinearConv")
            .input("x", DataType::U8, &[1, 5, 5, 3])
            .input("x_scale", DataType::F32, &[])
            .input("x_zero_point", DataType::U8, &[])
            .input("w", DataType::U8, &[4, 3, 3, 3])
            .input("w_scale", DataType::F32, &[])
            .input("w_zero_point", DataType::U8, &[])
            .input("y_scale", DataType::F32, &[])
            .input("y_zero_point", DataType::U8, &[])
            .int("channels_last", channels_last)
            .infer()
    };
    assert_eq!(build(1).expect("infers"), vec![Some((DataType::U8, fixed(&[1, 3, 3, 4])))]);
    // Read as NCHW, the same input has 5 channels against a kernel of 3 and spatial sizes 5 x 3.
    assert_eq!(build(0).expect("infers"), vec![Some((DataType::U8, fixed(&[1, 4, 3, 1])))]);
}

#[test]
fn a_quantized_global_average_pool_reduces_the_spatial_axes_of_its_layout() {
    let out = OneNode::new(teseladb_names::ONNX_DOMAIN_CONTRIB, "QLinearGlobalAveragePool")
        .input("x", DataType::U8, &[2, 7, 7, 3])
        .input("x_scale", DataType::F32, &[])
        .input("x_zero_point", DataType::U8, &[])
        .input("y_scale", DataType::F32, &[])
        .input("y_zero_point", DataType::U8, &[])
        .int("channels_last", 1)
        .infer()
        .expect("infers");
    assert_eq!(out, vec![Some((DataType::U8, fixed(&[2, 1, 1, 3])))]);
}

/// The original's own tests of the inference of `Trilu` (`trilu_shape_inference_test.cc`): in its domain at version 1
/// and in the standard one at 14, the output keeps the input's type and shape, a dimension of zero included.
#[test]
fn trilu_keeps_the_type_and_shape_of_its_input_in_both_domains() {
    let cases: [(&[usize], DataType, i64); 6] = [
        (&[4, 7], DataType::F32, 1),
        (&[4, 7, 0], DataType::I32, 1),
        (&[2, 3, 7, 11], DataType::I64, 1),
        (&[4, 7], DataType::F32, 0),
        (&[2, 3, 7, 11], DataType::I32, 0),
        (&[4, 7, 0], DataType::I64, 0),
    ];
    for (shape, dtype, upper) in cases {
        for (domain, version) in
            [(teseladb_names::ONNX_DOMAIN_CONTRIB, 1), (teseladb_names::ONNX_DOMAIN_DEFAULT, 14)]
        {
            let out = OneNode::new(domain, "Trilu")
                .version(version)
                .input("X", dtype, shape)
                .int("upper", upper)
                .infer()
                .expect("infers");
            assert_eq!(out, vec![Some((dtype, fixed(shape)))], "{domain} {shape:?}");
        }
    }
}

/// `ShapeInferenceTest.BasicTest` of the original's framework tests: `Cast` keeps the shape and takes the type of
/// its attribute.
#[test]
fn cast_keeps_the_shape_of_its_input() {
    let out = OneNode::new(teseladb_names::ONNX_DOMAIN_DEFAULT, "Cast")
        .input("X1", DataType::F32, &[1, 50, 100])
        .int("to", 6)
        .infer()
        .expect("infers");
    assert_eq!(out, vec![Some((DataType::I32, fixed(&[1, 50, 100])))]);
}

/// A test model of the original's data propagation tests (`testdata/propagation`).
macro_rules! propagation_model {
    ($name:literal) => {
        include_bytes!(concat!("testdata/propagation/test_shape_data_propagation_", $name, ".onnx"))
    };
}

/// The inferred graph outputs of a model, after its named input dimensions take the given sizes, as the original's
/// session option `AddFreeDimensionOverrideByName` makes them.
fn propagated_outputs(bytes: &[u8], overrides: &[(&str, usize)]) -> Vec<Option<Vec<Dim>>> {
    outputs_inferred_by(bytes, overrides, infer_model)
}

/// [`propagated_outputs`] with the inference `infer`.
fn outputs_inferred_by(
    bytes: &[u8],
    overrides: &[(&str, usize)],
    infer: fn(
        &crate::model::Model,
        &[crate::model::Weight<'_>],
    ) -> Result<crate::model::Model, InferenceError>,
) -> Vec<Option<Vec<Dim>>> {
    let mut loaded = load(bytes, &Limits::default(), &NoExternalFiles).expect("the model loads");
    let graph = &mut loaded.model.graph;
    for &input in &graph.inputs.clone() {
        let Some(ty) = graph.values[usize::try_from(input).expect("an index")].ty.as_mut() else {
            continue;
        };
        if let Some(shape) = &ty.shape {
            let dims = shape
                .dims()
                .iter()
                .map(|d| match d {
                    Dim::Param(p) => overrides
                        .iter()
                        .find(|(name, _)| name == p)
                        .map_or_else(|| d.clone(), |&(_, v)| Dim::Value(v)),
                    _ => d.clone(),
                })
                .collect();
            ty.shape = Some(crate::tensor::SymbolicShape::new(dims).expect("a shape"));
        }
    }
    let model = infer(&loaded.model, &loaded.weights).expect("infers");
    model
        .graph
        .outputs
        .iter()
        .map(|&o| {
            let value = &model.graph.values[usize::try_from(o).expect("an index")];
            value.ty.as_ref().and_then(|t| t.shape.as_ref().map(|s| s.dims().to_vec()))
        })
        .collect()
}

/// `ShapeInferenceV2Test.PartialDataPropagationTest` of the original's framework tests: the shapes computed from
/// `Shape`, `Gather`, `Mul`, `Unsqueeze`, `Concat` and `Squeeze` reach `Reshape`, once the free dimensions are fixed;
/// a model whose nodes are not in order, and one that unsqueezes a shape of 16 dimensions, load.
#[test]
fn partial_data_propagation_reaches_reshape() {
    let free = [("batch", 1), ("width", 64), ("height", 64)];
    let cases: [(&[u8], &[usize]); 3] = [
        (propagation_model!("with_shape_related_nodes"), &[1, 3, 64, 64]),
        (propagation_model!("with_shape_related_nodes_v2"), &[1, 3, 4096]),
        (propagation_model!("with_shape_related_nodes_v3"), &[1, 3, 4096]),
    ];
    for (i, (bytes, expected)) in cases.into_iter().enumerate() {
        assert_eq!(propagated_outputs(bytes, &free), vec![fixed(expected)], "model {i}");
    }
    propagated_outputs(propagation_model!("with_shape_related_nodes_v4"), &[]);
    // The original's last model has an input of 16 dimensions, over the executor's limit of 8
    // (`contracts/graph-runtime.md`, «Límites»): the reader refuses it before inference.
    let refused =
        load(propagation_model!("unsqueeze_inmemory_int64"), &Limits::default(), &NoExternalFiles);
    assert!(
        matches!(
            refused,
            Err(crate::model::GraphError::Onnx(crate::onnx::OnnxError::RankTooLarge { .. }))
        ),
        "{refused:?}"
    );
}

/// The format's inference of a file with its symbol table and without data propagation (`infer_shapes_path`, as the
/// original's quantization tool runs it): the shape `Shape` and `Concat` compute does not reach `Reshape`, and each
/// size the inference leaves unknown takes a fresh name `unk__N` that no declared size of the graph has.
#[test]
fn inference_with_symbols_names_each_unknown_size_and_propagates_no_data() {
    let free = [("batch", 1), ("width", 64), ("height", 64)];
    let bytes = propagation_model!("with_shape_related_nodes");
    let outputs = outputs_inferred_by(bytes, &free, super::infer_model_with_symbols);
    let dims = outputs[0].clone().expect("a shape");
    assert_eq!(dims.len(), 4, "{dims:?}");
    let mut names: Vec<&str> = dims
        .iter()
        .map(|d| match d {
            Dim::Param(p) if p.starts_with("unk__") => p.as_str(),
            other => panic!("a size {other:?} that is not a fresh name"),
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 4, "four different names: {dims:?}");
    // The same file inferred with data propagation gives the fixed sizes.
    assert_eq!(propagated_outputs(bytes, &free), vec![fixed(&[1, 3, 64, 64])]);
}

/// A fresh name skips the names the graph's declared sizes already use, as the format's `SymbolTableImpl` does.
#[test]
fn a_fresh_name_skips_a_declared_one() {
    let mut table = super::infer::SymbolTable::default();
    table.add_existing("unk__0");
    table.add_existing("unk__2");
    let names: Vec<String> = (0..3).map(|_| table.create_new()).collect();
    assert_eq!(names, ["unk__1", "unk__3", "unk__4"]);
}

/// `GatherToTopKRankPreservationTest`, `GatherMulToTopKRankPreservationTest`, `ShapeMulMultiElementNoScalarCollapseTest`
/// and `GatherSqueezeRangeRankPreservationTest` of the original's data propagation tests: a size taken from a shape
/// reaches `TopK`, `ConstantOfShape` and `Range` with its rank.
#[test]
fn propagated_sizes_keep_their_rank() {
    let topk = vec![fixed(&[2000]), fixed(&[2000])];
    assert_eq!(propagated_outputs(propagation_model!("gather_topk"), &[]), topk);
    assert_eq!(propagated_outputs(propagation_model!("gather_mul_topk"), &[]), topk);
    assert_eq!(
        propagated_outputs(propagation_model!("shape_mul_constantofshape"), &[]),
        vec![fixed(&[9, 16])]
    );
    assert_eq!(
        propagated_outputs(propagation_model!("gather_squeeze_range"), &[]),
        vec![fixed(&[2000])]
    );
}

/// `GatherUnsqueezeDeclineTest` of the original's data propagation tests: a `Squeeze` of a value of rank 2, or of one
/// a `Unsqueeze` raised to rank 2, gives no size to `Range`, whose length stays unknown.
#[test]
fn a_size_of_rank_two_does_not_reach_range() {
    let outputs = propagated_outputs(propagation_model!("decline_combined"), &[]);
    assert_eq!(outputs.len(), 2);
    for shape in outputs {
        let shape = shape.expect("a shape of rank 1");
        assert_eq!(shape.len(), 1);
        assert!(!matches!(shape[0], Dim::Value(_)), "{shape:?}");
    }
}

/// `SinglePropagatedShapeValueGuardTest` and `SetSinglePropagatedShapeValueKeepsSingleChannelTest` of the original's
/// data propagation tests, on the executor's data of shapes: a scalar or a list of one size gives that size as data,
/// with its own rank; a list of several sizes keeps them all; a named size gives no data.
#[test]
fn propagated_data_keeps_its_rank_and_its_elements() {
    use super::data_propagation::{ShapeData, ShapeValue};
    let scalar = ShapeData::scalar(ShapeValue::Value(5)).to_const().expect("data");
    assert_eq!((scalar.dims.clone(), scalar.ints()), (vec![], Some(vec![5])));
    let single = ShapeData::list(vec![ShapeValue::Value(7)]).to_const().expect("data");
    assert_eq!((single.dims.clone(), single.ints()), (vec![1], Some(vec![7])));
    let multi = ShapeData::list(vec![ShapeValue::Value(3), ShapeValue::Value(4)]).to_const();
    let multi = multi.expect("data");
    assert_eq!((multi.dims.clone(), multi.ints()), (vec![2], Some(vec![3, 4])));
    let named = ShapeData::list(vec![ShapeValue::of(&Dim::Param("N".into()))]);
    assert_eq!(named.to_const(), None);
}

/// A named size times 1 keeps its name and times another number is unknown; a shape of another rank does not merge;
/// a fixed size unifies with its own value only, and an unknown one takes the value.
#[test]
fn symbolic_products_merges_and_unifications_of_sizes() {
    use super::symbolic::{mul_int, unify_value};
    let n = Dim::Param("N".into());
    assert_eq!(mul_int(&n, 1), n);
    assert_eq!(mul_int(&n, 2), Dim::Unknown);
    assert_eq!(mul_int(&Dim::Value(3), 2), Dim::Value(6));
    let e = merge_shape(&[Dim::Value(1)], &mut [Dim::Value(1), Dim::Value(2)]).expect_err("ranks");
    assert!(e.message.contains("inferred=1 declared=2"), "{}", e.message);
    let mut fixed = Dim::Value(4);
    assert!(unify_value(&mut fixed, 4).is_ok());
    let e = unify_value(&mut fixed, 5).expect_err("another size");
    assert!(e.message.contains("between 4 and 5"), "{}", e.message);
    let mut unknown = Dim::Unknown;
    assert!(unify_value(&mut unknown, 7).is_ok());
    assert_eq!(unknown, Dim::Value(7));
}

/// The value of an attribute of a node.
fn attribute_value<'n>(node: &'n crate::model::Node, name: &str) -> Option<&'n AttrValue> {
    node.attribute(name).map(|a| &a.value)
}

/// A loaded node gets the attributes it leaves out that its schema gives a default, as the original's graph writes
/// them when it resolves: a DequantizeLinear of a test graph without `axis` reads the schema's 1.
#[test]
fn a_loaded_node_reads_the_schema_default_of_an_attribute_it_leaves_out() {
    let bytes = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/optimize/transpose/testdata/transpose_optimizer_shared_initializers.onnx"
    ));
    let loaded = load(bytes, &Limits::default(), &NoExternalFiles).expect("the model loads");
    let dq = loaded.model.graph.nodes.iter().find(|n| n.name == "DQ1").expect("a node DQ1");
    assert!(dq.attribute("axis").is_none(), "the file leaves the axis out");
    let model = infer_model(&loaded.model, &loaded.weights).expect("the model resolves");
    let dq = model.graph.nodes.iter().find(|n| n.name == "DQ1").expect("a node DQ1");
    assert_eq!(attribute_value(dq, "axis"), Some(&AttrValue::Int(1)));
}

/// No schema declares a list of graphs, so inference never enters one: its graphs keep the types the file gives them
/// (the model checker refuses such an attribute when the model is loaded).
#[test]
fn the_graphs_of_a_list_of_graphs_keep_their_types() {
    use crate::model::{Model, Opset};
    use crate::optimize::tests::{Builder, ty};
    let mut body = Builder::named("inner");
    body.input("p", ty(DataType::F32, &[1]));
    body.node("relu", "Relu", &["p"], &["q"]);
    body.output("q");
    let mut b = Builder::named("g");
    b.input("x", ty(DataType::F32, &[1]));
    let relu = b.node("outer", "Relu", &["x"], &["y"]);
    b.attribute(relu, "graphs", AttrValue::Graphs(vec![body.graph.clone()]));
    b.output("y");
    let opsets = vec![Opset { domain: String::new(), version: 17 }];
    let model = Model { opsets, graph: b.graph, functions: Vec::new() };
    let model = infer_model(&model, &b.weights).expect("the model resolves");
    let AttrValue::Graphs(graphs) = &model.graph.nodes[0].attributes[0].value else {
        panic!("a list of graphs")
    };
    assert_eq!(graphs[0].values, body.graph.values);
    assert_eq!(graphs[0].value(1).expect("q").ty, None);
}

/// Every node of a resolved model, those of subgraphs included, gets the defaults of its schema for the attributes it
/// leaves out; an attribute it gives keeps its value, and one whose schema has no default stays out.
#[test]
fn a_resolved_model_has_the_schema_defaults_of_every_node() {
    use crate::model::{Model, Opset};
    use crate::optimize::tests::{Builder, ty};
    let mut body = Builder::named("then");
    body.node("leaky", "LeakyRelu", &["p"], &["body_out"]);
    body.output("body_out");
    let mut b = Builder::named("g");
    b.input("x", ty(DataType::F32, &[1, 1, 4, 4]));
    b.input("cond", ty(DataType::Bool, &[]));
    let pool = b.node("pool", "AveragePool", &["x"], &["a"]);
    b.attribute(pool, "kernel_shape", AttrValue::Ints(vec![2, 2]));
    b.attribute(pool, "ceil_mode", AttrValue::Int(1));
    let pads: Vec<u8> = [0i64, 0, 1, 1, 0, 0, 1, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
    b.weight("pads", DataType::I64, &[8], pads);
    b.node_in("", 17, "pad", "Pad", &["a", "pads"], &["p"]);
    let branch = b.node("if", "If", &["cond"], &["y"]);
    b.attribute(branch, "then_branch", AttrValue::Graph(body.graph.clone()));
    b.attribute(branch, "else_branch", AttrValue::Graph(body.graph));
    b.output("y");
    let opsets = vec![Opset { domain: String::new(), version: 17 }];
    let model = Model { opsets, graph: b.graph, functions: Vec::new() };
    let model = infer_model(&model, &b.weights).expect("the model resolves");
    let node = |name: &str| model.graph.nodes.iter().find(|n| n.name == name).expect("a node");
    let pool = node("pool");
    assert_eq!(attribute_value(pool, "count_include_pad"), Some(&AttrValue::Int(0)));
    assert_eq!(attribute_value(pool, "auto_pad"), Some(&AttrValue::String(b"NOTSET".to_vec())));
    assert_eq!(attribute_value(pool, "ceil_mode"), Some(&AttrValue::Int(1)));
    assert_eq!(attribute_value(pool, "kernel_shape"), Some(&AttrValue::Ints(vec![2, 2])));
    assert_eq!(attribute_value(pool, "pads"), None, "pads has no default");
    let pad = node("pad");
    assert_eq!(attribute_value(pad, "mode"), Some(&AttrValue::String(b"constant".to_vec())));
    for branch in ["then_branch", "else_branch"] {
        let Some(AttrValue::Graph(g)) = attribute_value(node("if"), branch) else {
            panic!("a branch {branch}")
        };
        assert_eq!(attribute_value(&g.nodes[0], "alpha"), Some(&AttrValue::Float(0.01)));
    }
}
