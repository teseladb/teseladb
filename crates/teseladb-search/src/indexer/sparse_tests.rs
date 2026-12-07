//! The learned sparse vector of a `search` index (026 FR-095): the segments keep the terms the leader's derived
//! writes bring for each version, their weights as impacts, and the `sparse` operator scores the weights of the query
//! by them.

use teseladb_bson::{Document, Value};
use teseladb_names::MODEL_SPARSE_EN_1;

use super::*;
use crate::definition::{
    CatalogModel, EmbedContext, ModelKind, ModelLevel, ModelState, TYPE_AUTO_EMBED_SPARSE,
};
use crate::query::search::{sparse_queries, with_query_weights};

/// The vocabulary of the sparse model in these tests.
const VOCABULARY: i64 = 30_522;
/// The path of the sparse field.
const TERMS: &str = "terms";

fn definition() -> Definition {
    let models = [CatalogModel {
        name: MODEL_SPARSE_EN_1.to_owned(),
        level: ModelLevel::Encoder,
        kind: ModelKind::Sparse,
        state: ModelState::Ready,
        dimensions: VOCABULARY,
        matryoshka_dimensions: Vec::new(),
        max_tokens: Some(512),
        normalized: false,
    }];
    let ctx = EmbedContext {
        models: &models,
        provider_configured: false,
        inference_threads: true,
        encrypted_paths: &[],
    };
    let field = Document::new()
        .with("type", TYPE_AUTO_EMBED_SPARSE)
        .with("model", MODEL_SPARSE_EN_1)
        .with("sourceField", "body");
    let fields =
        Document::new().with("body", Document::new().with("type", "string")).with(TERMS, field);
    let def = Document::new()
        .with("mappings", Document::new().with("dynamic", false).with("fields", fields));
    Definition::parse_with(&def, &ctx).expect("valid")
}

