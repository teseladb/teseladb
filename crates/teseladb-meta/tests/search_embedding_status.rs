//! 026 T099 (FR-037): what `$listSearchIndexes` shows of each `autoEmbed` index, from its pin and the catalog of
//! embedding models: the model with its version and level, its embedding lag, its documents without a vector and
//! whether it sends text out of the cluster. An index without a pinned model has none of it.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKey, ModelKind, ModelLevel, ModelSource, ModelState,
};
use teseladb_meta::indexes::{
    EmbeddingProgress, EmbeddingStatus, SearchIndexEntry, SearchIndexKind, SearchIndexStatus,
    SearchModelPin,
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

fn index(model: Option<&str>) -> SearchIndexEntry {
    SearchIndexEntry {
        id: [4; 12],
        collection: 2,
        name: "semantic".to_owned(),
        kind: SearchIndexKind::VectorSearch,
        definition: Vec::new(),
        status: SearchIndexStatus::Ready,
        version: 0,
        defined_ms: 0,
        model: model.map(|name| SearchModelPin {
            name: name.to_owned(),
            version: 3,
            sha256: SHA,
            tokenizer_version: 1,
            chunker_version: 1,
        }),
    }
}

#[test]
fn an_index_without_a_pinned_model_shows_no_embedding() {
    assert_eq!(index(None).embedding_status(&catalog(), EmbeddingProgress::default()), None);
}

#[test]
fn a_cluster_model_shows_its_version_and_level_and_keeps_text_inside() {
    let c = catalog();
    for (name, level) in [(STATIC, ModelLevel::Static), (ENCODER, ModelLevel::Encoder)] {
        let s = index(Some(name)).embedding_status(&c, EmbeddingProgress::default());
        let expected = EmbeddingStatus {
            model: name.to_owned(),
            version: 3,
            level,
            sends_text_outside: false,
            progress: EmbeddingProgress::default(),
        };
        assert_eq!(s, Some(expected));
    }
}

#[test]
fn a_provider_model_sends_text_out_of_the_cluster() {
    let s = index(Some(PROVIDER)).embedding_status(&catalog(), EmbeddingProgress::default());
    let s = s.expect("an index with a provider model");
    assert_eq!(s.level, ModelLevel::Provider);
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
    let s = index(Some(STATIC)).embedding_status(&catalog(), progress.clone());
    assert_eq!(s.map(|s| s.progress), Some(progress));
}

#[test]
fn a_pin_the_catalog_no_longer_has_shows_no_embedding() {
    let mut c = catalog();
    c.models.clear();
    assert_eq!(index(Some(STATIC)).embedding_status(&c, EmbeddingProgress::default()), None);
}
