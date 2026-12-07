//! The embedding of a query text on the coordinator (026 FR-039, T102): the model the index pins for the field, the
//! error of each level that cannot embed on this node yet, and the cache of embedded queries of each core (FR-040,
//! T103).
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;

use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
};
use teseladb_meta::indexes::SearchModelPin;
use teseladb_search::definition::{AutoEmbedField, AutoEmbedForm};
use teseladb_search::query::vector_search::QueryText;
use teseladb_server::embed_models::LoadedStatic;
use teseladb_server::embed_query;
use teseladb_wire::commands::QueryToEmbed;
use teseladb_wire::error::{
    BAD_VALUE, EMBEDDING_DIMENSION_MISMATCH, EMBEDDING_INFERENCE_UNAVAILABLE,
    EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY, EMBEDDING_PROVIDER_UNAVAILABLE,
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
        graph: Default::default(),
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
fn a_pinned_static_model_this_node_does_not_hold_is_not_ready() {
    let models = catalog();
    let pins = [pin(&models.models.values().find(|e| e.name == STATIC).unwrap().clone())];
    let (c, msg) = code(&models, &pins, STATIC);
    assert_eq!(c, EMBEDDING_MODEL_NOT_READY.code, "{msg}");
    assert!(msg.contains(STATIC) && msg.contains("copy"), "{msg}");
    let mut builtin = catalog();
    for e in builtin.models.values_mut() {
        e.source = ModelSource::Builtin;
    }
    let (c, msg) = code(&builtin, &pins, STATIC);
    assert_eq!(c, EMBEDDING_MODEL_NOT_READY.code, "{msg}");
    assert!(msg.contains("does not carry its table"), "{msg}");
}

/// The rows of the test model: `[UNK]` (zeros), `gato`, `negro`, `perro`, `blanco`.
const ROWS: [[i8; 4]; 5] = [[0, 0, 0, 0], [3, 4, 0, 0], [0, 0, 0, 5], [0, 0, 6, 0], [1, 0, 0, 0]];
/// The longest input of the test model, in tokens.
const MAX_TOKENS: u32 = 8;

/// A static model file of the WordPiece pieces of [`ROWS`], four dimensions and a Matryoshka dimension of two, written
/// by the model file's writer. `origin` makes its SHA-256 its own: the tests run in parallel in one process, which
/// holds each static model once by that SHA-256.
fn static_file(origin: &str) -> Vec<u8> {
    use teseladb_embed::executor as ex;
    use teseladb_embed::tokenizer::added::encode;
    use teseladb_embed::tokenizer::normalize::BertNormalizer;
    use teseladb_embed::tokenizer::settings::{Common, TokenizerSettings};
    use teseladb_embed::tokenizer::vocab::build;
    use teseladb_embed::weights::descriptor::{
        Descriptor, Kind, Level, ParamValue, Parameter, Pooling,
    };
    use teseladb_embed::weights::format::DType;
    use teseladb_embed::weights::model_writer::{TensorData, write_model};
    let settings = TokenizerSettings::WordPiece {
        common: Common { unknown_id: 0, chars_per_token: 0, drop_unknown: false },
        normalizer: BertNormalizer::BERT,
        continuation_prefix: "##",
        max_word_chars: 100,
    };
    let d = Descriptor {
        name: STATIC,
        version: 1,
        level: Level::Static,
        kind: Kind::Embedding,
        executor: ex::STATIC_NAME,
        architecture: [Parameter { key: ex::PARAM_SCALE, value: ParamValue::Float(1.0) }]
            .into_iter()
            .chain(settings.parameters())
            .collect(),
        dimensions: DIMS,
        matryoshka_dimensions: vec![2],
        tokenizer: settings.kind(),
        tokenizer_version: 1,
        max_tokens: MAX_TOKENS,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "",
        document_prefix: "",
        license: "MIT",
        origin,
    };
    let keys: [(&[u8], u32); 5] =
        [(b"[UNK]", 0), (b"gato", 1), (b"negro", 2), (b"perro", 3), (b"blanco", 4)];
    let vocab = build(&keys).unwrap();
    let rows: Vec<u8> = ROWS.iter().flatten().map(|&v| v as u8).collect();
    let added = encode(&[]);
    let tensors = [
        TensorData { name: ex::TENSOR_EMBEDDINGS, dtype: DType::I8, shape: &[5, 4], bytes: &rows },
        TensorData {
            name: ex::TENSOR_TOKEN_WEIGHTS,
            dtype: DType::U8,
            shape: &[5],
            bytes: &[1; 5],
        },
        TensorData {
            name: ex::TENSOR_VOCABULARY,
            dtype: DType::U8,
            shape: &[vocab.len() as u64],
            bytes: &vocab,
        },
        TensorData {
            name: ex::TENSOR_ADDED_TOKENS,
            dtype: DType::U8,
            shape: &[added.len() as u64],
            bytes: &added,
        },
    ];
    write_model(&d, &[], &tensors).unwrap()
}

/// A catalog whose static model is the file `file`, and its pins.
fn held_catalog(file: &[u8]) -> (EmbeddingModels, Vec<SearchModelPin>) {
    let mut e = entry(STATIC, ModelLevel::Static, ModelState::Ready, 0);
    e.sha256 = file[file.len() - 32..].try_into().unwrap();
    e.matryoshka_dimensions = vec![2];
    e.max_tokens = MAX_TOKENS;
    let pins = vec![pin(&e)];
    let mut models = EmbeddingModels::default();
    models.models.insert(e.key(), e);
    (models, pins)
}

fn embed_text(
    models: &EmbeddingModels,
    pins: &[SearchModelPin],
    text: &str,
    dims: Option<i64>,
) -> Result<Vec<f32>, teseladb_wire::error::CommandError> {
    let f = AutoEmbedField { dimensions: dims, ..field(STATIC) };
    let t = QueryText { text: text.to_owned(), model: None };
    embed_query::embed_missed(models, &QueryToEmbed { tenant: TENANT, pins, field: &f, text: &t })
}

/// The normalized sum of `rows`, in f64 and in the order of the dimensions as the static model computes it.
fn normalized(rows: &[[i8; 4]], dims: usize) -> Vec<f32> {
    let sum: Vec<f64> =
        (0..dims).map(|d| rows.iter().map(|r| f64::from(r[d])).sum::<f64>()).collect();
    let norm = sum.iter().map(|x| x * x).sum::<f64>().sqrt();
    sum.iter().map(|x| (x / norm) as f32).collect()
}

/// 026 FR-039: a static model this node holds embeds the query text on the core with its file alone, and an index of
/// one of its Matryoshka dimensions takes the first ones normalized again.
#[test]
fn a_held_static_model_embeds_the_query_text_with_its_file() {
    let file = static_file("held");
    let loaded = LoadedStatic::from_file(file.clone()).unwrap();
    let (models, pins) = held_catalog(&file);
    let whole = embed_text(&models, &pins, "Gato negro", Some(i64::from(DIMS))).unwrap();
    assert_eq!(whole, normalized(&[ROWS[1], ROWS[2]], 4));
    // Without numDimensions the model's own.
    assert_eq!(embed_text(&models, &pins, "Gato negro", None).unwrap(), whole);
    // The Matryoshka cut: the first two components of the whole float32 vector normalized again, about [0.6, 0.8]
    // (0.59999996 in float32: the contract normalizes the float32 components, not the integer sums).
    let cut = embed_text(&models, &pins, "Gato negro", Some(2)).unwrap();
    assert_eq!(cut, teseladb_embed::query::cut_dimensions(whole, 2, true).unwrap());
    assert!((cut[0] - 0.6).abs() < 1e-6 && (cut[1] - 0.8).abs() < 1e-6, "{cut:?}");
    // Through the core's cache: the second time is a hit with the same vector.
    let (f, t) = (field(STATIC), QueryText { text: "perro blanco".to_owned(), model: None });
    let ask = QueryToEmbed { tenant: TENANT, pins: &pins, field: &f, text: &t };
    let first = embed_query::embed(&ask, || Ok(models.clone()), || Ok(())).unwrap();
    assert_eq!(
        (first.vector.clone(), first.cache_hit),
        (normalized(&[ROWS[3], ROWS[4]], 4), false)
    );
    // A hit costs no tokens: the tenant's limit is not asked (026 FR-071).
    let refuse = || Err(teseladb_wire::error::CommandError::new(EMBEDDING_MODEL_NOT_READY, "no"));
    assert!(embed_query::embed(&ask, || Ok(models.clone()), refuse).unwrap().cache_hit);
    // A miss is: what the limit refuses is not embedded. The tokens of a text are its model's.
    let other = QueryText { text: "gato perro negro".to_owned(), model: None };
    let miss = QueryToEmbed { text: &other, ..ask };
    assert!(embed_query::embed(&miss, || Ok(models.clone()), refuse).is_err());
    assert_eq!(embed_query::tokens_of(&miss), 3);
    drop(loaded);
    // Once the node no longer holds the model, a query that misses the cache waits for its copy.
    let e = embed_text(&models, &pins, "gato", None).unwrap_err();
    assert_eq!(e.code.code, EMBEDDING_MODEL_NOT_READY.code, "{}", e.errmsg);
}

/// 026 FR-039 (R8): a query text longer than the model is refused and not cut; a text without a known token, or an
/// index of dimensions the model does not give, gives no vector.
#[test]
fn a_query_the_static_model_cannot_embed_is_refused() {
    let file = static_file("refused");
    let _loaded = LoadedStatic::from_file(file.clone()).unwrap();
    let (models, pins) = held_catalog(&file);
    let long = "gato ".repeat(MAX_TOKENS as usize + 1);
    let e = embed_text(&models, &pins, &long, None).unwrap_err();
    assert_eq!(e.code.code, BAD_VALUE.code, "{}", e.errmsg);
    assert!(e.errmsg.contains("longer"), "{}", e.errmsg);
    // Exactly the longest input is taken.
    assert!(embed_text(&models, &pins, &"gato ".repeat(MAX_TOKENS as usize), None).is_ok());
    let e = embed_text(&models, &pins, "xyz", None).unwrap_err();
    assert_eq!(e.code.code, BAD_VALUE.code, "{}", e.errmsg);
    for dims in [3, 5, 0, -1] {
        let e = embed_text(&models, &pins, "gato", Some(dims)).unwrap_err();
        assert_eq!(e.code.code, EMBEDDING_DIMENSION_MISMATCH.code, "{dims}: {}", e.errmsg);
    }
}

#[test]
fn an_encoder_waits_for_the_inference_threads() {
    let models = catalog();
    let pins = [pin(&models.models.values().find(|e| e.name == ENCODER).unwrap().clone())];
    assert_eq!(code(&models, &pins, ENCODER).0, EMBEDDING_INFERENCE_UNAVAILABLE.code);
}

/// A model of the tenant's provider the index does not pin, or asked of the catalog, has no provider to ask.
#[test]
fn a_model_of_the_tenants_provider_the_catalog_cannot_embed() {
    let models = catalog();
    assert_eq!(code(&models, &[], PROVIDER_MODEL).0, EMBEDDING_PROVIDER_UNAVAILABLE.code);
    let pins = [SearchModelPin::provider(PROVIDER_MODEL, 1)];
    assert_eq!(code(&models, &pins, PROVIDER_MODEL).0, EMBEDDING_PROVIDER_UNAVAILABLE.code);
}

/// 026 T189 (FR-039, FR-072): the text of a query on an index of a model of the tenant's provider is asked of that
/// provider in the query mode, once: the same query again comes from the core's cache, and a new version of the
/// provider's configuration is another key. A tenant without the provider hears `EmbeddingProviderUnavailable`.
#[test]
fn a_providers_model_asks_its_provider_once_per_configuration_version() {
    use std::cell::Cell;

    use teseladb_embed::provider::Mode;
    use teseladb_meta::embedding_providers::{ProviderApi, ProviderConfig, ProviderModel};
    use teseladb_server::embed_provider::ProviderAsk;

    let config = |version| ProviderConfig {
        version,
        models: vec![ProviderModel {
            name: PROVIDER_MODEL.to_owned(),
            dimensions: 1024,
            matryoshka_dimensions: Vec::new(),
        }],
        ..ProviderConfig::new("remote", ProviderApi::WithRerank, "https://localhost:1")
    };
    let pins = [SearchModelPin::provider(PROVIDER_MODEL, 1)];
    let f = field(PROVIDER_MODEL);
    let t = QueryText { text: "a query only this test asks".to_owned(), model: None };
    let ask = QueryToEmbed { tenant: TENANT, pins: &pins, field: &f, text: &t };
    assert!(embed_query::is_provided(&ask));
    assert_eq!(embed_query::key_of(&ask), None, "its key needs the provider's configuration");
    let calls = Cell::new(0);
    let send = |p: &ProviderAsk<'_>, text: &str| {
        calls.set(calls.get() + 1);
        assert_eq!(
            (p.tenant, p.mode, p.model, p.dimensions),
            (TENANT, Mode::Query, PROVIDER_MODEL, DIMS)
        );
        assert_eq!(text, t.text);
        Ok(vec![0.5; DIMS as usize])
    };
    let ok = || Ok(());
    let first = config(3);
    let got = embed_query::embed_provided(&ask, Some(&first), ok, send).unwrap();
    assert_eq!((got.vector.len(), got.cache_hit), (DIMS as usize, false));
    assert!(embed_query::embed_provided(&ask, Some(&first), ok, send).unwrap().cache_hit);
    assert_eq!(calls.get(), 1, "one call to the provider");
    let changed = config(4);
    assert!(!embed_query::embed_provided(&ask, Some(&changed), ok, send).unwrap().cache_hit);
    assert_eq!(calls.get(), 2, "another configuration asks again");
    let e = embed_query::embed_provided(&ask, None, ok, send).expect_err("no provider");
    assert_eq!(e.code.code, EMBEDDING_PROVIDER_UNAVAILABLE.code);
    assert_eq!(calls.get(), 2);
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
