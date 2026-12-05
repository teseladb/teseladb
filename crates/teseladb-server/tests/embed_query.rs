//! The embedding of a query text on the coordinator (026 FR-039, T102): the model the index pins for the field, the
//! error of each level that cannot embed on this node yet, and the cache of embedded queries of each core (FR-040,
//! T103).

use std::collections::BTreeMap;

use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
};
use teseladb_meta::indexes::SearchModelPin;
use teseladb_search::definition::{AutoEmbedField, AutoEmbedForm};
use teseladb_search::query::vector_search::QueryText;
use teseladb_server::embed_query;
use teseladb_wire::commands::QueryToEmbed;
use teseladb_wire::error::{
    EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY,
    EMBEDDING_PROVIDER_UNAVAILABLE,
};

const STATIC: &str = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
const ENCODER: &str = teseladb_names::MODEL_ENCODER_EN_1;
const PROVIDER_MODEL: &str = teseladb_names::PROVIDER_MODEL_GEN4;
const TENANT: u32 = 7;
const DIMS: u32 = 4;

fn entry(name: &str, level: ModelLevel, state: ModelState, seed: u8) -> ModelEntry {
    ModelEntry {
        name: name.to_owned(),
        version: 1,
        level,
        kind: ModelKind::Embedding,
        executor: String::new(),
        architecture: Vec::new(),
        sha256: [seed; 32],
        dimensions: DIMS,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 1,
        max_tokens: 512,
        pooling: 0,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: String::new(),
        origin: String::new(),
        source: ModelSource::Loaded,
        state,
        pinned_by: BTreeMap::new(),
        memory_bytes: 0,
        operator_set: 0,
    }
}

fn pin(e: &ModelEntry) -> SearchModelPin {
    SearchModelPin::of(e, 1)
}

/// A catalog with a ready static model, a ready encoder and a model of the tenant's provider.
fn catalog() -> EmbeddingModels {
    let mut models = EmbeddingModels::default();
    for e in [
        entry(STATIC, ModelLevel::Static, ModelState::Ready, 0x51),
        entry(ENCODER, ModelLevel::Encoder, ModelState::Ready, 0xE1),
    ] {
        models.models.insert(e.key(), e);
    }
    models.provider_models.insert(TENANT, [PROVIDER_MODEL.to_owned()].into());
    models
}

fn field(model: &str) -> AutoEmbedField {
    AutoEmbedField {
        form: AutoEmbedForm::VectorAutoEmbed,
        source: "t".to_owned(),
        model: model.to_owned(),
        modality: None,
        dimensions: Some(i64::from(DIMS)),
        similarity: None,
        quantization: None,
    }
}

fn text() -> QueryText {
    QueryText { text: "gato negro".to_owned(), model: None }
}

fn code(models: &EmbeddingModels, pins: &[SearchModelPin], model: &str) -> (i32, String) {
    let (f, t) = (field(model), text());
    let ask = QueryToEmbed { tenant: TENANT, pins, field: &f, text: &t };
    let e = embed_query::embed_missed(models, &ask).expect_err("no level embeds on this node yet");
    (e.code.code, e.errmsg)
}

#[test]
fn the_pinned_static_model_is_not_ready_for_queries_without_its_tokenizer() {
    let models = catalog();
    let pins = [pin(&models.models.values().find(|e| e.name == STATIC).unwrap().clone())];
    let (c, msg) = code(&models, &pins, STATIC);
    assert_eq!(c, EMBEDDING_MODEL_NOT_READY.code, "{msg}");
    assert!(msg.contains(STATIC), "{msg}");
}

#[test]
fn an_encoder_waits_for_the_inference_threads() {
    let models = catalog();
    let pins = [pin(&models.models.values().find(|e| e.name == ENCODER).unwrap().clone())];
    assert_eq!(code(&models, &pins, ENCODER).0, EMBEDDING_INFERENCE_UNAVAILABLE.code);
}

#[test]
fn a_model_of_the_tenants_provider_waits_for_the_provider_client() {
    let models = catalog();
    assert_eq!(code(&models, &[], PROVIDER_MODEL).0, EMBEDDING_PROVIDER_UNAVAILABLE.code);
}

#[test]
fn a_model_the_index_does_not_pin_or_the_catalog_lost_is_not_found() {
    let models = catalog();
    assert_eq!(code(&models, &[], STATIC).0, EMBEDDING_MODEL_NOT_FOUND.code);
    let gone = entry(STATIC, ModelLevel::Static, ModelState::Ready, 0x99);
    assert_eq!(code(&models, &[pin(&gone)], STATIC).0, EMBEDDING_MODEL_NOT_FOUND.code);
    let mut retiring = catalog();
    for e in retiring.models.values_mut() {
        e.state = ModelState::Retiring;
    }
    let pins = [pin(&entry(STATIC, ModelLevel::Static, ModelState::Ready, 0x51))];
    assert_eq!(code(&retiring, &pins, STATIC).0, EMBEDDING_MODEL_NOT_READY.code);
}

#[test]
fn the_default_alias_reads_the_pin_of_the_static_model() {
    let models = catalog();
    let pins = [pin(&models.models.values().find(|e| e.name == STATIC).unwrap().clone())];
    assert_eq!(
        code(&models, &pins, teseladb_names::MODEL_DEFAULT).0,
        EMBEDDING_MODEL_NOT_READY.code
    );
}
