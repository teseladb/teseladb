//! 026 T132 (FR-023, FR-024, FR-031, FR-033): with `chunking` the indexer cuts the text of each
//! version into passages, embeds them one by one in steps, and retires every passage of a version
//! when the next one comes; splits, merges, dumps and loads keep them without embedding again.

use teseladb_bson::{Document, Value};

use super::{AUTO_DIMS, body, run};
use crate::embed_source::testing::{FakeSource, fake_vector};
use crate::query::vector_search::VectorQuery;
use crate::vector_indexer::{PassageVector, VectorDefinition, VectorIndexer};

/// The index of `super::auto_definition` with `chunking` on `body`.
pub(crate) fn chunked_definition(chunking: Document) -> VectorDefinition {
    use crate::definition::{
        CatalogModel, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState,
        TYPE_AUTO_EMBED,
    };
    let model = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
    let auto = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("path", "body")
        .with("model", model)
        .with("modality", MODALITY_TEXT)
        .with("numDimensions", AUTO_DIMS)
        .with("similarity", "euclidean")
        .with("chunking", chunking);
    let filter = Document::new().with("type", "filter").with("path", "g");
    let fields = Value::Array(vec![Value::Document(auto), Value::Document(filter)]);
    let models = [CatalogModel {
        name: model.to_owned(),
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: AUTO_DIMS,
        matryoshka_dimensions: Vec::new(),
        max_tokens: None,
        normalized: true,
    }];
    let ctx = EmbedContext { models: &models, ..EmbedContext::NONE };
    VectorDefinition::parse_with(&Document::new().with("fields", fields), &ctx).expect("valid")
}

/// `fixed` passages of at most 16 tokens (words, for the test's job) without overlap.
pub(crate) fn fixed16() -> VectorDefinition {
    let c =
        Document::new().with("strategy", "fixed").with("maxTokens", 16).with("overlapTokens", 0);
    chunked_definition(c)
}

/// `n` words `w0 w1 …`.
pub(crate) fn words(n: usize) -> String {
    (0..n).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" ")
}

/// The (ordinal, start, end) of each passage of `key`.
fn places(ix: &VectorIndexer, key: u8) -> Vec<(u32, u32, u32)> {
    ix.passages(&[key], "body").iter().map(|p| (p.ordinal, p.start, p.end)).collect()
}

/// An exact query with the vector of `text`.
fn exact(text: &str) -> VectorQuery {
    let d = Document::new()
        .with("index", "ve")
        .with("path", "body")
        .with("query", Document::new().with("text", text))
        .with("exact", true)
        .with("limit", 10);
    let mut q = VectorQuery::parse(&d).expect("valid");
    q.vector = fake_vector(text, AUTO_DIMS as usize);
    q
}

#[test]
fn chunking_embeds_each_passage_of_a_version_in_steps() {
    let mut ix = VectorIndexer::new(fixed16());
    let mut source = FakeSource::new(2);
    let text = words(40);
    ix.apply_with([body(1, text.as_str())], &mut source);
    let got: Vec<PassageVector> = ix.passages(&[1], "body");
    assert_eq!(got.len(), 3, "{got:?}");
    // The passages tile the text, in order, and each has the vector of its own text.
    let mut at = 0;
    for (i, p) in got.iter().enumerate() {
        assert_eq!((p.ordinal, p.start), (i as u32, at));
        let slice = &text[p.start as usize..p.end as usize];
        assert_eq!(p.vector, fake_vector(slice, AUTO_DIMS as usize), "{i}");
        at = p.end;
    }
    assert_eq!(at as usize, text.len());
    // One job for the field, and steps of 2 tokens: 40 words read once each, passage by passage.
    assert_eq!(source.jobs(), 1);
    assert_eq!(source.steps(), 20);
    assert_eq!(ix.passages_indexed(), 3);
    let tally = ix.take_tally();
    assert_eq!((tally.passages, tally.tokens), (3, 40));
    // The vector of the document as `vector` gives it is its first passage's.
    assert_eq!(ix.vector(&[1], "body"), Some(&got[0].vector[..]));
}

