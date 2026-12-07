//! How a vector field of a definition is searched (026 FR-074, FR-077, `contracts/embed-index.md`):
//! `indexingMethod`, `hnsw` (a graph, the default) or `flat` (every vector compared), and
//! `hnswOptions` with `maxEdges` (the neighbours of each node, 16 to 64, 16 when absent) and
//! `numEdgeCandidates` (the candidates weighed when a node is linked, 100 to 3,200, 100 when
//! absent), as the reference documents them. As extensions of a field with quantized vectors (026
//! FR-092), `oversampling` (1 to 20) and `rescore`: how many times `numCandidates` the graph ranks
//! with the quantized vectors, and whether the candidates are scored again with the whole vector.
//! As an extension of an `autoEmbed` field whose model has Matryoshka dimensions (026 FR-093),
//! `candidateDimensions`: one of them below `numDimensions`, the components the graph compares.

use std::ops::RangeInclusive;

use teseladb_bson::{Document, Value};

use super::fields::int32;
use super::{DefinitionError, bool_of, int_of, join, one_of, unrecognized};

/// The option naming the method.
pub const INDEXING_METHOD: &str = "indexingMethod";
/// The option of the graph's parameters.
pub const HNSW_OPTIONS: &str = "hnswOptions";
/// `hnswOptions.maxEdges`.
pub const MAX_EDGES: &str = "maxEdges";
/// `hnswOptions.numEdgeCandidates`.
pub const NUM_EDGE_CANDIDATES: &str = "numEdgeCandidates";
/// The method of a graph.
pub const METHOD_HNSW: &str = "hnsw";
/// The method that compares every vector.
pub const METHOD_FLAT: &str = "flat";
/// The methods, in the order the messages list them.
pub const METHODS: [&str; 2] = [METHOD_FLAT, METHOD_HNSW];
/// `maxEdges` when absent.
pub const DEFAULT_MAX_EDGES: i64 = 16;
/// The values `maxEdges` takes.
pub const MAX_EDGES_RANGE: RangeInclusive<i64> = 16..=64;
/// `numEdgeCandidates` when absent.
pub const DEFAULT_NUM_EDGE_CANDIDATES: i64 = 100;
/// The values `numEdgeCandidates` takes.
pub const NUM_EDGE_CANDIDATES_RANGE: RangeInclusive<i64> = 100..=3200;
/// How many times `numCandidates` the graph ranks with the quantized vectors (026 FR-092).
pub const OVERSAMPLING: &str = "oversampling";
/// Whether the candidates are scored again with the whole vector (026 FR-092).
pub const RESCORE: &str = "rescore";
/// The values `oversampling` takes.
pub const OVERSAMPLING_RANGE: RangeInclusive<i64> = 1..=20;
/// Why `oversampling` or `rescore` is refused on a field whose vectors are kept whole.
pub const QUANTIZED_ONLY: &str = "can only be set with \"quantization\" \"scalar\" or \"binary\"";
/// The Matryoshka dimension the graph of an `autoEmbed` field takes its candidates with, before the
/// second pass scores them with all of `numDimensions` (026 FR-093).
pub const CANDIDATE_DIMENSIONS: &str = "candidateDimensions";

/// How the vectors of a field are searched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IndexingMethod {
    /// A graph of the vectors (`hnsw`).
    #[default]
    Hnsw,
    /// No graph: every vector is compared with the query (`flat`).
    Flat,
}

impl IndexingMethod {
    /// Its name in a definition.
    pub fn name(self) -> &'static str {
        match self {
            IndexingMethod::Hnsw => METHOD_HNSW,
            IndexingMethod::Flat => METHOD_FLAT,
        }
    }

    fn from_name(name: &str) -> IndexingMethod {
        if name == METHOD_FLAT { IndexingMethod::Flat } else { IndexingMethod::Hnsw }
    }
}

/// `hnswOptions`, each with its value or its default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HnswOptions {
    /// `maxEdges`.
    pub max_edges: i64,
    /// `numEdgeCandidates`.
    pub num_edge_candidates: i64,
}

impl Default for HnswOptions {
    fn default() -> HnswOptions {
        HnswOptions {
            max_edges: DEFAULT_MAX_EDGES,
            num_edge_candidates: DEFAULT_NUM_EDGE_CANDIDATES,
        }
    }
}

/// `indexingMethod` and `hnswOptions` of a vector field, as given: a definition shows only what it
/// was given, with both graph options once it gives `hnswOptions`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GraphOptions {
    /// `indexingMethod`, when given.
    pub method: Option<IndexingMethod>,
    /// `hnswOptions`, when given.
    pub hnsw: Option<HnswOptions>,
    /// `oversampling`, when given (026 FR-092).
    pub oversampling: Option<i64>,
    /// `rescore`, when given (026 FR-092).
    pub rescore: Option<bool>,
    /// `candidateDimensions`, when given (026 FR-093): only an `autoEmbed` field takes it.
    pub candidate_dimensions: Option<i64>,
}

