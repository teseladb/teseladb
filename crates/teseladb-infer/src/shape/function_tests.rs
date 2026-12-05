// Origin: 0001ca8a6eb9d6f01a1885656939bee7f60d7484445f4dfe385c5d264bf8f61e
//! Tests of the function bodies of the operators the format defines as functions (026 T220): each body parses into a
//! function of its schema's inputs, outputs and attributes, and the body of an opset is chosen as the format's
//! `OpSchema::GetFunction` chooses it.

use teseladb_names::ONNX_DOMAIN_DEFAULT as STD;

use super::bodies::{function_body, has_function};
use crate::schema::{self, OpSchema};

fn op(name: &str, since: i64) -> &'static OpSchema {
    schema::registry::all()
        .map(|r| r.schema)
        .find(|s| s.domain == STD && s.name == name && s.since_version == since)
        .unwrap_or_else(|| panic!("{name} {since} in scope"))
}

/// The schemas marked as functions that have a body written in the text syntax.
const TEXT_BODIES: &[(&str, i64)] = &[
    ("Range", 11),
    ("GreaterOrEqual", 12),
    ("GreaterOrEqual", 16),
    ("LessOrEqual", 12),
    ("LessOrEqual", 16),
    ("Elu", 6),
    ("Elu", 22),
    ("HardSigmoid", 6),
    ("HardSigmoid", 22),
    ("LeakyRelu", 16),
    ("PRelu", 16),
    ("Relu", 14),
    ("Selu", 6),
    ("Selu", 22),
    ("Softplus", 1),
    ("Softplus", 22),
    ("Softsign", 1),
    ("Softsign", 22),
    ("ThresholdedRelu", 10),
    ("ThresholdedRelu", 22),
    ("MeanVarianceNormalization", 9),
    ("MeanVarianceNormalization", 13),
    ("Shrink", 9),
    ("DynamicQuantizeLinear", 11),
];

#[test]
fn every_text_body_parses_into_a_function_of_its_schema() {
    for &(name, since) in TEXT_BODIES {
        let s = op(name, since);
        assert!(s.function, "{name} {since} is marked as a function");
        assert!(has_function(s), "{name} {since}");
        let f = function_body(s, None).expect("a body");
        let inputs: Vec<&str> = s.inputs.iter().map(|i| i.name).collect();
        let outputs: Vec<&str> = s.outputs.iter().map(|o| o.name).collect();
        assert_eq!(f.inputs, inputs, "{name} {since}");
        assert_eq!(f.outputs, outputs, "{name} {since}");
        assert_eq!(f.opset_import.len(), 1);
        // Every value a node reads is an input of the function or an output of an earlier node.
        let mut known: Vec<String> = f.inputs.clone();
        for n in &f.nodes {
            for i in n.inputs.iter().filter(|i| !i.is_empty()) {
                assert!(known.contains(i), "{name} {since}: {i} read before it is written");
            }
            known.extend(n.outputs.iter().cloned());
        }
        for o in &f.outputs {
            assert!(known.contains(o), "{name} {since}: output {o} never written");
        }
    }
}

#[test]
fn the_body_of_an_opset_is_the_newest_not_newer_than_it() {
    let elu = op("Elu", 6);
    assert_eq!(function_body(elu, Some(17)), None, "Elu 6 has a body from opset 18 only");
    let f = function_body(elu, Some(18)).expect("a body at 18");
    assert_eq!(f.opset_import[0].version, 18);
    let mvn = op("MeanVarianceNormalization", 13);
    let at13 = function_body(mvn, Some(13)).expect("a body at 13");
    assert_eq!(at13.opset_import[0].version, 13);
    assert_eq!(at13.nodes[2].op_type, "ReduceMean");
    assert_eq!(at13.nodes[2].attributes[0].ref_attr_name.as_deref(), Some("axes"));
    let newest = function_body(mvn, None).expect("the newest body");
    assert_eq!(newest.opset_import[0].version, 18);
    assert_eq!(newest.nodes[3].inputs, ["X", "axes"]);
}

#[test]
fn a_body_older_than_the_opset_needs_the_same_schemas_at_both() {
    let range = op("Range", 11);
    assert!(function_body(range, Some(11)).is_some());
    // Sub, Cast and others changed at opset 13: the body of 11 is not valid there.
    assert_eq!(function_body(range, Some(13)), None);
    let less_or_equal = op("LessOrEqual", 12);
    assert!(function_body(less_or_equal, Some(12)).is_some());
    assert_eq!(function_body(less_or_equal, Some(13)), None, "Less and Equal changed at 13");
}

#[test]
fn the_function_lists_the_schema_attributes_and_keeps_their_references() {
    let selu = function_body(op("Selu", 22), None).expect("a body");
    assert_eq!(selu.attribute, ["alpha", "gamma"]);
    let refs: Vec<&str> = selu
        .nodes
        .iter()
        .flat_map(|n| &n.attributes)
        .filter_map(|a| a.ref_attr_name.as_deref())
        .collect();
    assert_eq!(refs, ["alpha", "gamma"]);
    let range = function_body(op("Range", 11), None).expect("a body");
    let body = range.nodes[8].attributes[0].g.as_ref().expect("the loop body");
    assert_eq!(body.inputs.len(), 3);
}