#[test]
fn a_new_version_retires_every_passage_of_the_one_before() {
    let mut ix = VectorIndexer::new(fixed16());
    let mut source = FakeSource::new(64);
    let text = words(40);
    ix.apply_with([body(1, text.as_str()), body(2, "gato")], &mut source);
    assert_eq!(ix.passages_indexed(), 4);
    let second = ix.passages(&[1], "body")[1].clone();
    let slice = &text[second.start as usize..second.end as usize];
    assert_eq!(run(&ix, &exact(slice)).first(), Some(&(1, 1.0)));
    ix.apply_with([body(1, "perro")], &mut source);
    assert_eq!(places(&ix, 1), [(0, 0, 5)]);
    assert_eq!(ix.passages_indexed(), 2);
    assert!(run(&ix, &exact(slice)).iter().all(|(_, s)| *s < 1.0));
    // A version without text and a deletion leave no passage.
    ix.apply_with([body(1, 7)], &mut source);
    assert_eq!(places(&ix, 1), []);
    ix.apply_with([(vec![2], None)], &mut source);
    assert_eq!(ix.passages_indexed(), 0);
}

#[test]
fn the_array_strategy_takes_each_string_as_a_passage() {
    let mut ix = VectorIndexer::new(chunked_definition(Document::new().with("strategy", "array")));
    let mut source = FakeSource::new(64);
    let items = Value::Array(vec!["gato negro".into(), 5.into(), "".into(), "perro".into()]);
    ix.apply_with([body(1, items), body(2, "solo texto")], &mut source);
    assert_eq!(places(&ix, 1), [(0, 0, 10), (3, 0, 5)]);
    let got = ix.passages(&[1], "body");
    assert_eq!(got[1].vector, fake_vector("perro", AUTO_DIMS as usize));
    // A string, not an array, is one passage.
    assert_eq!(places(&ix, 2), [(0, 0, 10)]);
}

/// 026 FR-024 (`contracts/chunking.md`): past the cap of passages per document the rest of the
/// document's passages are not indexed and count in `teseladb_embed_passages_dropped_total`.
#[test]
fn passages_past_the_cap_per_document_are_dropped_and_counted() {
    use teseladb_embed::chunk::MAX_PASSAGES_PER_DOCUMENT as CAP;
    let mut ix = VectorIndexer::new(fixed16());
    let mut source = FakeSource::new(4096);
    let text = words(16 * (CAP + 2));
    ix.apply_with([body(1, text.as_str()), body(2, "gato")], &mut source);
    assert_eq!(ix.passages(&[1], "body").len(), CAP);
    assert_eq!(ix.passages_indexed(), CAP as u64 + 1);
    let tally = ix.take_tally();
    assert_eq!((tally.passages, tally.passages_dropped), (CAP as u64 + 1, 2), "{tally:?}");
    // With `array`, one passage per string past the cap.
    let mut ix = VectorIndexer::new(chunked_definition(Document::new().with("strategy", "array")));
    let items: Vec<Value> = (0..CAP + 3).map(|i| Value::String(format!("w{i}"))).collect();
    ix.apply_with([body(1, Value::Array(items))], &mut source);
    assert_eq!(ix.passages_indexed(), CAP as u64);
    assert_eq!(ix.take_tally().passages_dropped, 3);
    // A document under the cap drops nothing.
    ix.apply_with([body(2, Value::Array(vec!["gato".into()]))], &mut source);
    assert_eq!(ix.take_tally().passages_dropped, 0);
}

