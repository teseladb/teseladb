//! `candidateDimensions` of an `autoEmbed` field whose model has Matryoshka dimensions (026 FR-093):
//! the graph takes its candidates with the first dimensions and the second pass scores them with
//! all of `numDimensions`.

use teseladb_bson::{Document, Value};

use super::graph::CANDIDATE_DIMENSIONS;
use super::{
    CatalogModel, DefinitionError, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState,
    TYPE_AUTO_EMBED, VectorDefinition, VectorField,
};

const NESTED: &str = "teseladb/test-nested-dims";
const PLAIN: &str = "teseladb/test-plain-dims";

fn model(name: &str, matryoshka: &[i64]) -> CatalogModel {
    CatalogModel {
        name: name.to_owned(),
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: 256,
        matryoshka_dimensions: matryoshka.to_vec(),
        max_tokens: None,
        normalized: false,
    }
}

fn auto(name: &str, edit: impl FnOnce(Document) -> Document) -> Document {
    let d = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("path", "body")
        .with("model", name)
        .with("modality", MODALITY_TEXT);
    let fields = Value::Array(vec![Value::Document(edit(d))]);
    Document::new().with("fields", fields)
}

fn parse(d: &Document) -> Result<VectorDefinition, DefinitionError> {
    let models = [model(NESTED, &[64, 128]), model(PLAIN, &[])];
    let ctx = EmbedContext { models: &models, ..EmbedContext::NONE };
    VectorDefinition::parse_with(d, &ctx)
}

fn candidate_dimensions(def: &VectorDefinition) -> Option<i64> {
    match &def.fields[0] {
        VectorField::AutoEmbed(f) => f.graph.candidate_dimensions,
        other => panic!("not an autoEmbed field: {other:?}"),
    }
}

#[test]
fn num_dimensions_takes_each_matryoshka_dimension_of_the_model() {
    for n in [64, 128, 256] {
        let def = parse(&auto(NESTED, |d| d.with("numDimensions", n))).expect("valid");
        let VectorField::AutoEmbed(f) = &def.fields[0] else { panic!("autoEmbed") };
        assert_eq!(f.dimensions, Some(i64::from(n)));
    }
}

#[test]
fn candidate_dimensions_is_a_shorter_matryoshka_dimension_and_is_shown() {
    for (dims, short) in [(256, 64), (256, 128), (128, 64)] {
        let given =
            auto(NESTED, |d| d.with("numDimensions", dims).with(CANDIDATE_DIMENSIONS, short));
        let def = parse(&given).expect("valid");
        assert_eq!(candidate_dimensions(&def), Some(i64::from(short)), "{dims} {short}");
        let shown = def.normalized();
        let Some(Value::Array(fields)) = shown.get("fields") else { panic!("fields") };
        let Some(Value::Document(f)) = fields.first() else { panic!("a field") };
        assert_eq!(f.get(CANDIDATE_DIMENSIONS), Some(&Value::Int32(short)));
    }
    assert_eq!(candidate_dimensions(&parse(&auto(NESTED, |d| d)).expect("valid")), None);
}

#[test]
fn candidate_dimensions_the_model_lacks_or_not_below_num_dimensions_are_refused() {
    let refused = |name: &str, dims: i32, short: i32| {
        let given = auto(name, |d| d.with("numDimensions", dims).with(CANDIDATE_DIMENSIONS, short));
        parse(&given).expect_err("refused")
    };
    let message = |name: &str, short: i32, dims: i32, takes: &str| {
        DefinitionError::Invalid(format!(
            "{CANDIDATE_DIMENSIONS} {short} is not a Matryoshka dimension of embedding model {name} below numDimensions {dims}; it takes [{takes}]"
        ))
    };
    assert_eq!(refused(NESTED, 256, 100), message(NESTED, 100, 256, "64, 128"));
    assert_eq!(refused(NESTED, 128, 128), message(NESTED, 128, 128, "64"));
    assert_eq!(refused(NESTED, 64, 64), message(NESTED, 64, 64, ""));
    assert_eq!(refused(PLAIN, 256, 64), message(PLAIN, 64, 256, ""));
    // A `vector` field and the earlier `text` form do not take it.
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean")
        .with(CANDIDATE_DIMENSIONS, 2);
    let def = Document::new().with("fields", Value::Array(vec![Value::Document(vector)]));
    assert_eq!(
        VectorDefinition::read(&def).expect_err("refused").message(""),
        format!("\"fields[0]\" unrecognized field \"{CANDIDATE_DIMENSIONS}\"")
    );
    let shape = auto(NESTED, |d| d.with(CANDIDATE_DIMENSIONS, "x"));
    assert_eq!(
        VectorDefinition::read(&shape).expect_err("refused").message(""),
        format!("\"fields[0].{CANDIDATE_DIMENSIONS}\" must be an integer")
    );
}
