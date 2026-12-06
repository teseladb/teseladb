//! 026 T340 (FR-092): oversampling and rescoring of a quantized field, declared in the definition
//! and per query. The graph ranks `numCandidates` times the oversampling with the quantized vectors
//! and the second pass scores them again with the whole vector the segment keeps; with
//! `rescore: false` the results keep the score of the quantized vectors.

use teseladb_bson::{Document, Value};

use super::super::*;
use super::{err, floats, set, spec};
use crate::definition::graph::{OVERSAMPLING, RESCORE};
use crate::segment::hnsw::{Hnsw, Rerank};
use crate::vector::{Quantization, Similarity};
use crate::vector_indexer::VectorIndexer;

/// A `vectorSearch` definition of `v` (3 dimensions, `euclidean`) with `quantization` and `extra`.
fn definition(quantization: &str, extra: impl FnOnce(Document) -> Document) -> VectorDefinition {
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean")
        .with("quantization", quantization);
    let fields = Value::Array(vec![Value::Document(extra(vector))]);
    VectorDefinition::parse(&Document::new().with("fields", fields)).expect("valid")
}

/// An index of `def` over `vectors`, document `i` with `_id` `i`.
fn index(def: VectorDefinition, vectors: &[[f64; 3]]) -> VectorIndexer {
    let mut ix = VectorIndexer::new(def);
    let changes = vectors.iter().enumerate().map(|(i, v)| {
        let doc = Document::new().with("_id", i as i32).with("v", floats(v));
        ((i as u32).to_be_bytes().to_vec(), Some(doc))
    });
    ix.apply(changes);
    ix
}

/// An approximate query of `vector` for one document among `candidates`, changed by `edit`.
fn query(vector: &[f64], candidates: i32, edit: impl FnOnce(&mut Document)) -> VectorQuery {
    let mut d = Document::new()
        .with("index", "ve")
        .with("path", "v")
        .with("queryVector", floats(vector))
        .with("numCandidates", candidates)
        .with("limit", 1);
    edit(&mut d);
    VectorQuery::parse(&d).expect("valid")
}

/// `(_id, score)` of what `q` finds.
fn found(ix: &VectorIndexer, q: &VectorQuery) -> Vec<(i32, f32)> {
    let id = |d: &Document| match d.get("_id") {
        Some(Value::Int32(n)) => *n,
        other => panic!("{other:?}"),
    };
    ix.search(q).expect("runs").iter().map(|f| (id(&f.doc), f.score)).collect()
}

/// Twenty vectors of positive components: their sign bits are all alike, and only the second
/// pass with the whole vector tells them apart.
fn alike() -> Vec<[f64; 3]> {
    (0..20).map(|i| [0.1 + f64::from(i) * 0.04, 0.5, 0.9 - f64::from(i) * 0.03]).collect()
}

#[test]
fn the_query_reads_oversampling_and_rescore_within_their_bounds() {
    let q = VectorQuery::parse(&spec(|d| {
        d.push(OVERSAMPLING, 3);
        d.push(RESCORE, false);
    }))
    .expect("valid");
    assert_eq!((q.oversampling, q.rescore), (Some(3), Some(false)));
    let plain = VectorQuery::parse(&spec(|_| {})).expect("valid");
    assert_eq!((plain.oversampling, plain.rescore), (None, None));
    for n in [0, 21] {
        assert_eq!(
            err(spec(|d| set(d, OVERSAMPLING, n))),
            format!("\"{OVERSAMPLING}\" must be within bounds [1..20]")
        );
    }
    assert_eq!(
        err(spec(|d| set(d, OVERSAMPLING, 2.5))),
        format!("\"{OVERSAMPLING}\" must be an integer")
    );
    assert_eq!(err(spec(|d| set(d, RESCORE, 1))), format!("\"{RESCORE}\" must be a boolean"));
    // An exact search scores every vector whole: neither option has a meaning there.
    let exact = |d: &mut Document| {
        d.remove("numCandidates");
        d.push("exact", true);
    };
    for option in [OVERSAMPLING, RESCORE] {
        let value = if option == RESCORE { Value::Boolean(true) } else { Value::Int32(2) };
        assert_eq!(
            err(spec(|d| {
                exact(d);
                set(d, option, value);
            })),
            format!("\"{option}\" must be omitted when \"exact\" is set to true")
        );
    }
}

#[test]
fn a_query_over_a_field_without_quantized_vectors_refuses_them() {
    let def = super::definition();
    for option in [OVERSAMPLING, RESCORE] {
        let value = if option == RESCORE { Value::Boolean(false) } else { Value::Int32(2) };
        let q = VectorQuery::parse(&spec(|d| set(d, option, value))).expect("valid");
        assert_eq!(
            q.check(&def).expect_err("refused").0,
            format!("\"{option}\" needs a field with \"quantization\" \"scalar\" or \"binary\"")
        );
    }
}