/// A whole number option of `d` at `at` within `range`, or `default`.
fn bounded(
    d: &Document,
    at: &str,
    field: &str,
    (range, default): (RangeInclusive<i64>, i64),
) -> Result<i64, DefinitionError> {
    let Some(n) = int_of(d, at, field)? else { return Ok(default) };
    if range.contains(&n) {
        return Ok(n);
    }
    let what = format!("must be within bounds [{}..{}]", range.start(), range.end());
    Err(DefinitionError::shape(&join(at, field), what))
}

impl GraphOptions {
    /// The options of field `d` at `at`.
    pub(crate) fn parse(d: &Document, at: &str) -> Result<GraphOptions, DefinitionError> {
        let method = one_of(d, at, INDEXING_METHOD, &METHODS)?.map(IndexingMethod::from_name);
        let hnsw = match d.get(HNSW_OPTIONS) {
            None => None,
            Some(Value::Document(o)) => Some(HnswOptions::parse(o, &join(at, HNSW_OPTIONS))?),
            Some(_) => {
                return Err(DefinitionError::shape(&join(at, HNSW_OPTIONS), "must be a document"));
            }
        };
        if hnsw.is_some() && method == Some(IndexingMethod::Flat) {
            // The reference search server's words (1.70.6, 026 T203).
            let what = format!(
                "{HNSW_OPTIONS} is only supported with \"{INDEXING_METHOD}: {METHOD_HNSW}\"."
            );
            return Err(DefinitionError::shape(at, what));
        }
        // `oversampling` and `rescore` are TeselaDB's own options (DV-126): their errors are `BadValue`.
        let oversampling = match d.get(OVERSAMPLING) {
            None => None,
            Some(_) => Some(
                bounded(d, at, OVERSAMPLING, (OVERSAMPLING_RANGE, 1))
                    .map_err(DefinitionError::of_extension)?,
            ),
        };
        let rescore = bool_of(d, at, RESCORE).map_err(DefinitionError::of_extension)?;
        let candidate_dimensions = int_of(d, at, CANDIDATE_DIMENSIONS)?;
        Ok(GraphOptions { method, hnsw, oversampling, rescore, candidate_dimensions })
    }

    /// Refuses `oversampling` and `rescore` on field `at` when its vectors are not `quantized`
    /// (026 FR-092): without a quantization the graph already ranks with the whole vectors.
    pub(crate) fn check_rescoring(&self, at: &str, quantized: bool) -> Result<(), DefinitionError> {
        let given =
            [(OVERSAMPLING, self.oversampling.is_some()), (RESCORE, self.rescore.is_some())];
        match given.iter().find(|(_, set)| *set) {
            Some((name, _)) if !quantized => {
                Err(DefinitionError::extension(&join(at, name), QUANTIZED_ONLY))
            }
            _ => Ok(()),
        }
    }

    /// The method, `hnsw` when absent.
    pub fn method(&self) -> IndexingMethod {
        self.method.unwrap_or_default()
    }

    /// The graph's options, their defaults when absent.
    pub fn hnsw_options(&self) -> HnswOptions {
        self.hnsw.unwrap_or_default()
    }

    /// Adds the options given to field `d` as the definition shows it.
    pub(crate) fn push_to(&self, d: &mut Document) {
        if let Some(m) = self.method {
            d.push(INDEXING_METHOD, m.name());
        }
        if let Some(h) = self.hnsw {
            let shown = Document::new()
                .with(MAX_EDGES, int32(h.max_edges))
                .with(NUM_EDGE_CANDIDATES, int32(h.num_edge_candidates));
            d.push(HNSW_OPTIONS, shown);
        }
        if let Some(n) = self.oversampling {
            d.push(OVERSAMPLING, int32(n));
        }
        if let Some(r) = self.rescore {
            d.push(RESCORE, r);
        }
        if let Some(n) = self.candidate_dimensions {
            d.push(CANDIDATE_DIMENSIONS, int32(n));
        }
    }
}

impl HnswOptions {
    fn parse(o: &Document, at: &str) -> Result<HnswOptions, DefinitionError> {
        if let Some((k, _)) = o.iter().find(|(k, _)| ![MAX_EDGES, NUM_EDGE_CANDIDATES].contains(k))
        {
            return Err(unrecognized(at, k));
        }
        Ok(HnswOptions {
            max_edges: bounded(o, at, MAX_EDGES, (MAX_EDGES_RANGE, DEFAULT_MAX_EDGES))?,
            num_edge_candidates: bounded(
                o,
                at,
                NUM_EDGE_CANDIDATES,
                (NUM_EDGE_CANDIDATES_RANGE, DEFAULT_NUM_EDGE_CANDIDATES),
            )?,
        })
    }
}
