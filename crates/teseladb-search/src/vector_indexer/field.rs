//! The vector fields of a `vectorSearch` index and the graph each has in a segment: which value of
//! a document is a vector of the field, and the similarity, quantization and graph parameters the
//! definition gives it.

use teseladb_bson::{Document, Value};
use teseladb_embed::chunk::{ChunkConfig, ChunkingSpec, DEFAULT_MAX_TOKENS, MIN_MAX_TOKENS};

use crate::definition::graph::{GraphOptions, IndexingMethod};
use crate::definition::{AutoEmbedField, Chunking};
use crate::query::search::value_at;
use crate::query::vector_search::VectorQuery;
use crate::segment::hnsw::{DEFAULT_EF_CONSTRUCTION, DEFAULT_M, GraphParams, Hnsw, Rerank};
use crate::vector::{Quantization, Similarity};

/// The BSON binary subtype of a vector.
pub(super) const VECTOR_SUBTYPE: u8 = 9;
/// The `dtype` byte of a vector of `float32`.
pub(super) const FLOAT32: u8 = 0x27;
/// The `dtype` byte of a vector of `int8`.
pub(super) const INT8: u8 = 0x03;

/// The graph of one vector field: a node per document of the segment for a `vector` field, a
/// node per passage for an automatic embedding field.
#[derive(Clone, Debug)]
pub(super) struct Graph {
    pub(super) path: String,
    pub(super) hnsw: Hnsw,
    /// The document node and the passage of each graph node.
    pub(super) owners: Vec<Owner>,
}

/// What a graph node stands for: the passage `ordinal` (bytes `start..end`) of the document
/// linked at `node`; ordinal 0 over no bytes for a `vector` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Owner {
    pub(super) node: u32,
    pub(super) ordinal: u32,
    pub(super) start: u32,
    pub(super) end: u32,
}

/// A vector field of the definition.
#[derive(Clone, Debug)]
pub(super) struct Field {
    pub(super) path: String,
    pub(super) dims: usize,
    pub(super) similarity: Similarity,
    pub(super) quantization: Quantization,
    /// The automatic embedding field whose text gives the vectors; none for a `vector` field.
    pub(super) auto: Option<AutoEmbedField>,
    /// How its text is cut into passages, when it has `chunking` (026 FR-022).
    pub(super) chunks: Option<ChunkConfig>,
    /// `maxEdges` and `numEdgeCandidates` of its `hnswOptions` (026 FR-077).
    pub(super) params: GraphParams,
    /// For a `vector` field under `nestedRoot`, the path of the elements and the field's path
    /// inside each: each element is a vector of its document (026 FR-073).
    pub(super) nested: Option<(String, String)>,
    /// The options of the definition its graph is built and searched with, `oversampling` and
    /// `rescore` among them (026 FR-092).
    pub(super) options: GraphOptions,
}

impl Field {
    /// The second pass of `query` over this field (026 FR-092): the query's `oversampling` and
    /// `rescore`, else the field's, else those of 011 for its quantization.
    pub(super) fn rerank(&self, query: &VectorQuery) -> Rerank {
        let defaults = Rerank::defaults(self.quantization);
        let declared = self.options.oversampling.and_then(|n| usize::try_from(n).ok());
        Rerank {
            oversampling: query.oversampling.or(declared).unwrap_or(defaults.oversampling),
            rescore: query.rescore.or(self.options.rescore).unwrap_or(defaults.rescore),
        }
    }
}

/// The graph parameters of `options`, a field's `hnswOptions` or their defaults.
pub(super) fn graph_params(options: &GraphOptions) -> GraphParams {
    let o = options.hnsw_options();
    GraphParams {
        max_edges: usize::try_from(o.max_edges).unwrap_or(DEFAULT_M),
        num_edge_candidates: usize::try_from(o.num_edge_candidates)
            .unwrap_or(DEFAULT_EF_CONSTRUCTION),
        flat: options.method() == IndexingMethod::Flat,
    }
}

impl Field {
    /// The vector of `doc` this field indexes, if it has a usable one; an automatic embedding
    /// field has its vectors from the embedding jobs, never from the document.
    pub(super) fn vector(&self, doc: &Document) -> Option<Vec<f32>> {
        if self.auto.is_some() {
            return None;
        }
        self.usable(value_at(doc, &self.path))
    }

    /// The vector of `value`, if it is one this field takes.
    pub(super) fn usable(&self, value: Option<&Value>) -> Option<Vec<f32>> {
        let v = value.and_then(vector_of)?;
        Some(v).filter(|v| v.len() == self.dims && v.iter().all(|x| x.is_finite()))
    }

    /// The vector of each nested element of `doc`, by ordinal (026 FR-073): the elements of the
    /// array at the root, or the one document there.
    pub(super) fn nested_vectors(&self, doc: &Document) -> Vec<(u32, Option<Vec<f32>>)> {
        let Some((root, sub)) = &self.nested else { return Vec::new() };
        let elements: Vec<&Value> = match value_at(doc, root) {
            Some(Value::Array(items)) => items.iter().collect(),
            Some(v @ Value::Document(_)) => vec![v],
            _ => Vec::new(),
        };
        elements
            .into_iter()
            .enumerate()
            .map(|(i, e)| {
                let v = match e {
                    Value::Document(d) => self.usable(value_at(d, sub)),
                    _ => None,
                };
                (u32::try_from(i).unwrap_or(u32::MAX), v)
            })
            .collect()
    }

