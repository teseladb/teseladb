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
        chunking: None,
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

/// The pins of the catalog's static model.
fn static_pins() -> Vec<SearchModelPin> {
    vec![pin(&entry(STATIC, ModelLevel::Static, ModelState::Ready, 0x51))]
}

/// [`embed_query::cached`] of `text` for `tenant` over the static model, counting in `computed` the embeddings
/// that ran; the vector of an embedding that runs is `[len, 0, 0, 0]` of the text.
fn cached(
    tenant: u32,
    text: &str,
    computed: &mut u32,
) -> Result<teseladb_wire::commands::EmbeddedQuery, teseladb_wire::error::CommandError> {
    let (f, t) = (field(STATIC), QueryText { text: text.to_owned(), model: None });
    let pins = static_pins();
    let ask = QueryToEmbed { tenant, pins: &pins, field: &f, text: &t };
    let key = embed_query::key_of(&ask).expect("a model of the cluster");
    embed_query::cached(key, || {
        *computed += 1;
        Ok(vec![text.len() as f32, 0.0, 0.0, 0.0])
    })
}

/// 026 FR-040 (T103): the second embedding of the same text by the same tenant on a core is a hit of its cache,
/// counted in `teseladb_embed_query_cache_hits_total`; another tenant, text or model misses.
#[test]
fn the_same_query_on_the_same_core_hits_the_cache() {
    let mut computed = 0;
    let hits = teseladb_server::embed_metrics::query_cache_hits(0);
    let first = cached(TENANT, "gato negro", &mut computed).unwrap();
    assert_eq!(
        (first.vector.clone(), first.cache_hit, computed),
        (vec![10.0, 0.0, 0.0, 0.0], false, 1)
    );
    let again = cached(TENANT, "gato negro", &mut computed).unwrap();
    assert_eq!((again.vector, again.cache_hit, computed), (first.vector, true, 1));
    assert!(teseladb_server::embed_metrics::query_cache_hits(0) > hits);
    // No hit across tenants, nor for another text.
    assert!(!cached(TENANT + 1, "gato negro", &mut computed).unwrap().cache_hit);
    assert!(!cached(TENANT, "gato blanco", &mut computed).unwrap().cache_hit);
    assert_eq!(computed, 3);
}

/// 026 FR-040: the key holds the model's identity: the default alias and the static model's name share it, a
/// provider's model has none (its configuration's version is not in the pins), and the key keeps no text.
#[test]
fn the_key_names_the_pinned_model_and_not_the_text() {
    let pins = static_pins();
    let t = text();
    let key = |model: &str| {
        let f = field(model);
        embed_query::key_of(&QueryToEmbed { tenant: TENANT, pins: &pins, field: &f, text: &t })
    };
    assert_eq!(key(STATIC), key(teseladb_names::MODEL_DEFAULT));
    assert_eq!(key(PROVIDER_MODEL), None);
    let k = key(STATIC).unwrap();
    assert_eq!(k.text_sha256(), &teseladb_hash::sha256(b"gato negro"));
}

/// 026 FR-040: an embedding that fails is not kept: the next query embeds again.
#[test]
fn a_failed_embedding_is_not_kept() {
    let (f, t) = (field(STATIC), QueryText { text: "perro".to_owned(), model: None });
    let pins = static_pins();
    let ask = QueryToEmbed { tenant: TENANT, pins: &pins, field: &f, text: &t };
    let mut runs = 0;
    for _ in 0..2 {
        let r = embed_query::cached(embed_query::key_of(&ask).unwrap(), || {
            runs += 1;
            Err(teseladb_wire::error::CommandError::new(EMBEDDING_MODEL_NOT_READY, "not yet"))
        });
        assert!(r.is_err());
    }
    assert_eq!(runs, 2);
}

/// 026 FR-040, FR-049: the cache of a core holds at most `--embed-query-cache-bytes`, evicting the least recently
/// used queries, and publishes what it holds in `teseladb_embed_query_cache_bytes`.
#[test]
fn the_cache_stays_within_its_bytes_and_publishes_them() {
    const CAPACITY: u64 = 64 * 1024;
    const DIMENSIONS: usize = 4096;
    let (f, pins) = (field(STATIC), static_pins());
    let fill = |text: &str| {
        let t = QueryText { text: text.to_owned(), model: None };
        let ask = QueryToEmbed { tenant: 99, pins: &pins, field: &f, text: &t };
        embed_query::cached_with(CAPACITY, embed_query::key_of(&ask).unwrap(), || {
            Ok(vec![1.0; DIMENSIONS])
        })
        .unwrap()
    };
    for i in 0..8 {
        fill(&format!("texto {i}"));
    }
    let (_, bytes) = embed_query::held();
    assert!(bytes <= CAPACITY && bytes > 0, "{bytes}");
    // The oldest went to make room; the newest is still there.
    assert!(fill("texto 7").cache_hit);
    assert!(!fill("texto 0").cache_hit);
    // The other tests of this file share core 0's series from their own threads: the value is one cache's, within
    // the bytes of this one.
    let mut out = String::new();
    teseladb_server::embed_metrics::render(&mut out, 1, &[]);
    let prefix = "teseladb_embed_query_cache_bytes{core=\"0\"} ";
    let shown = out.lines().find_map(|l| l.strip_prefix(prefix)).expect("the series");
    let shown: u64 = shown.parse().expect("a number");
    assert!(shown > 0 && shown <= CAPACITY, "{out}");
}