#[test]
fn the_defaults_of_011_hold_without_declaring_them() {
    assert_eq!(Rerank::defaults(Quantization::Binary), Rerank { oversampling: 8, rescore: true });
    assert_eq!(Rerank::defaults(Quantization::Scalar), Rerank { oversampling: 1, rescore: true });
    assert_eq!(Rerank::defaults(Quantization::None), Rerank { oversampling: 1, rescore: true });
    // The graph ranks `numCandidates` times the oversampling.
    let vectors: Vec<Option<Vec<f32>>> = (0..60)
        .map(|i| Some(vec![i as f32 % 7.0 - 3.0, (i * i) as f32 % 11.0 - 5.0, 1.0]))
        .collect();
    let binary = Hnsw::build(3, Similarity::Euclidean, Quantization::Binary, 16, vectors.clone());
    let q = [1.0, -2.0, 0.5];
    assert_eq!(binary.candidates(&q, 2, |_| true).len(), 16);
    let three = Rerank { oversampling: 3, rescore: true };
    assert_eq!(binary.candidates_with(&q, 2, |_| true, three).len(), 6);
    let scalar = Hnsw::build(3, Similarity::Euclidean, Quantization::Scalar, 16, vectors);
    assert_eq!(scalar.candidates(&q, 2, |_| true).len(), 2);
    assert_eq!(scalar.candidates_with(&q, 2, |_| true, three).len(), 6);
}

#[test]
fn oversampling_reaches_the_nearest_document_the_sign_bits_hide() {
    let vectors = alike();
    let target = 13;
    let q = vectors[target];
    let want = (target as i32, 1.0);
    // Declared in the definition: every document is a candidate and the second pass finds it.
    let wide = index(definition("binary", |f| f.with(OVERSAMPLING, 20)), &vectors);
    assert_eq!(found(&wide, &query(&q, 1, |_| {})), vec![want]);
    // Per query, over a definition that declares one.
    let narrow = index(definition("binary", |f| f.with(OVERSAMPLING, 1)), &vectors);
    assert_eq!(found(&narrow, &query(&q, 1, |d| d.push(OVERSAMPLING, 20))), vec![want]);
    // One candidate among twenty alike: the graph's first is not the nearest.
    assert_ne!(found(&narrow, &query(&q, 1, |_| {})), vec![want]);
}

#[test]
fn without_rescoring_the_results_keep_the_score_of_the_quantized_vectors() {
    let vectors = [[0.5, -0.5, 0.5], [-0.4, 0.3, -0.2]];
    let q = [0.9, -0.2, 0.1];
    let whole = Similarity::Euclidean.score(&[0.5, -0.5, 0.5], &[0.9, -0.2, 0.1]);
    // The sign bits of document 0 and of the query are the same: its quantized score is 1.
    let quantized = 1.0;
    for (declared, asked, want) in [
        (None, None, whole),
        (Some(false), None, quantized),
        (Some(false), Some(true), whole),
        (Some(true), Some(false), quantized),
        (None, Some(false), quantized),
    ] {
        let def = definition("binary", |f| match declared {
            Some(r) => f.with(RESCORE, r),
            None => f,
        });
        let ix = index(def, &vectors);
        let q = query(&q, 2, |d| {
            if let Some(r) = asked {
                d.push(RESCORE, r);
            }
        });
        let got = found(&ix, &q);
        // A build with the `rabitq` feature scores without rescore with RaBitQ's estimate (026 T343).
        match crate::vector::BINARY_BUILDS == crate::vector::Quantization::Rabitq && want != whole {
            true => {
                assert_eq!(got.first().map(|g| g.0), Some(0), "{declared:?} {asked:?}");
                assert_ne!(got[0].1, whole, "{declared:?} {asked:?}");
            }
            false => assert_eq!(got, vec![(0, want)], "{declared:?} {asked:?}"),
        }
    }
    // The scalar quantization's own score, on the field's range of 255 steps, is not the whole one.
    let ix = index(
        definition("scalar", |f| f.with(RESCORE, false)),
        &[[0.0, 0.0, 0.0], [0.3, 0.7, 1.0]],
    );
    let got = found(&ix, &query(&[0.31, 0.69, 1.0], 2, |_| {}));
    let whole = Similarity::Euclidean.score(&[0.3, 0.7, 1.0], &[0.31, 0.69, 1.0]);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, 1);
    assert_ne!(got[0].1, whole);
}
