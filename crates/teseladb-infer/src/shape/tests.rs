// Origin: d3cc399876928552ae0a2ed0daa34ff1ff9c9a2b5d4b879bdf9c5d9d0a7e4b33
// Origin: 8a66ed196756ef7ccfd968bc9ee820aac4daaf877b80b05ea605e725e7a2f9ea
// Origin: 9596b888098bf6fadd3eff2139355aa9e8b50cede7f3b93e283287958bed904f
//! Tests of type and shape inference (026 T218), translated from the format's inference tests of the pinned
//! version: every model those tests infer whose operators are in scope, with what the original infers for it with
//! data propagation on (`testdata/inference_cases.txt`, written from the tests by the compat repository's
//! `embed/reference/onnx/shape_cases.py`). Each case must infer the same element type and the same shape for every
//! value, an unknown size where the original names one with a fresh `unk__` name, and must fail where the original
//! fails, naming the same node with the same message. Below them, tests of the engine's own pieces.

use std::collections::BTreeMap;

use super::infer::{check, merge};
use super::symbolic::{broadcast, merge_shape};
use super::{InferenceError, TypeInfo, infer_model};
use crate::model::{Loaded, load};
use crate::onnx::{Limits, NoExternalFiles};
use crate::tensor::{DataType, Dim};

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

fn cases() -> Vec<Case> {
    let mut out = Vec::new();
    let mut case = Case::default();
    for line in CASES.lines().filter(|l| !l.starts_with('#')) {
        let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
        match key {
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
            "end" => out.push(std::mem::take(&mut case)),
            _ => panic!("unknown line in the cases: {line}"),
        }
    }
    out
}

/// The op type, node name and message of the original's error, without its prefixes.
fn original_error(text: &str) -> (Option<String>, Option<String>, String) {
    let Some(start) = text.find("(op_type:") else {
        return (None, None, strip_kind(text).to_string());
    };
    let rest = &text[start + "(op_type:".len()..];
    let close = rest.find("): ").unwrap_or(rest.len());
    let head = &rest[..close];
    let (op, node) = match head.split_once(", node name: ") {
        Some((op, node)) => (op.to_string(), Some(node.to_string())),
        None => (head.to_string(), None),
    };
    let message = rest.get(close + 3..).unwrap_or("");
    (Some(op), node, strip_kind(message).to_string())
}

/// A message without the `[ShapeInferenceError] ` or `[TypeInferenceError] ` the original puts before it.
fn strip_kind(text: &str) -> &str {
    let mut t = text.trim();
    while let Some(rest) = t.strip_prefix('[').and_then(|r| r.split_once("] ")).map(|(_, r)| r) {
        t = rest;
    }
    t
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
    let ours_message = strip_kind(&ours.message);
    let same_node = op.as_deref().is_none_or(|op| op == ours.op_type)
        && node.as_deref().is_none_or(|n| n == ours.node);
    if same_node && message == ours_message {
        None
    } else {
        Some(format!("fails with «{ours}» where the original fails with «{expected}»"))
    }
}

#[test]
fn inference_matches_the_original_on_the_translated_tests() {
    let cases = cases();
    assert!(!cases.is_empty());
    let mut failures = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        if cfg!(miri) && i % MIRI_STRIDE != 0 {
            continue;
        }
        if let Some(diff) = run(case) {
            failures.push(format!("{}: {diff}", case.name));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases differ:\n{}",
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
    assert_eq!(rank.0, "Inferred shape and existing shape differ in rank: (1) vs (2)");
    let size =
        check(&info(None, Some(vec![Dim::Value(3), Dim::Value(5)])), &declared).expect_err("size");
    assert_eq!(size.0, "Inferred shape and existing shape differ in dimension 1: (5) vs (4)");
    let elem = check(&info(Some(DataType::I64), None), &declared).expect_err("type");
    assert_eq!(elem.0, "Inferred elem type differs from existing elem type: (int64) vs (float)");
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
    let e = InferenceError { op_type: "Reshape".into(), node: "n1".into(), message: "m".into() };
    assert_eq!(e.to_string(), "(op_type:Reshape, node name: n1): m");
    let e = InferenceError { op_type: "Reshape".into(), node: String::new(), message: "m".into() };
    assert_eq!(e.to_string(), "(op_type:Reshape): m");
}
