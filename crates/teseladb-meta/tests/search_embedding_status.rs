//! 026 T099 (FR-037): what `$listSearchIndexes` shows of each `autoEmbed` index, from its pin and the catalog of
//! embedding models: the model with its version and level, its embedding lag, its documents without a vector and
//! whether it sends text out of the cluster. An index without a pinned model has none of it.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKey, ModelKind, ModelLevel, ModelSource, ModelState,
};
use teseladb_meta::indexes::{
    EmbeddedModel, EmbeddingProgress, EmbeddingStatus, SearchIndexEntry, SearchIndexKind,
    SearchIndexStatus, SearchModelPin,
};

const STATIC: &str = "acme/static";
const ENCODER: &str = "acme/encoder";
const PROVIDER: &str = "provider-model";
const SHA: [u8; 32] = [0x21; 32];

fn entry(name: &str, level: ModelLevel) -> ModelEntry {
    ModelEntry {
        name: name.to_owned(),
        version: 3,
        level,
        kind: ModelKind::Embedding,
        executor: "static".to_owned(),
        architecture: Vec::new(),
        sha256: SHA,
        dimensions: 256,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 1,
        max_tokens: 512,
        pooling: 1,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: "MIT".to_owned(),
        origin: "origin@1".to_owned(),
        source: ModelSource::Custom,
        state: ModelState::Ready,
        pinned_by: BTreeMap::new(),
        memory_bytes: 0,
        operator_set: 0,
    }
}

fn catalog() -> EmbeddingModels {
    let mut m = EmbeddingModels::default();
    for (name, level) in [(STATIC, ModelLevel::Static), (ENCODER, ModelLevel::Encoder)] {
        let e = entry(name, level);
        m.models.insert(ModelKey { name: name.to_owned(), version: 3 }, e);
    }
    m.provider_models.insert(9, BTreeSet::from([PROVIDER.to_owned()]));
    m
}

fn index(models: &[&str]) -> SearchIndexEntry {
    SearchIndexEntry {
        id: [4; 12],
        collection: 2,
        name: "semantic".to_owned(),
        kind: SearchIndexKind::VectorSearch,
        definition: Vec::new(),
        status: SearchIndexStatus::Ready,
        version: 0,
        defined_ms: 0,
        models: models
            .iter()
            .map(|name| SearchModelPin {
                name: (*name).to_owned(),
                version: 3,
                sha256: SHA,
                tokenizer_version: 1,
                chunker_version: 1,
            })
            .collect(),
    }
}

#[test]
fn an_index_without_a_pinned_model_shows_no_embedding() {
    assert_eq!(index(&[]).embedding_status(&catalog(), EmbeddingProgress::default()), None);
}

#[test]
fn a_cluster_model_shows_its_version_and_level_and_keeps_text_inside() {
    let c = catalog();
    for (name, level) in [(STATIC, ModelLevel::Static), (ENCODER, ModelLevel::Encoder)] {
        let s = index(&[name]).embedding_status(&c, EmbeddingProgress::default());
        let expected = EmbeddingStatus {
            models: vec![EmbeddedModel { model: name.to_owned(), version: 3, level }],
            sends_text_outside: false,
            progress: EmbeddingProgress::default(),
        };
        assert_eq!(s, Some(expected));
    }
}

#[test]
fn a_provider_model_sends_text_out_of_the_cluster() {
    let s = index(&[PROVIDER]).embedding_status(&catalog(), EmbeddingProgress::default());
    let s = s.expect("an index with a provider model");
    assert_eq!(s.models[0].level, ModelLevel::Provider);
    assert!(s.sends_text_outside);
}

#[test]
fn the_progress_the_indexer_reports_is_shown_as_given() {
    let progress = EmbeddingProgress {
        lag_millis: 1_500,
        lag_documents: 42,
        failed_documents: 3,
        last_error: Some("429 too many requests".to_owned()),
    };
    let s = index(&[STATIC]).embedding_status(&catalog(), progress.clone());
    assert_eq!(s.map(|s| s.progress), Some(progress));
}