fn at(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

fn doc(i: u8, body: &str) -> Document {
    Document::new().with("_id", i32::from(i)).with("body", body)
}

fn terms(list: &[(&str, f32)]) -> Vec<(String, f32)> {
    list.iter().map(|(t, w)| ((*t).to_owned(), *w)).collect()
}

fn delivered(key: u8, version: u64, list: &[(&str, f32)]) -> DerivedTerms {
    DerivedTerms {
        key: vec![key],
        version: at(version),
        passages: vec![TermsPassage { ordinal: 0, terms: terms(list) }],
    }
}

fn sparse(weights: &[(&str, f64)]) -> Document {
    let mut w = Document::new();
    for (t, x) in weights {
        w.insert(*t, *x);
    }
    Document::new().with("sparse", Document::new().with("path", TERMS).with("weights", w))
}

fn ranked(ix: &Indexer, spec: &Document) -> Vec<(u8, f32)> {
    ix.rank(spec, None).expect("ranked").iter().map(|f| (f.key[0], f.score)).collect()
}

/// Three documents with text, the first two with their terms.
fn indexed() -> Indexer {
    let mut ix = Indexer::new(definition());
    let versions = (1..=3u8).map(|i| (vec![i], at(10), Some(doc(i, "gato perro"))));
    ix.apply_versions(versions).expect("applied");
    ix.apply_terms([
        delivered(1, 10, &[("10", 1.5), ("20", 0.5)]),
        delivered(2, 10, &[("20", 2.0)]),
    ]);
    ix
}

#[test]
fn a_sparse_field_keeps_the_terms_of_each_version_with_their_weights() {
    let mut ix = Indexer::new(definition());
    assert!(ix.waiting_terms().is_empty());
    let versions = (1..=3u8).map(|i| (vec![i], at(10), Some(doc(i, "gato perro"))));
    ix.apply_versions(versions).expect("applied");
    // Each version with text waits for the leader's terms.
    let all: Vec<(Vec<u8>, Hlc)> = (1..=3u8).map(|i| (vec![i], at(10))).collect();
    assert_eq!(ix.waiting_terms(), all);
    assert_eq!(ix.oldest_waiting_terms(), Some(at(10)));
    assert_eq!(ix.sparse_models(), vec![MODEL_SPARSE_EN_1]);
    assert!(!ix.has_dense_fields(), "a sparse field is no dense one");
    ix.apply_terms([
        delivered(1, 10, &[("10", 1.5), ("20", 0.5)]),
        delivered(2, 10, &[("20", 2.0)]),
    ]);
    assert_eq!(ix.waiting_terms(), vec![(vec![3], at(10))]);
    // A version noted apart from its apply waits as one applied with its version.
    ix.note_version(&[3], at(15), Some(&doc(3, "gato")));
    assert_eq!(ix.waiting_terms(), vec![(vec![3], at(15))]);
    ix.note_version(&[3], at(10), Some(&doc(3, "gato perro")));
    assert_eq!(ix.terms_of(&[1], TERMS), Some(terms(&[("10", 1.5), ("20", 0.5)]).as_slice()));
    // Terms of a version the index no longer holds are left out; a new version waits for its own.
    ix.apply_versions([(vec![1], at(20), Some(doc(1, "raton")))]).expect("applied");
    assert_eq!(ix.terms_of(&[1], TERMS), None);
    ix.apply_terms([delivered(1, 10, &[("30", 9.0)])]);
    assert_eq!(ix.terms_of(&[1], TERMS), None);
    ix.apply_terms([delivered(1, 20, &[("30", 1.0)])]);
    assert_eq!(ix.terms_of(&[1], TERMS), Some(terms(&[("30", 1.0)]).as_slice()));
    // A deletion takes its terms and waits for nothing; a version without text waits for nothing either.
    ix.apply_versions([(vec![2], at(30), None), (vec![3], at(30), Some(Document::new()))])
        .expect("applied");
    assert_eq!(ix.terms_of(&[2], TERMS), None);
    assert!(ix.waiting_terms().is_empty());
}

/// The leader expands the text of each sparse field with text, in the order the definition names them; the
/// position of each is the ordinal of its passage.
#[test]
fn the_leader_expands_the_text_of_each_sparse_field_with_text() {
    let def = definition();
    assert_eq!(sparse_texts(&def, &doc(1, "gato perro")), vec!["gato perro".to_owned()]);
    assert!(sparse_texts(&def, &Document::new().with("_id", 2)).is_empty(), "no text");
    assert!(sparse_texts(&def, &Document::new().with("body", 7)).is_empty(), "not a text");
}

#[test]
fn the_sparse_operator_scores_the_query_weights_by_the_impacts_of_each_document() {
    let ix = indexed();
    // 2 × 1.5 + 1 × 0.5 for the first; 1 × 2 for the second; the third has no terms.
    let spec = sparse(&[("10", 2.0), ("20", 1.0)]);
    assert_eq!(ranked(&ix, &spec), vec![(1, 3.5), (2, 2.0)]);
    // A term no document has adds nothing; a query of such terms finds nothing.
    assert_eq!(ranked(&ix, &sparse(&[("20", 1.0), ("99", 5.0)])), vec![(2, 2.0), (1, 0.5)]);
    assert!(ranked(&ix, &sparse(&[("99", 5.0)])).is_empty());
    // With a limit, the best ones, as without it.
    let top: Vec<(u8, f32)> =
        ix.rank(&spec, Some(1)).expect("ranked").iter().map(|f| (f.key[0], f.score)).collect();
    assert_eq!(top, vec![(1, 3.5)]);
    // Inside a compound, like any operator.
    let compound = Document::new()
        .with("compound", Document::new().with("should", Value::Array(vec![spec.into()])));
    assert_eq!(ranked(&ix, &compound), vec![(1, 3.5), (2, 2.0)]);
}

#[test]
fn the_sparse_operator_takes_the_text_once_the_coordinator_resolved_its_weights() {
    let ix = indexed();
    let def = definition();
    let text = Document::new()
        .with("sparse", Document::new().with("path", TERMS).with("query", "gato perro"));
    // The coordinator reads the text with the field it expands, then puts the weights in its place.
    let found = sparse_queries(&def, &text);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].text, "gato perro");
    assert_eq!(found[0].field.model, MODEL_SPARSE_EN_1);
    let resolved = with_query_weights(&def, &text, &[terms(&[("10", 2.0), ("20", 1.0)])]);
    assert_eq!(ranked(&ix, &resolved), vec![(1, 3.5), (2, 2.0)]);
    // A text no coordinator resolved, a path that is not a sparse field or no path at all are refused.
    assert!(ix.rank(&text, None).is_err());
    let body = Document::new()
        .with("sparse", Document::new().with("path", "body").with("weights", Document::new()));
    assert!(ix.rank(&body, None).is_err());
    let pathless = Document::new().with("sparse", Document::new().with("query", "gato"));
    assert!(ix.rank(&pathless, None).is_err());
}

