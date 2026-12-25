//! The searches of the sparse index of `embed` (026 T351, FR-095): a `search` index with an
//! `autoEmbedSparse` field over the documents' text. The searcher keeps the code's segments of the
//! index with the version of each document at its mark and the terms its range's derived writes
//! gave it, resolves the `sparse` operator's text into the weights of its tokens as the coordinator
//! does, and ranks with the operator.

use teseladb_bson::Document;
use teseladb_hlc::Hlc;
use teseladb_search::definition::{
    CatalogModel, Definition, EmbedContext, ModelKind, ModelLevel, ModelState,
    TYPE_AUTO_EMBED_SPARSE,
};
use teseladb_search::indexer::{DerivedTerms, Indexer, TermsPassage};
use teseladb_search::query::search::with_query_weights;

use super::graph::{MAX_QUERY_TOKENS, Models, SPARSE_MODEL};
use crate::checkers::embed::graph::VOCABULARY;

/// The field of the documents with the text.
const TEXT: &str = "t";
/// The `autoEmbedSparse` field over it.
const TERMS: &str = "s";

/// A document a sparse search read at its mark: key, version, text and the terms of its version.
pub(crate) type Read = (Vec<u8>, Hlc, String, Vec<(String, f32)>);

/// The index's definition: the text and its `autoEmbedSparse` field with the sparse model.
fn definition() -> Definition {
    let models = [CatalogModel {
        name: SPARSE_MODEL.to_owned(),
        level: ModelLevel::Encoder,
        kind: ModelKind::Sparse,
        state: ModelState::Ready,
        dimensions: VOCABULARY as i64,
        matryoshka_dimensions: Vec::new(),
        max_tokens: Some(MAX_QUERY_TOKENS),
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
        .with("model", SPARSE_MODEL)
        .with("sourceField", TEXT);
    let fields =
        Document::new().with(TEXT, Document::new().with("type", "string")).with(TERMS, field);
    let def = Document::new()
        .with("mappings", Document::new().with("dynamic", false).with("fields", fields));
    Definition::parse_with(&def, &ctx).expect("a valid definition")
}

/// The document the index holds for `text`.
fn document(text: &str) -> Document {
    Document::new().with(TEXT, text)
}

/// What the `sparse` operator gives for `query` over `docs`, in its order, with the bits of each
/// score: the segments hold each version with its terms, and the coordinator weighs the query's
/// tokens with the model's table.
pub(crate) fn rank(docs: &[Read], query: &str) -> Vec<(Vec<u8>, u32)> {
    let def = definition();
    let mut ix = Indexer::new(def.clone());
    let versions = docs.iter().map(|(k, v, t, _)| (k.clone(), *v, Some(document(t))));
    ix.apply_versions(versions).expect("the documents index");
    ix.apply_terms(docs.iter().map(|(k, v, _, terms)| DerivedTerms {
        key: k.clone(),
        version: *v,
        passages: vec![TermsPassage { ordinal: 0, terms: terms.clone() }],
    }));
    let spec =
        Document::new().with("sparse", Document::new().with("path", TERMS).with("query", query));
    let weights = Models::get().query_weights(query);
    let resolved = with_query_weights(&def, &spec, &[weights]);
    let found = ix.rank(&resolved, None).expect("a valid sparse operator");
    found.into_iter().map(|f| (f.key, f.score.to_bits())).collect()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::checkers::embed::sparse::{oracle_query, oracle_score, oracle_terms};

    fn read(k: u8, text: &str) -> Read {
        (vec![1, k], Hlc { physical: 5, logical: 0 }, text.to_owned(), oracle_terms(text))
    }

    #[test]
    fn the_sparse_operator_gives_the_oracles_scores() {
        let docs = vec![read(12, "w1 rio lago"), read(28, "w2 monte"), read(44, "w3 isla")];
        let found = rank(&docs, "rio monte");
        let keys: Vec<u8> = found.iter().map(|(k, _)| k[1]).collect();
        let q = oracle_query("rio monte");
        let score = |t: &str| oracle_score(&q, &oracle_terms(t)).expect("a term").to_bits();
        assert_eq!(keys.len(), 2, "the third has no term of the query: {found:?}");
        assert!(found.contains(&(vec![1, 12], score("w1 rio lago"))), "{found:?}");
        assert!(found.contains(&(vec![1, 28], score("w2 monte"))), "{found:?}");
    }
}