/// 026 FR-071 (`contracts/chunking.md`): with the tenant's `maxPassagesPerIndex` the index holds at most that many
/// passages; those past it are not indexed and count as dropped, and a version that frees passages makes room. The
/// source hears the tokens each batch embedded, which `embedTokensPerSecond` counts.
#[test]
fn passages_past_the_tenant_cap_of_the_index_are_dropped_and_counted() {
    let mut ix = VectorIndexer::new(fixed16());
    let mut source = FakeSource::new(64).with_passage_cap(5);
    // 40 words: three passages each.
    ix.apply_with([body(1, words(40).as_str()), body(2, words(40).as_str())], &mut source);
    assert_eq!(ix.passages_indexed(), 5);
    assert_eq!(ix.passages(&[2], "body").len(), 2);
    let tally = ix.take_tally();
    assert_eq!((tally.passages, tally.passages_dropped), (5, 1), "{tally:?}");
    assert_eq!(source.spent(), 72, "the tokens of the five passages");
    // A field without `chunking` counts one passage per value, and the cap holds for it too.
    let mut plain = VectorIndexer::new(super::auto_definition());
    let mut one = FakeSource::new(64).with_passage_cap(1);
    plain.apply_with([body(1, "gato"), body(2, "perro")], &mut one);
    assert_eq!(plain.passages_indexed(), 1);
    assert_eq!(plain.take_tally().passages_dropped, 1);
    // A new version of document 1 with one passage frees two: document 3 takes them.
    ix.apply_with([body(1, "gato"), body(3, words(40).as_str())], &mut source);
    assert_eq!(ix.passages(&[3], "body").len(), 2);
    assert_eq!(ix.passages_indexed(), 5);
    assert_eq!(ix.take_tally().passages_dropped, 1);
    // Without a cap nothing is dropped.
    let mut free = VectorIndexer::new(fixed16());
    free.apply_with([body(1, words(40).as_str())], &mut FakeSource::new(64));
    assert_eq!(free.take_tally().passages_dropped, 0);
}

#[test]
fn splits_merges_dumps_and_loads_keep_the_passages_without_embedding_again() {
    let mut ix = VectorIndexer::new(fixed16());
    let mut source = FakeSource::new(64);
    let docs: Vec<_> = (0..30).map(|i| body(i, words(10 + i as usize * 3).as_str())).collect();
    ix.apply_with(docs, &mut source);
    let all = |ix: &VectorIndexer| (0..30u8).map(|k| ix.passages(&[k], "body")).collect::<Vec<_>>();
    let before = all(&ix);
    let count = ix.passages_indexed();
    assert!(count > 30, "{count}");
    let steps = source.steps();
    let mark = teseladb_keys::Hlc { physical: 9, logical: 0 };
    for bounds in [vec![(Vec::new(), vec![10]), (vec![10], Vec::new())], Vec::new()] {
        ix.reshape(&bounds);
        assert_eq!(all(&ix), before);
        assert_eq!(ix.passages_indexed(), count);
        let loaded = VectorIndexer::load(fixed16(), &ix.dump(mark)).expect("loads");
        assert_eq!(all(&loaded), before);
        assert_eq!(loaded.passages_indexed(), count);
        let q = exact(&words(12));
        assert_eq!(run(&loaded, &q), run(&ix, &q));
    }
    assert_eq!(source.steps(), steps);
}

/// 026 FR-071: a batch embeds documents until it read the tokens the tenant's `embedTokensPerSecond` leaves it; the
/// documents after wait with no passages, and the next batches embed them with no new version.
#[test]
fn a_batch_embeds_at_most_the_tokens_the_tenant_leaves_it() {
    let mut ix = VectorIndexer::new(super::auto_definition());
    let mut source = FakeSource::new(64).with_token_room(2);
    let docs = [body(1, "gato negro"), body(2, "perro pardo"), body(3, "oso")];
    ix.apply_with(docs, &mut source);
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (1, 2));
    assert_eq!(source.spent(), 2);
    assert!(ix.passages(&[2], "body").is_empty());
    ix.apply_with(nothing(), &mut source);
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (2, 1));
    ix.apply_with(nothing(), &mut source);
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (3, 0));
    assert_eq!(ix.passages(&[3], "body").len(), 1);
    assert_eq!(source.spent(), 5);
}