#[test]
fn a_pin_the_catalog_no_longer_has_shows_no_embedding() {
    let mut c = catalog();
    c.models.clear();
    assert_eq!(index(&[STATIC]).embedding_status(&c, EmbeddingProgress::default()), None);
}

#[test]
fn an_index_of_several_models_lists_each_in_the_order_of_its_definition() {
    let s = index(&[ENCODER, STATIC, PROVIDER])
        .embedding_status(&catalog(), EmbeddingProgress::default());
    let s = s.expect("an index whose models the catalog and a provider name");
    let shown: Vec<(&str, ModelLevel)> =
        s.models.iter().map(|m| (m.model.as_str(), m.level)).collect();
    let expected = [
        (ENCODER, ModelLevel::Encoder),
        (STATIC, ModelLevel::Static),
        (PROVIDER, ModelLevel::Provider),
    ];
    assert_eq!(shown, expected);
    assert!(s.sends_text_outside, "one provider model sends the index's text out");
    let inside =
        index(&[ENCODER, STATIC]).embedding_status(&catalog(), EmbeddingProgress::default());
    assert_eq!(inside.map(|s| s.sends_text_outside), Some(false));
}

/// 026 T317 (FR-084): an index of a model of level 2 takes its vectors from derived writes, as one of a provider's
/// does; one of level 1 embeds where it indexes, and a pin the catalog lost derives nothing.
#[test]
fn an_index_of_level_two_derives_its_vectors_and_one_of_level_one_does_not() {
    let c = catalog();
    assert!(index(&[ENCODER]).derives_in(&c));
    assert!(!index(&[STATIC]).derives_in(&c));
    assert!(!index(&[ENCODER, STATIC]).derives_in(&c), "every pin has to derive");
    let mut provided = index(&[]);
    provided.models = vec![SearchModelPin::provider(PROVIDER, 1)];
    assert!(provided.derives_in(&c));
    let mut lost = c.clone();
    lost.models.clear();
    assert!(!index(&[ENCODER]).derives_in(&lost));
    let mut search = index(&[ENCODER]);
    search.kind = SearchIndexKind::Search;
    assert!(!search.derives_in(&c), "only a vectorSearch index");
}

/// 026 T345 (FR-065, FR-095): a `search` index takes the terms of its sparse fields from derived writes when it pins a
/// sparse model of level 2; its other models, of level 1, embed where it indexes. A dense model of level 2 or a lost
/// pin derives nothing.
#[test]
fn a_search_index_of_a_sparse_model_of_level_two_derives_its_terms() {
    const SPARSE: &str = "acme/sparse";
    let mut c = catalog();
    let mut sparse = entry(SPARSE, ModelLevel::Encoder);
    sparse.kind = ModelKind::Sparse;
    c.models.insert(ModelKey { name: SPARSE.to_owned(), version: 3 }, sparse);
    let search =
        |models: &[&str]| SearchIndexEntry { kind: SearchIndexKind::Search, ..index(models) };
    assert!(search(&[SPARSE]).derives_in(&c));
    assert!(search(&[STATIC, SPARSE]).derives_in(&c), "a static model beside it");
    assert!(!search(&[ENCODER]).derives_in(&c), "a dense model of level 2");
    assert!(!search(&[STATIC]).derives_in(&c));
    let mut lost = c.clone();
    lost.models.retain(|k, _| k.name != SPARSE);
    assert!(!search(&[SPARSE]).derives_in(&lost));
}

#[test]
fn one_pin_the_catalog_no_longer_has_hides_the_embedding_of_the_index() {
    let mut c = catalog();
    c.models.retain(|k, _| k.name == ENCODER);
    assert_eq!(index(&[ENCODER, STATIC]).embedding_status(&c, EmbeddingProgress::default()), None);
}
