//! The passages of an `autoEmbed` field with `chunking` in a `search` index (026 FR-022, FR-041,
//! `contracts/chunking.md`): the segment keeps each passage with its vector, the `vectorSearch`
//! operator of `$search` scores a document by its best passage, and the result carries that
//! passage for `{$meta: "vectorSearchPassage"}`, as `$vectorSearch` gives it.

use teseladb_bson::{Document, Value};
use teseladb_embed::chunk::STRATEGY_FIXED;
use teseladb_keys::Hlc;

use super::*;
use crate::definition::{
    CatalogModel, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState, TYPE_AUTO_EMBED,
};
use crate::embed_source::testing::{FakeSource, fake_vector};

/// Dimensions of the model.
const DIMS: usize = 4;
/// Tokens of a passage: the smallest `maxTokens`.
const PASSAGE_TOKENS: usize = 16;
/// The chunked field.
const FIELD: &str = "body";

/// A `search` index whose `autoEmbed` field `body` is cut in passages of 16 tokens without overlap
/// and scored with `cosine`.
fn chunked_definition() -> Definition {
    let chunking = Document::new()
        .with("strategy", STRATEGY_FIXED)
        .with("maxTokens", PASSAGE_TOKENS as i32)
        .with("overlapTokens", 0);
    let model = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
    let body = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("model", model)
        .with("modality", MODALITY_TEXT)
        .with("similarity", "cosine")
        .with("chunking", chunking);
    let def = Document::new().with(
        "mappings",
        Document::new().with("dynamic", false).with("fields", Document::new().with(FIELD, body)),
    );
    let models = [CatalogModel {
        name: model.to_owned(),
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: DIMS as i64,
        matryoshka_dimensions: Vec::new(),
        max_tokens: None,
        normalized: true,
    }];
    let ctx = EmbedContext { models: &models, ..EmbedContext::NONE };
    Definition::parse_with(&def, &ctx).expect("valid")
}

/// `n` times `word`, between spaces.
fn words(word: &str, n: usize) -> String {
    vec![word; n].join(" ")
}

/// A document whose body is a passage of `first` and one of `second`.
fn article(id: u8, first: &str, second: &str) -> (Vec<u8>, Option<Document>) {
    let body = format!("{} {}", words(first, PASSAGE_TOKENS), words(second, PASSAGE_TOKENS));
    (vec![id], Some(Document::new().with("_id", i32::from(id)).with(FIELD, body)))
}

/// The `$search` specification of the `vectorSearch` operator with the vector of `text`, as the
/// coordinator gives it to the ranges once embedded.
fn vector_search(text: &str) -> Document {
    let vector = fake_vector(text, DIMS).iter().map(|x| Value::Double(f64::from(*x))).collect();
    let op = Document::new()
        .with("path", FIELD)
        .with("queryVector", Value::Array(vector))
        .with("limit", 5);
    Document::new().with("vectorSearch", op)
}

/// 026 FR-022, FR-041: each passage of the chunked field is embedded and kept; the operator finds
/// a document by its best passage and the result names it with its ordinal and bytes.
#[test]
fn the_vector_search_operator_gives_the_best_passage() {
    let mut ix = Indexer::new(chunked_definition());
    let mut source = FakeSource::new(64);
    ix.apply_with([article(1, "gato", "bicicleta"), article(2, "tomate", "paella")], &mut source)
        .expect("applied");
    assert_eq!(ix.passages_indexed(), 4, "two passages a document");
    let found = ix.search(&vector_search(&words("bicicleta", 3))).expect("ran");
    assert_eq!(found[0].key, vec![1]);
    let second_start = u32::try_from(words("gato", PASSAGE_TOKENS).len() + 1).expect("small");
    let passage = found[0].passage.clone().expect("a passage");
    assert_eq!((passage.path.as_str(), passage.ordinal), (FIELD, 1));
    assert_eq!(passage.start, second_start);
    let Some(Value::String(body)) = found[0].doc.get(FIELD) else { panic!("no body") };
    assert_eq!(&body[passage.start as usize..passage.end as usize], words("bicicleta", 16));
    // The best passage scores the document: a perfect match of its second passage.
    assert!((found[0].score - 1.0).abs() < 1e-5, "{}", found[0].score);
    // A search without the operator gives no passage.
    let text = Document::new().with("text", Document::new().with("query", "x").with("path", "y"));
    assert!(ix.search(&text).expect("ran").iter().all(|f| f.passage.is_none()));
}

/// 026 FR-035, FR-041: the dump keeps every passage with its offsets, and the loaded index gives
/// the same best passage without embedding again.
#[test]
fn dumped_segments_keep_every_passage() {
    let mut ix = Indexer::new(chunked_definition());
    let mut source = FakeSource::new(64);
    ix.apply_with([article(1, "gato", "bicicleta")], &mut source).expect("applied");
    let files = ix.dump(Hlc { physical: 9, logical: 0 });
    let loaded = Indexer::load(chunked_definition(), &files).expect("loaded");
    assert_eq!(loaded.passages_indexed(), 2);
    let want = ix.search(&vector_search("bicicleta")).expect("ran")[0].passage.clone();
    let got = loaded.search(&vector_search("bicicleta")).expect("ran")[0].passage.clone();
    assert_eq!((got.clone().map(|p| p.ordinal), got), (Some(1), want));
}
