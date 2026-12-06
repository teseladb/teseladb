//! The learned sparse vector of a `search` index (026 FR-095, `contracts/embed-index.md`, «Vector disperso»): an
//! `autoEmbedSparse` field names a sparse model of the catalog and the field whose text it expands.

use teseladb_names::{MODEL_ENCODER_EN_1, MODEL_SPARSE_EN_1};

use super::*;

/// The vocabulary of the sparse model in these tests.
const SPARSE_VOCABULARY: i64 = 30_522;

/// The catalog of the other tests with a ready sparse model.
fn with_sparse() -> Vec<CatalogModel> {
    let mut models = catalog(false);
    models.push(catalog_model(
        MODEL_SPARSE_EN_1,
        ModelLevel::Encoder,
        ModelKind::Sparse,
        ModelState::Ready,
        SPARSE_VOCABULARY,
        &[],
    ));
    models
}

fn sparse_field(model: &str) -> Document {
    ty(TYPE_AUTO_EMBED_SPARSE).with("model", model).with("sourceField", "body")
}

#[test]
fn an_auto_embed_sparse_field_names_its_sparse_model_and_its_source_field() {
    let models = with_sparse();
    let ctx = context(&models, &[]);
    let def = mappings(
        Document::new().with("body", ty("string")).with("terms", sparse_field(MODEL_SPARSE_EN_1)),
    );
    let got = Definition::parse_with(&def, &ctx).expect("valid").normalized();
    let want =
        ty(TYPE_AUTO_EMBED_SPARSE).with("sourceField", "body").with("model", MODEL_SPARSE_EN_1);
    assert_eq!(
        got,
        normalized_fields(Document::new().with("body", string_defaults()).with("terms", want))
    );
    // The model goes in the index's list of models, with the dense ones.
    let parsed = Definition::parse_with(&def, &ctx).expect("valid");
    let ix = crate::indexer::Indexer::new(parsed);
    assert_eq!(ix.embed_models(), vec![MODEL_SPARSE_EN_1]);
}

#[test]
fn an_auto_embed_sparse_field_asks_for_its_model_and_its_source_field() {
    let models = with_sparse();
    let ctx = context(&models, &[]);
    let field = |d: Document| one("terms", d);
    assert_eq!(
        search_error(&field(ty(TYPE_AUTO_EMBED_SPARSE).with("sourceField", "body")), &ctx),
        "\"mappings.fields.terms.model\" is required"
    );
    assert_eq!(
        search_error(&field(ty(TYPE_AUTO_EMBED_SPARSE).with("model", MODEL_SPARSE_EN_1)), &ctx),
        "\"mappings.fields.terms.sourceField\" is required"
    );
    // A sparse vector has no dimensions, similarity, quantization or modality to choose.
    for option in ["numDimensions", "similarity", "quantization", "modality", "chunking"] {
        let d = field(sparse_field(MODEL_SPARSE_EN_1).with(option, 1));
        assert_eq!(
            search_error(&d, &ctx),
            format!("\"mappings.fields.terms\" unrecognized field \"{option}\"")
        );
    }
}

#[test]
fn an_auto_embed_sparse_field_takes_only_a_ready_sparse_model_of_the_catalog() {
    let models = with_sparse();
    let ctx = context(&models, &[]);
    let field = |model: &str| one("terms", sparse_field(model));
    assert_eq!(
        search_error(&field(MODEL_ENCODER_EN_1), &ctx),
        format!("embedding model kind mismatch: {MODEL_ENCODER_EN_1} is embedding")
    );
    assert_eq!(
        search_error(&field("teseladb/missing-1"), &ctx),
        "embedding model not found: teseladb/missing-1"
    );
    // The other way round: a dense field does not take the sparse model.
    assert_eq!(
        search_error(&one("body", search_auto(MODEL_SPARSE_EN_1)), &ctx),
        format!("embedding model kind mismatch: {MODEL_SPARSE_EN_1} is sparse")
    );
    let threadless = EmbedContext { inference_threads: false, ..ctx };
    assert_eq!(
        search_error(&field(MODEL_SPARSE_EN_1), &threadless),
        "no inference threads configured"
    );
    let mut registering = with_sparse();
    if let Some(m) = registering.iter_mut().find(|m| m.name == MODEL_SPARSE_EN_1) {
        m.state = ModelState::Registering;
    }
    assert_eq!(
        search_error(&field(MODEL_SPARSE_EN_1), &context(&registering, &[])),
        format!("embedding model not ready: {MODEL_SPARSE_EN_1} is REGISTERING")
    );
    // An encrypted source field is not expanded.
    let encrypted = vec!["body".to_owned()];
    assert_eq!(
        search_error(&field(MODEL_SPARSE_EN_1), &context(&models, &encrypted)),
        "cannot embed an encrypted field: body"
    );
}