/// The coordinator finds the texts inside compounds and lists, in order, and leaves alone an operator that already
/// has its weights, one over a field that is not sparse and one past the weights it was given.
#[test]
fn the_coordinator_reads_every_text_in_order_and_leaves_the_rest() {
    let def = definition();
    let text = |q: &str| {
        Value::Document(
            Document::new().with("sparse", Document::new().with("path", TERMS).with("query", q)),
        )
    };
    let given = Document::new()
        .with("sparse", Document::new().with("path", TERMS).with("weights", Document::new()));
    let other =
        Document::new().with("sparse", Document::new().with("path", "body").with("query", "gato"));
    let should =
        Value::Array(vec![text("uno"), given.clone().into(), other.clone().into(), text("dos")]);
    let spec = Document::new().with("compound", Document::new().with("should", should));
    let found: Vec<String> = sparse_queries(&def, &spec).into_iter().map(|q| q.text).collect();
    assert_eq!(found, vec!["uno".to_owned(), "dos".to_owned()]);
    // One set of weights: the first text takes it, the second stays as given.
    let resolved = with_query_weights(&def, &spec, &[terms(&[("10", 2.0)])]);
    let weights = Document::new().with("10", 2.0);
    let want = Value::Array(vec![
        Value::Document(
            Document::new()
                .with("sparse", Document::new().with("path", TERMS).with("weights", weights)),
        ),
        given.into(),
        other.into(),
        text("dos"),
    ]);
    assert_eq!(resolved, Document::new().with("compound", Document::new().with("should", want)));
}

/// The options of the operator are checked by name and type; weights not above 0 add nothing.
#[test]
fn the_sparse_operator_checks_its_options() {
    let ix = indexed();
    let refused =
        |op: Document| ix.rank(&Document::new().with("sparse", op), None).expect_err("refused").0;
    let base = || Document::new().with("path", TERMS);
    assert!(refused(base().with("foo", 1)).contains("unrecognized field \"foo\""));
    assert!(refused(Document::new().with("path", 7)).contains("must be a string"));
    assert!(refused(base().with("weights", 1)).contains("must be a document"));
    let text = Document::new().with("10", "a");
    assert!(refused(base().with("weights", text)).contains("must be a document of numbers"));
    assert!(refused(base()).contains("query"), "neither a query nor weights");
    // Int32, Int64 and Double weights; a zero or negative weight leaves its term out.
    let mixed = Document::new().with("10", 2).with("20", 1_i64).with("30", 0.0).with("40", -1.0);
    let spec = Document::new().with("sparse", base().with("weights", mixed));
    assert_eq!(ranked(&ix, &spec), vec![(1, 3.5), (2, 2.0)]);
}

#[test]
fn the_terms_go_with_their_documents_through_a_split_and_a_dump() {
    let mut ix = indexed();
    let spec = sparse(&[("10", 2.0), ("20", 1.0)]);
    let before = ranked(&ix, &spec);
    ix.reshape(&[(Vec::new(), vec![2]), (vec![2], Vec::new())]).expect("split");
    assert_eq!(ix.segments(), 2);
    assert_eq!(ranked(&ix, &spec), before);
    let files = ix.dump(at(10));
    let loaded = Indexer::load(definition(), &files).expect("loaded");
    assert_eq!(ranked(&loaded, &spec), before);
    assert_eq!(loaded.terms_of(&[2], TERMS), Some(terms(&[("20", 2.0)]).as_slice()));
}