/// 026 FR-071: the documents that wait for the tenant's tokens are embedded before a later write, so that a tenant
/// writing at its rate or faster does not leave the documents that wait without passages for good, and a new
/// write's vector waits behind them.
#[test]
fn the_documents_that_wait_for_tokens_go_before_a_later_write() {
    let mut ix = VectorIndexer::new(super::auto_definition());
    let mut source = FakeSource::new(64).with_token_room(2);
    ix.apply_with([body(1, "gato negro"), body(2, "perro pardo")], &mut source);
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (1, 1));
    ix.apply_with([body(3, "oso pardo negro")], &mut source);
    assert_eq!(ix.passages(&[2], "body").len(), 1);
    assert!(ix.passages(&[3], "body").is_empty());
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (2, 1));
    ix.apply_with(nothing(), &mut source);
    assert_eq!(ix.passages(&[3], "body").len(), 1);
    assert_eq!(source.spent(), 7);
}

/// No change: what a batch applies when the ranges wrote nothing since the last one.
fn nothing() -> Vec<(Vec<u8>, Option<Document>)> {
    Vec::new()
}

/// 026 FR-071: the passages the tenant's cap left out of the index are indexed at the next batch once the cap leaves
/// room (raised, taken away, or freed), with no new version of their documents, so that a node that applied them
/// under a cap since lifted does not keep the index short for good. A dump and a load keep which documents wait; a
/// batch while the cap leaves no room embeds nothing again.
#[test]
fn passages_left_out_for_the_tenant_cap_are_indexed_once_it_leaves_room() {
    let mut ix = VectorIndexer::new(fixed16());
    let mut capped = FakeSource::new(64).with_passage_cap(5);
    // 40 words: three passages each; the third of document 2 is left out.
    ix.apply_with([body(1, words(40).as_str()), body(2, words(40).as_str())], &mut capped);
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (5, 1));
    ix.take_tally();
    let steps = capped.steps();
    ix.apply_with(nothing(), &mut capped);
    assert_eq!(capped.steps(), steps, "no room: nothing is embedded again");
    assert_eq!(ix.take_tally().passages_dropped, 0);
    let mark = teseladb_keys::Hlc { physical: 9, logical: 0 };
    let mut ix = VectorIndexer::load(fixed16(), &ix.dump(mark)).expect("loads");
    assert_eq!(ix.held_documents(), 1, "the dump keeps the document that waits");
    // The cap taken away: the next batch indexes the passage left out.
    ix.apply_with(nothing(), &mut FakeSource::new(64));
    assert_eq!(ix.passages_indexed(), 6);
    assert_eq!(places(&ix, 2), places(&ix, 1));
    assert_eq!(ix.held_documents(), 0);
    // A field without `chunking`: the value left out at a cap of 1 goes in when the cap rises to 2.
    let mut plain = VectorIndexer::new(super::auto_definition());
    plain.apply_with(
        [body(1, "gato"), body(2, "perro")],
        &mut FakeSource::new(64).with_passage_cap(1),
    );
    assert_eq!((plain.passages_indexed(), plain.held_documents()), (1, 1));
    plain.apply_with(nothing(), &mut FakeSource::new(64).with_passage_cap(2));
    assert_eq!((plain.passages_indexed(), plain.held_documents()), (2, 0));
    assert_eq!(plain.passages(&[2], "body").len(), 1);
    // A document deleted while it waits waits no more.
    let mut gone = VectorIndexer::new(super::auto_definition());
    gone.apply_with(
        [body(1, "gato"), body(2, "perro")],
        &mut FakeSource::new(64).with_passage_cap(1),
    );
    gone.apply_with([(vec![2], None)], &mut FakeSource::new(64).with_passage_cap(1));
    assert_eq!(gone.held_documents(), 0);
}
