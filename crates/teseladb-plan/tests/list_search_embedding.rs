//! 026 T099 (FR-037, `contracts/embed-index.md`, «Estados»): the `embedding` document `$listSearchIndexes` adds to
//! each `autoEmbed` index, with `model`, `version`, `level`, `lagMillis`, `lagDocuments`, `failedDocuments`,
//! `sendsTextOutside` and, when there is one, `lastError`.

use teseladb_bson::{Document, Value};
use teseladb_meta::embedding_models::ModelLevel;
use teseladb_meta::indexes::{EmbeddedModel, EmbeddingProgress, EmbeddingStatus};
use teseladb_plan::stages::{EMBEDDING, embedding_document};

fn status(level: ModelLevel, progress: EmbeddingProgress) -> EmbeddingStatus {
    EmbeddingStatus {
        models: vec![EmbeddedModel { model: "acme/static".to_owned(), version: 2, level }],
        sends_text_outside: level == ModelLevel::Provider,
        progress,
    }
}

fn model_document(model: &str, version: i32, level: i32) -> Document {
    Document::new().with("model", model).with("version", version).with("level", level)
}

#[test]
fn the_document_names_the_model_its_version_its_level_and_its_progress() {
    let progress = EmbeddingProgress {
        lag_millis: 1_500,
        lag_documents: 7,
        failed_documents: 0,
        last_error: None,
    };
    let d = embedding_document(&status(ModelLevel::Static, progress));
    let expected = Document::new()
        .with("model", "acme/static")
        .with("version", 2)
        .with("level", 1)
        .with("models", vec![Value::from(model_document("acme/static", 2, 1))])
        .with("lagMillis", 1_500i64)
        .with("lagDocuments", 7i64)
        .with("failedDocuments", 0i64)
        .with("sendsTextOutside", false);
    assert_eq!(d, expected);
    assert_eq!(EMBEDDING, "embedding");
}

#[test]
fn each_level_shows_its_number() {
    for (level, n) in [(ModelLevel::Static, 1), (ModelLevel::Encoder, 2), (ModelLevel::Provider, 3)]
    {
        let d = embedding_document(&status(level, EmbeddingProgress::default()));
        assert_eq!(d.get("level"), Some(&Value::Int32(n)));
        let outside = level == ModelLevel::Provider;
        assert_eq!(d.get("sendsTextOutside"), Some(&Value::Boolean(outside)));
    }
}

#[test]
fn the_last_error_shows_only_when_there_is_one() {
    let progress = EmbeddingProgress {
        failed_documents: 3,
        last_error: Some("429 too many requests".to_owned()),
        ..EmbeddingProgress::default()
    };
    let d = embedding_document(&status(ModelLevel::Provider, progress));
    assert_eq!(d.get("failedDocuments"), Some(&Value::Int64(3)));
    assert_eq!(d.get("lastError"), Some(&Value::String("429 too many requests".to_owned())));
    let none = embedding_document(&status(ModelLevel::Static, EmbeddingProgress::default()));
    assert_eq!(none.get("lastError"), None);
}

#[test]
fn counts_past_the_largest_int64_saturate() {
    let progress = EmbeddingProgress { lag_millis: u64::MAX, ..EmbeddingProgress::default() };
    let d = embedding_document(&status(ModelLevel::Static, progress));
    assert_eq!(d.get("lagMillis"), Some(&Value::Int64(i64::MAX)));
}

#[test]
fn an_index_of_several_models_shows_the_first_and_lists_them_all() {
    let s = EmbeddingStatus {
        models: vec![
            EmbeddedModel {
                model: "acme/encoder".to_owned(),
                version: 1,
                level: ModelLevel::Encoder,
            },
            EmbeddedModel {
                model: "provider-model".to_owned(),
                version: 0,
                level: ModelLevel::Provider,
            },
        ],
        sends_text_outside: true,
        progress: EmbeddingProgress::default(),
    };
    let d = embedding_document(&s);
    assert_eq!(d.get("model"), Some(&Value::String("acme/encoder".to_owned())));
    assert_eq!(d.get("level"), Some(&Value::Int32(2)));
    let listed = vec![
        Value::from(model_document("acme/encoder", 1, 2)),
        Value::from(model_document("provider-model", 0, 3)),
    ];
    assert_eq!(d.get("models"), Some(&Value::Array(listed)));
    assert_eq!(d.get("sendsTextOutside"), Some(&Value::Boolean(true)));
}
