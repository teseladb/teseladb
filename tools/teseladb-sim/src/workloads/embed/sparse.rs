//! The searches of the sparse index of `embed` (026 T351, FR-095): a `search` index with an
//! `autoEmbedSparse` field over the documents' text. The searcher keeps the code's segments of the
//! index with the version of each document at its mark and the terms its range's derived writes
//! gave it, resolves the `sparse` operator's text into the weights of its tokens as the coordinator
//! does, ranks with the operator, and runs the code's `$rankFusion` of that ranking with the
//! vector search of the index of level 2 at the same mark.

use teseladb_bson::{Document, Value};
use teseladb_exec::expr::Ctx;
use teseladb_exec::pipeline::meta::SCORE;
use teseladb_exec::pipeline::search::Scored;
use teseladb_exec::pipeline::{Env, Pipeline};
use teseladb_hlc::Hlc;
use teseladb_mql::{Extensions, MqlError, NoExtensions};
use teseladb_search::definition::{
    CatalogModel, Definition, EmbedContext, ModelKind, ModelLevel, ModelState,
    TYPE_AUTO_EMBED_SPARSE,
};
use teseladb_search::indexer::{DerivedTerms, Indexer, TermsPassage};
use teseladb_search::query::search::with_query_weights;

use super::graph::{MAX_QUERY_TOKENS, Models, SPARSE_MODEL};
use crate::checkers::embed::graph::{VOCABULARY, value_bits};
use crate::checkers::embed::sparse::fusion_id;

/// The field of the documents with the text.
const TEXT: &str = "t";
/// The `autoEmbedSparse` field over it.
const TERMS: &str = "s";
/// The stage of the vector search, as the fusion's pipeline names it.
const VECTOR_SEARCH: &str = "$vectorSearch";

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

/// The document of `key` with `text`, by its `_id` of the fusion.
fn document(key: &[u8], text: &str) -> Document {
    Document::new().with("_id", fusion_id(key)).with(TEXT, text)
}

/// What the `sparse` operator gives for `query` over `docs`, in its order, with the bits of each
/// score: the segments hold each version with its terms, and the coordinator weighs the query's
/// tokens with the model's table.
pub(crate) fn rank(docs: &[Read], query: &str) -> Vec<(Vec<u8>, u32)> {
    let def = definition();
    let mut ix = Indexer::new(def.clone());
    let versions = docs.iter().map(|(k, v, t, _)| (k.clone(), *v, Some(document(k, t))));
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

/// The environment of the fusion: the two rankings as the search stages give them.
struct Rankings<'a> {
    sparse: &'a [(Vec<u8>, u32)],
    vector: &'a [(Vec<u8>, u32)],
}

impl Env for Rankings<'_> {
    fn ext(&self) -> &dyn Extensions {
        &NoExtensions
    }

    fn vars(&self) -> Option<&Document> {
        None
    }

    fn collection(&self, _: &str) -> Result<Vec<Document>, MqlError> {
        Ok(Vec::new())
    }

    fn random(&self) -> f64 {
        0.5
    }

    fn search_source(&self, stage: &str, _: &Document) -> Result<Vec<Scored>, MqlError> {
        let ranking = if stage == VECTOR_SEARCH { self.vector } else { self.sparse };
        Ok(ranking
            .iter()
            .map(|(k, s)| Scored {
                doc: Document::new().with("_id", fusion_id(k)),
                meta: [(SCORE.to_owned(), Value::Double(f64::from(f32::from_bits(*s))))]
                    .into_iter()
                    .collect(),
            })
            .collect())
    }
}

/// The pipeline `[{$rankFusion: {input: {pipelines: {sparse: [{$search}], vector:
/// [{$vectorSearch}]}}}}]`.
fn fusion(query: &str) -> Pipeline {
    let search = Document::new()
        .with("index", "sparse")
        .with("sparse", Document::new().with("path", TERMS).with("query", query));
    let vector = Document::new()
        .with("index", "vector")
        .with("path", "v")
        .with("query", Document::new().with("text", query))
        .with("numCandidates", 100)
        .with("limit", crate::checkers::embed::LIMIT as i32);
    let one = |stage: &str, spec: Document| {
        Value::Array(vec![Value::Document(Document::new().with(stage, spec))])
    };
    let pipelines = Document::new()
        .with("sparse", one("$search", search))
        .with("vector", one(VECTOR_SEARCH, vector));
    let spec = Document::new().with("input", Document::new().with("pipelines", pipelines));
    let stage = Document::new().with("$rankFusion", spec);
    let holder = Document::new().with("p", Value::Array(vec![Value::Document(stage)]));
    let bytes = holder.to_bytes().expect("a small pipeline");
    let raw = teseladb_bson::RawDoc::from_bytes(&bytes).expect("the pipeline's bytes");
    let Some(teseladb_bson::RawValue::Array(stages)) = raw.get("p") else {
        unreachable!("written above")
    };
    let stages: Vec<teseladb_bson::RawValue<'_>> = stages.iter().collect();
    Pipeline::parse_command(&stages, &Ctx::default(), true).expect("a valid $rankFusion")
}

/// What the code's `$rankFusion` gives over the `sparse` ranking and the `vector` one of `query`,
/// each document with the bits of its score.
pub(crate) fn fuse(
    query: &str,
    sparse: &[(Vec<u8>, u32)],
    vector: &[(Vec<u8>, u32)],
) -> Vec<(Vec<u8>, u64)> {
    let env = Rankings { sparse, vector };
    let (out, metas) =
        fusion(query).run_with_meta(Vec::new(), None, &env, false).expect("the fusion runs");
    let metas = metas.unwrap_or_default();
    let key_of =
        |id: i32| sparse.iter().chain(vector).map(|(k, _)| k).find(|k| fusion_id(k) == id).cloned();
    out.iter()
        .enumerate()
        .map(|(n, d)| {
            let key = match d.get("_id") {
                Some(Value::Int32(i)) => key_of(*i).unwrap_or_default(),
                other => unreachable!("the fusion keeps the input's _id: {other:?}"),
            };
            let score = match metas.get(n).and_then(|m| m.get(SCORE)) {
                Some(Value::Double(s)) => value_bits(*s),
                _ => 0,
            };
            (key, score)
        })
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::checkers::embed::sparse::{
        expected_fusion, oracle_query, oracle_score, oracle_terms,
    };

    fn read(k: u8, text: &str) -> Read {
        (vec![1, k], Hlc { physical: 5, logical: 0 }, text.to_owned(), oracle_terms(text))
    }

    #[test]
    fn the_sparse_operator_and_the_fusion_give_the_oracles_scores() {
        let docs = vec![read(12, "w1 rio lago"), read(28, "w2 monte"), read(44, "w3 isla")];
        let found = rank(&docs, "rio monte");
        let keys: Vec<u8> = found.iter().map(|(k, _)| k[1]).collect();
        let q = oracle_query("rio monte");
        let score = |t: &str| oracle_score(&q, &oracle_terms(t)).expect("a term").to_bits();
        assert_eq!(keys.len(), 2, "the third has no term of the query: {found:?}");
        assert!(found.contains(&(vec![1, 12], score("w1 rio lago"))), "{found:?}");
        assert!(found.contains(&(vec![1, 28], score("w2 monte"))), "{found:?}");
        let vector = vec![(vec![1, 44], 9), (vec![1, 28], 8)];
        assert_eq!(fuse("rio monte", &found, &vector), expected_fusion(&[&found, &vector]));
    }
}
