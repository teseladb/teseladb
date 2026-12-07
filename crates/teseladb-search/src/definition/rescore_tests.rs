//! `oversampling` and `rescore` of a quantized vector field (026 FR-092, `contracts/embed-index.md`):
//! a whole number from 1 to 20 and a boolean, only on a field with `scalar` or `binary` vectors.

use teseladb_bson::{Document, Value};

use super::graph::{OVERSAMPLING, OVERSAMPLING_RANGE, RESCORE};
use super::{VectorDefinition, VectorField};

const PREFIX: &str = "userCommand.indexes[0].";

fn vector(quantization: Option<&str>) -> Document {
    let mut d = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    if let Some(q) = quantization {
        d.push("quantization", q);
    }
    d
}

fn auto(quantization: &str) -> Document {
    Document::new()
        .with("type", "autoEmbed")
        .with("path", "body")
        .with("model", "m")
        .with("modality", "text")
        .with("quantization", quantization)
}

fn def(field: Document) -> Document {
    Document::new().with("fields", Value::Array(vec![Value::Document(field)]))
}

fn error(d: &Document) -> String {
    VectorDefinition::read(d).expect_err("refused").message(PREFIX)
}

/// `oversampling` and `rescore` of the only field of `d`.
fn declared(d: &Document) -> (Option<i64>, Option<bool>) {
    let graph = match &VectorDefinition::read(d).expect("valid").fields[0] {
        VectorField::Vector { graph, .. } => *graph,
        VectorField::AutoEmbed(f) => f.graph,
        other => panic!("not a vector field: {other:?}"),
    };
    (graph.oversampling, graph.rescore)
}

#[test]
fn a_quantized_field_declares_oversampling_and_rescore_and_shows_them() {
    for q in ["binary", "scalar"] {
        let given = def(vector(Some(q)).with(OVERSAMPLING, 4).with(RESCORE, false));
        assert_eq!(declared(&given), (Some(4), Some(false)), "{q}");
        assert_eq!(VectorDefinition::read(&given).expect("valid").normalized(), given, "{q}");
    }
    // Without them the field shows neither, and the search takes the defaults of 011.
    let plain = def(vector(Some("binary")));
    assert_eq!(declared(&plain), (None, None));
    assert_eq!(VectorDefinition::read(&plain).expect("valid").normalized(), plain);
    // An automatic embedding field with quantized vectors takes them too.
    for q in ["binary", "scalar", "binaryNoRescore"] {
        let given = def(auto(q).with(OVERSAMPLING, 20).with(RESCORE, true));
        assert_eq!(declared(&given), (Some(20), Some(true)), "{q}");
        assert_eq!(VectorDefinition::read(&given).expect("valid").normalized(), given, "{q}");
    }
}

#[test]
fn oversampling_out_of_its_bounds_or_of_another_type_is_refused() {
    let at = format!("\"{PREFIX}fields[0].");
    assert_eq!(OVERSAMPLING_RANGE, 1..=20);
    for n in [0, 21, -3] {
        assert_eq!(
            error(&def(vector(Some("binary")).with(OVERSAMPLING, n))),
            format!("{at}{OVERSAMPLING}\" must be within bounds [1..20]"),
            "{n}"
        );
    }
    for n in [1, 20] {
        assert_eq!(
            declared(&def(vector(Some("binary")).with(OVERSAMPLING, n))).0,
            Some(i64::from(n))
        );
    }
    assert_eq!(
        error(&def(vector(Some("binary")).with(OVERSAMPLING, "x"))),
        format!("{at}{OVERSAMPLING}\" must be an integer")
    );
    assert_eq!(
        error(&def(vector(Some("binary")).with(RESCORE, 1))),
        format!("{at}{RESCORE}\" must be a boolean")
    );
}

/// `oversampling` and `rescore` are extensions (DV-126): their errors are `BadValue`, not the reference's shape errors.
#[test]
fn the_errors_of_oversampling_and_rescore_are_of_an_extension() {
    let extension = |d: &Document| {
        matches!(
            VectorDefinition::read(d).expect_err("refused"),
            super::DefinitionError::Extension { .. }
        )
    };
    assert!(extension(&def(vector(Some("binary")).with(OVERSAMPLING, 21))));
    assert!(extension(&def(vector(Some("binary")).with(OVERSAMPLING, "x"))));
    assert!(extension(&def(vector(Some("binary")).with(RESCORE, 1))));
    assert!(extension(&def(vector(None).with(OVERSAMPLING, 2))));
    assert!(extension(&def(auto("float").with(RESCORE, true))));
}

#[test]
fn a_field_without_quantized_vectors_refuses_them() {
    let at = format!("\"{PREFIX}fields[0].");
    let want = |o: &str| {
        format!("{at}{o}\" can only be set with \"quantization\" \"scalar\" or \"binary\"")
    };
    for field in [vector(None), vector(Some("none")), auto("float")] {
        assert_eq!(error(&def(field.clone().with(OVERSAMPLING, 2))), want(OVERSAMPLING));
        assert_eq!(error(&def(field.with(RESCORE, true))), want(RESCORE));
    }
    // The earlier `text` form keeps the reference's options.
    let text = Document::new().with("type", "text").with("path", "body").with(RESCORE, true);
    assert_eq!(
        error(&def(text)),
        format!("\"{PREFIX}fields[0]\" unrecognized field \"{RESCORE}\"")
    );
}