    /// An `autoEmbed` or `text` field with its dimensions known: its graph is over its path.
    pub(super) fn auto(f: &AutoEmbedField) -> Option<Field> {
        let dims = usize::try_from(f.dimensions?).ok()?;
        let (similarity, quantization) = auto_space(f);
        let (path, auto) = (f.source.clone(), Some(f.clone()));
        let chunks = f.chunking.as_ref().and_then(chunk_config);
        let (params, options) = (graph_params(&f.graph), f.graph);
        Some(Field {
            path,
            dims,
            similarity,
            quantization,
            auto,
            chunks,
            params,
            nested: None,
            options,
        })
    }

    pub(super) fn graph(&self, vectors: Vec<Option<Vec<f32>>>, owners: Vec<Owner>) -> Graph {
        let space = (self.similarity, self.quantization);
        let hnsw = Hnsw::build_prefixed(self.dims, space, self.params, self.prefix(), vectors);
        Graph { path: self.path.clone(), hnsw, owners }
    }

    /// With `candidateDimensions`, the first components the graph compares (026 FR-093).
    fn prefix(&self) -> Option<usize> {
        self.options.candidate_dimensions.and_then(|n| usize::try_from(n).ok())
    }

    /// The first components its graph compares, when fewer than all (026 FR-093): what the segment file keeps with
    /// the graph.
    pub(super) fn candidate_dims(&self) -> Option<usize> {
        self.prefix().filter(|&p| p > 0 && p < self.dims)
    }

    /// Whether `g` is a graph [`Field::graph`] could have built over `vectors`: the same vectors, dimensions,
    /// similarity, quantization, parameters and `candidateDimensions`, so that a segment takes it instead of linking
    /// them again.
    pub(super) fn fits(&self, g: &Hnsw, vectors: &[Option<Vec<f32>>]) -> bool {
        g.vectors() == vectors
            && g.params() == self.params
            && (g.dims(), g.similarity(), g.quantization())
                == (self.dims, self.similarity, self.quantization)
            && g.candidate_dims() == self.candidate_dims()
    }
}

/// The chunker's configuration of a stored `chunking`, whose values the definition already
/// checked against the model; none when they no longer check.
pub(crate) fn chunk_config(c: &Chunking) -> Option<ChunkConfig> {
    let max = c.max_tokens.and_then(|n| usize::try_from(n).ok());
    let spec = ChunkingSpec {
        strategy: c.strategy,
        max_tokens: c.max_tokens,
        overlap_tokens: c.overlap_tokens,
        format: c.format,
    };
    spec.resolve(Some(max.unwrap_or(DEFAULT_MAX_TOKENS).max(MIN_MAX_TOKENS))).ok()
}

/// The vector of a value, if it is one.
pub(super) fn vector_of(v: &Value) -> Option<Vec<f32>> {
    match v {
        Value::Array(items) => items
            .iter()
            .map(|x| match x {
                Value::Int32(n) => Some(*n as f32),
                Value::Int64(n) => Some(*n as f32),
                Value::Double(d) => Some(*d as f32),
                _ => None,
            })
            .collect(),
        Value::Binary { subtype: VECTOR_SUBTYPE, bytes } => match bytes.as_slice() {
            [FLOAT32, 0, rest @ ..] if rest.len() % 4 == 0 => {
                Some(rest.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
            }
            [INT8, 0, rest @ ..] => Some(rest.iter().map(|b| f32::from(*b as i8)).collect()),
            _ => None,
        },
        _ => None,
    }
}

/// The parameters of a vector field of the definition.
pub(super) fn space(similarity: &str, quantization: Option<&str>) -> (Similarity, Quantization) {
    (
        Similarity::by_name(similarity).unwrap_or(Similarity::Euclidean),
        match quantization.and_then(Quantization::by_name) {
            Some(Quantization::Binary) => crate::vector::BINARY_BUILDS,
            q => q.unwrap_or(Quantization::None),
        },
    )
}

/// The similarity and quantization of the vectors of automatic embedding field `f`, its own or
/// those its quantization implies.
pub(crate) fn auto_space(f: &AutoEmbedField) -> (Similarity, Quantization) {
    let quantization = f.quantization.unwrap_or(crate::definition::Quantization::Float);
    let similarity = f.similarity.as_deref().unwrap_or(quantization.default_similarity());
    space(similarity, Some(auto_quantization(quantization)))
}

/// The segment's name of the quantization of an automatic embedding field: `float` keeps the
/// whole vector, and both binary forms keep one bit a dimension with the whole vector beside it.
pub(super) fn auto_quantization(q: crate::definition::Quantization) -> &'static str {
    use crate::definition::Quantization as Q;
    match q {
        Q::Float => Quantization::None.name(),
        Q::Scalar => Quantization::Scalar.name(),
        Q::Binary | Q::BinaryNoRescore => Quantization::Binary.name(),
    }
}
