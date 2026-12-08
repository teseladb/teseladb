//! The HNSW graph of a vector field of a segment (FR-005, FR-017, research R4): the hierarchical
//! navigable small world graph of Malkov and Yashunin (arXiv:1603.09320, algorithms 1 to 5).
//!
//! Each document with a vector gets a level, drawn as `⌊−ln(u) · mL⌋` with `mL = 1 / ln(M)` and
//! `u` derived from the document number, so the same vectors always build the same graph (D-019:
//! every replica builds its own segments). A graph also grows one document at a time
//! ([`Hnsw::push`], algorithm 1 is already incremental): the same vectors pushed in the same order
//! build the same graph. Level 0 keeps up to `2M` neighbours per node and the
//! upper levels `M`; a node's neighbours are chosen with the heuristic of algorithm 4, and a
//! search walks greedily down the upper levels and then keeps `ef` candidates on level 0. The
//! prefilter is applied on level 0: rejected nodes are still walked but never returned. The
//! experiments of 026 FR-097 walk level 0 with the filter inside the graph ([`FilterWalk`]) and
//! search the graph kept as records of the store ([`stored`]).
//!
//! The graph compares vectors through a [`Space`]: the full vectors, or their scalar, binary or
//! RaBitQ quantization; with a quantization, the candidates are scored again on the full vectors.
//! The binary quantization and RaBitQ keep one bit per dimension packed in `u64` words and compare them with
//! population counts; with RaBitQ the walk compares a probe, the query turned by the rotation and quantized to a
//! few bits, with the codes of the nodes, and a node being linked is the probe of its own vector.
//!
//! Layout of the section payload (little-endian): `u32` dimensions, `u8` similarity, `u8`
//! quantization, `u16` M, the lowest and highest component of the scalar quantization as `f32`,
//! with RaBitQ (026 FR-094) the `u32` length and the `f32` components of its centroid,
//! `u32` documents, then per document a `u8` flag (1 when it has a vector)
//! and its components as `f32`; then the entry point (`u32`, `u32::MAX` for none), the top level,
//! and per document with a vector its level and per level the `u32` count and numbers of its
//! neighbours; last the `u16` candidates kept while building (`numEdgeCandidates`, 026 FR-077),
//! which a section written before it leaves out and then reads as [`DEFAULT_EF_CONSTRUCTION`];
//! and a `u8` of flags when one is set: 1 for a field with `indexingMethod: "flat"` (026 FR-074), whose nodes
//! have no links, and 2 when the packed codes of the binary quantization or RaBitQ follow, one per document
//! (a `u8` 1 and the code, or 0 without one; 026 FR-094), which a graph comparing every component writes and a section written before
//! them leaves out. M is `maxEdges`.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashSet;

use crate::segment::Corrupt;
use crate::vector::bits::Signs;
use crate::vector::rabitq::Rabitq;
use crate::vector::{QUANTIZATIONS, Quantization, SIMILARITIES, Scored, Similarity};

mod compact;
pub mod stored;
mod view;
mod walk;

use view::{EMPTY, Probe, View};

pub use compact::{Compaction, CompactionRun};
pub use walk::{FILTER_WALK, FilterWalk};

/// The default number of neighbours per node on the upper levels.
pub const DEFAULT_M: usize = 16;
/// How many more candidates the binary quantization scores again on the full vectors.
const BINARY_OVERSAMPLING: usize = 8;
/// The candidates kept while building, when the definition names none.
pub const DEFAULT_EF_CONSTRUCTION: usize = 100;

/// How a graph is built, from `hnswOptions` of its field (026 FR-077): `maxEdges`, the
/// neighbours of a node on the upper levels (twice as many on level 0), and `numEdgeCandidates`,
/// the candidates weighed when a node is linked; or `indexingMethod: "flat"` (026 FR-074), no
/// links at all and every vector compared ([`crate::segment::flat`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphParams {
    /// `maxEdges`.
    pub max_edges: usize,
    /// `numEdgeCandidates`.
    pub num_edge_candidates: usize,
    /// `indexingMethod: "flat"`.
    pub flat: bool,
}

impl Default for GraphParams {
    fn default() -> GraphParams {
        GraphParams {
            max_edges: DEFAULT_M,
            num_edge_candidates: DEFAULT_EF_CONSTRUCTION,
            flat: false,
        }
    }
}

/// The second pass of a search over quantized vectors (026 FR-092): the graph ranks
/// `oversampling` times the candidates asked for, and with `rescore` scores them again with the
/// whole vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rerank {
    /// How many times the candidates asked for the graph ranks.
    pub oversampling: usize,
    /// Whether the candidates are scored again with the whole vectors.
    pub rescore: bool,
}

impl Rerank {
    /// The pass of 011 for `quantization`: 8 times the candidates with `binary`, as many with
    /// the others, always scored again with the whole vectors.
    pub fn defaults(quantization: Quantization) -> Rerank {
        // RaBitQ ranks as many as the sign bits, so that the campaign compares the estimates alone (026 FR-094).
        let oversampling = match quantization {
            Quantization::Binary | Quantization::Rabitq => BINARY_OVERSAMPLING,
            Quantization::None | Quantization::Scalar => 1,
        };
        Rerank { oversampling, rescore: true }
    }
}

/// How the graph compares vectors.
#[derive(Clone, Debug)]
pub struct Space {
    similarity: Similarity,
    quantization: Quantization,
    /// Lowest and highest component, for the scalar quantization.
    range: (f32, f32),
    /// The first components the graph compares, when fewer than all (026 FR-093).
    prefix: Option<usize>,
    /// The quantizer of RaBitQ, fitted on the vectors the graph is built with.
    rabitq: Option<Rabitq>,
}

/// The lowest and highest component of `v`.
fn bounds(v: &[f32]) -> (f32, f32) {
    v.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &x| (lo.min(x), hi.max(x)))
}

impl Space {
    fn new(
        dims: usize,
        (similarity, quantization): (Similarity, Quantization),
        prefix: Option<usize>,
        vectors: &[Option<Vec<f32>>],
    ) -> Space {
        let mut range = (f32::INFINITY, f32::NEG_INFINITY);
        for (lo, hi) in vectors.iter().flatten().map(|v| bounds(v)) {
            range = (range.0.min(lo), range.1.max(hi));
        }
        if range.0 > range.1 {
            range = (0.0, 0.0);
        }
        let prefix = prefix.filter(|&p| p > 0 && p < dims);
        let mut space = Space { similarity, quantization, range, prefix, rabitq: None };
        if quantization == Quantization::Rabitq {
            let full = vectors.iter().flatten().filter(|v| v.len() == dims);
            let prepared: Vec<Vec<f32>> = full.map(|v| space.prepared(v)).collect();
            let compared = prefix.unwrap_or(dims);
            space.rabitq = Some(Rabitq::fit(compared, prepared.iter().map(Vec::as_slice)));
        }
        space
    }

    /// `v` as RaBitQ takes it: its first components with `candidateDimensions`, normalized for `cosine`, whose
    /// score is the inner product of the normalized vectors.
    fn prepared(&self, v: &[f32]) -> Vec<f32> {
        let v = &v[..self.prefix.map_or(v.len(), |p| p.min(v.len()))];
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        match self.similarity == Similarity::Cosine && norm > 0.0 {
            true => v.iter().map(|x| x / norm).collect(),
            false => v.to_vec(),
        }
    }

    /// `v` as the graph sees it: its first components with `candidateDimensions`, quantized; none with RaBitQ for
    /// a vector of other dimensions.
    fn view(&self, v: &[f32]) -> Option<View> {
        if let Some(r) = &self.rabitq {
            return r.code(&self.prepared(v)).map(View::Rabitq);
        }
        let v = &v[..self.prefix.map_or(v.len(), |p| p.min(v.len()))];
        Some(match self.quantization {
            Quantization::None | Quantization::Rabitq => View::Floats(v.to_vec()),
            Quantization::Scalar => {
                let (lo, hi) = self.range;
                let step = if hi > lo { (hi - lo) / 255.0 } else { 1.0 };
                View::Floats(
                    v.iter()
                        .map(|&x| lo + ((x.clamp(lo, hi) - lo) / step).round() * step)
                        .collect(),
                )
            }
            Quantization::Binary => View::Signs(Signs::of(v)),
        })
    }

    /// The query `q` as the walk compares it with the views: its view, or with RaBitQ its quantized rotation.
    fn probe(&self, q: &[f32]) -> Option<Probe<'static>> {
        match &self.rabitq {
            Some(r) => r.probe(&self.prepared(q)).map(Probe::Rabitq),
            None => self.view(q).map(|v| Probe::Same(Cow::Owned(v))),
        }
    }

    /// The score of a probe against a view, with RaBitQ from the estimates: what a search without `rescore`
    /// gives. The sign bits score as the `±1` vectors they stand for.
    fn view_score(&self, probe: &Probe<'_>, view: &View) -> f32 {
        let similarity = self.similarity;
        match (probe, view, &self.rabitq) {
            (Probe::Rabitq(p), View::Rabitq(c), Some(r)) => match similarity {
                Similarity::Euclidean => 1.0 / (1.0 + r.squared_distance(p, c)),
                Similarity::Cosine | Similarity::DotProduct => (1.0 + r.inner_product(p, c)) / 2.0,
            },
            (Probe::Same(a), b, _) => match (a.as_ref(), b) {
                (View::Floats(a), View::Floats(b)) => similarity.score(b, a),
                (View::Signs(a), View::Signs(b)) => {
                    similarity.score(&b.to_floats(), &a.to_floats())
                }
                _ => f32::NEG_INFINITY,
            },
            _ => f32::NEG_INFINITY,
        }
    }

    /// Whether the scalar quantization has to widen its range for `v`.
    fn outside(&self, v: &[f32]) -> bool {
        let (lo, hi) = bounds(v);
        self.quantization == Quantization::Scalar && (lo < self.range.0 || hi > self.range.1)
    }

    /// How near a probe and a view are (higher is nearer): the score of the components, minus the squared
    /// distance of the sign bits from their population count, or the estimates of RaBitQ; a view without a vector
    /// is the farthest.
    fn nearness(&self, probe: &Probe<'_>, view: &View) -> f32 {
        match (probe, view, &self.rabitq) {
            (Probe::Same(a), b, _) => match (a.as_ref(), b) {
                (View::Floats(a), View::Floats(b)) => self.similarity.score(a, b),
                (View::Signs(a), View::Signs(b)) => a.nearness(b),
                _ => f32::NEG_INFINITY,
            },
            (Probe::Rabitq(p), View::Rabitq(c), Some(r)) => match self.similarity {
                Similarity::Euclidean => -r.squared_distance(p, c),
                Similarity::Cosine | Similarity::DotProduct => r.inner_product(p, c),
            },
            _ => f32::NEG_INFINITY,
        }
    }
}

/// A candidate ordered by nearness, then by lower document number.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Near(f32, u32);

impl Eq for Near {}

impl Ord for Near {
    fn cmp(&self, other: &Near) -> Ordering {
        self.0.total_cmp(&other.0).then(other.1.cmp(&self.1))
    }
}

impl PartialOrd for Near {
    fn partial_cmp(&self, other: &Near) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The HNSW graph of one vector field.
#[derive(Clone, Debug)]
pub struct Hnsw {
    dims: usize,
    m: usize,
    ef_construction: usize,
    /// `indexingMethod: "flat"`: no node is linked and a search compares every vector.
    flat: bool,
    space: Space,
    vectors: Vec<Option<Vec<f32>>>,
    /// Per document the vector as the walk compares it: packed bits with the binary quantization and RaBitQ.
    views: Vec<Option<View>>,
    /// Per document its neighbours on each of its levels (empty without a vector).
    links: Vec<Vec<Vec<u32>>>,
    entry: Option<u32>,
    /// Documents linked into the graph since it was made: what building it cost.
    insertions: u64,
    /// Nodes the walks of those insertions compared with the document being linked.
    compared: u64,
}

/// SplitMix64 of `x`.
fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A number in `(0, 1]` derived from a document number.
fn unit(doc: u32) -> f64 {
    ((mix(u64::from(doc)) >> 11) as f64 + 1.0) / (1u64 << 53) as f64
}

/// The order in which node `node` takes candidates equally near it: a different one for each
/// node. Taking them by document number made every copy of a repeated vector prefer the same
/// first copies, and the later ones lost every link that led to them.
fn tie(node: u32, doc: u32) -> u64 {
    mix((u64::from(node) << 32) | u64::from(doc))
}

impl Hnsw {
    /// Builds the graph of `vectors` (by document number), with `m` neighbours per node.
    pub fn build(
        dims: usize,
        similarity: Similarity,
        quantization: Quantization,
        m: usize,
        vectors: Vec<Option<Vec<f32>>>,
    ) -> Hnsw {
        let params = GraphParams { max_edges: m, ..GraphParams::default() };
        Hnsw::build_with(dims, (similarity, quantization), params, vectors)
    }

    /// Builds the graph of `vectors` (by document number) with the parameters of its field's
    /// `hnswOptions` (026 FR-077).
    pub fn build_with(
        dims: usize,
        space: (Similarity, Quantization),
        params: GraphParams,
        vectors: Vec<Option<Vec<f32>>>,
    ) -> Hnsw {
        Hnsw::build_prefixed(dims, space, params, None, vectors)
    }

    /// [`Hnsw::build_with`] whose graph compares the first `prefix` components of each vector,
    /// when given: the Matryoshka dimension of `candidateDimensions` (026 FR-093). A search
    /// takes its candidates with them and, with [`Rerank::rescore`], scores them with every
    /// component.
    pub fn build_prefixed(
        dims: usize,
        (similarity, quantization): (Similarity, Quantization),
        params: GraphParams,
        prefix: Option<usize>,
        vectors: Vec<Option<Vec<f32>>>,
    ) -> Hnsw {
        let space = Space::new(dims, (similarity, quantization), prefix, &vectors);
        let mut g = Hnsw {
            dims,
            m: params.max_edges.max(2),
            ef_construction: params.num_edge_candidates.max(1),
            flat: params.flat,
            space,
            links: Vec::new(),
            vectors,
            views: Vec::new(),
            entry: None,
            insertions: 0,
            compared: 0,
        };
        g.link_all();
        g
    }

    /// An empty graph, which [`Hnsw::push`] fills.
    pub fn new(dims: usize, similarity: Similarity, quantization: Quantization, m: usize) -> Hnsw {
        Hnsw::build(dims, similarity, quantization, m, Vec::new())
    }

    /// Adds the next document, with its vector or none, and links it into the graph: its number,
    /// the number of documents before it. A vector of other dimensions or with a component that
    /// is not finite is kept but not linked, as in [`Hnsw::build`]. With the scalar quantization,
    /// a vector outside the range of the components seen so far widens the range at least to
    /// twice its width on that side and links every document again: the range only has to grow
    /// a few times, so building stays linear.
    pub fn push(&mut self, vector: Option<Vec<f32>>) -> u32 {
        let doc = self.vectors.len() as u32;
        let usable = vector.as_deref().filter(|v| self.usable(v));
        if let Some(v) = usable.filter(|v| self.space.outside(v)) {
            self.space.range = self.widened(v);
            self.vectors.push(vector);
            self.link_all();
            return doc;
        }
        let linked = usable.is_some();
        self.views.push(vector.as_deref().and_then(|v| self.space.view(v)));
        self.vectors.push(vector);
        self.links.push(Vec::new());
        if linked {
            self.insert(doc);
        }
        doc
    }

    /// The range of the scalar quantization once it takes `v`: exactly `v`'s on an empty graph;
    /// otherwise each side `v` passes moves past it by at least the current width.
    fn widened(&self, v: &[f32]) -> (f32, f32) {
        let (vlo, vhi) = bounds(v);
        let (lo, hi) = self.space.range;
        if self.entry.is_none() {
            return (vlo, vhi);
        }
        let width = hi - lo;
        (
            if vlo < lo { vlo.min(lo - width) } else { lo },
            if vhi > hi { vhi.max(hi + width) } else { hi },
        )
    }

    /// Whether `v` goes into the graph.
    fn usable(&self, v: &[f32]) -> bool {
        v.len() == self.dims && v.iter().all(|x| x.is_finite())
    }

    /// Views and links every document again, in document order.
    fn link_all(&mut self) {
        self.views =
            self.vectors.iter().map(|v| v.as_deref().and_then(|v| self.space.view(v))).collect();
        self.links = vec![Vec::new(); self.vectors.len()];
        self.entry = None;
        for doc in 0..self.vectors.len() as u32 {
            if self.vectors[doc as usize].as_deref().is_some_and(|v| self.usable(v)) {
                self.insert(doc);
            }
        }
    }

    /// An estimate of the bytes the graph takes, from its counts alone so that it costs the same with any size: each
    /// node's vector, its view as it is kept (the components compared as `f32`, or the words of packed bits with
    /// the binary quantization and RaBitQ, 026 FR-094), and the links of its bottom level, twice `m`, with the
    /// headers of their lists.
    pub fn memory_bytes(&self) -> u64 {
        const HEADER: usize = std::mem::size_of::<Vec<f32>>();
        let vector = HEADER + self.dims * std::mem::size_of::<f32>();
        let compared = self.space.prefix.unwrap_or(self.dims);
        let view = std::mem::size_of::<Option<View>>() + view::heap_bytes(&self.space, compared);
        let links = match self.flat {
            true => 0,
            false => 2 * HEADER + 2 * self.m * std::mem::size_of::<u32>(),
        };
        let bytes =
            self.vectors.len() * vector + self.views.len() * view + self.links.len() * links;
        bytes as u64
    }

    /// Documents linked into the graph since it was made or decoded, counting each time
    /// [`Hnsw::push`] links them all again: the work of building it.
    pub fn insertions(&self) -> u64 {
        self.insertions
    }

    /// Nodes the walks of those insertions compared with the documents being linked, and those a
    /// [`Hnsw::compacted`] graph compared with the nodes next to the ones it dropped: the work of
    /// building it beyond choosing the neighbours, which a document repeated many times must not make
    /// grow with the graph (026 FR-028).
    pub fn compared(&self) -> u64 {
        self.compared
    }

    /// The parameters it was built with.
    pub fn params(&self) -> GraphParams {
        GraphParams {
            max_edges: self.m,
            num_edge_candidates: self.ef_construction,
            flat: self.flat,
        }
    }

    /// The most neighbours any node has on level 0.
    pub fn widest_node(&self) -> usize {
        self.links.iter().filter_map(|levels| levels.first().map(Vec::len)).max().unwrap_or(0)
    }

    /// The highest level of the graph, that of its entry point (0 when empty).
    pub fn top_level(&self) -> usize {
        self.top()
    }

    /// The first components its graph compares, when it compares fewer than all (026 FR-093).
    pub fn candidate_dims(&self) -> Option<usize> {
        self.space.prefix
    }

    /// The dimensions.
    pub fn dims(&self) -> usize {
        self.dims
    }

    /// The similarity.
    pub fn similarity(&self) -> Similarity {
        self.space.similarity
    }

    /// The quantization.
    pub fn quantization(&self) -> Quantization {
        self.space.quantization
    }

    /// The vectors, by document number.
    pub fn vectors(&self) -> &[Option<Vec<f32>>] {
        &self.vectors
    }

    fn level_of(&self, doc: u32) -> usize {
        let ml = 1.0 / (self.m as f64).ln();
        ((-unit(doc).ln() * ml).floor() as usize).min(32)
    }

    fn view(&self, doc: u32) -> &View {
        self.views[doc as usize].as_ref().unwrap_or(&EMPTY)
    }

    /// Document `doc` as the walk compares it with the views: its view, or with RaBitQ the probe of its vector.
    fn probe_of(&self, doc: u32) -> Probe<'_> {
        let rabitq = match self.space.rabitq.is_some() {
            true => self.vectors[doc as usize].as_deref().and_then(|v| self.space.probe(v)),
            false => None,
        };
        rabitq.unwrap_or_else(|| Probe::Same(Cow::Borrowed(self.view(doc))))
    }

    fn top(&self) -> usize {
        self.entry.map_or(0, |e| self.links[e as usize].len() - 1)
    }

    /// Algorithm 1: inserts `doc`.
    fn insert(&mut self, doc: u32) {
        // Linking a whole segment takes seconds for a large one: its core runs its other tasks between two nodes
        // (F012).
        crate::pace::point();
        self.insertions += 1;
        if self.flat {
            return;
        }
        let level = self.level_of(doc);
        self.links[doc as usize] = vec![Vec::new(); level + 1];
        let Some(entry) = self.entry else {
            self.entry = Some(doc);
            return;
        };
        let q = self.probe_of(doc).into_owned();
        let mut ep = vec![entry];
        for l in (level + 1..=self.top()).rev() {
            ep = vec![self.search_layer(&q, &ep, 1, l)[0].1];
        }
        for l in (0..=level.min(self.top())).rev() {
            let found = self.search_layer(&q, &ep, self.ef_construction, l);
            let max = if l == 0 { 2 * self.m } else { self.m };
            let cands = self.with_twin_links(doc, &q, &found, l);
            let chosen = self.select(doc, &cands, self.m);
            for &n in &chosen {
                self.links[n as usize][l].push(doc);
                if self.links[n as usize][l].len() > max {
                    self.shrink(n, l, max);
                }
            }
            self.links[doc as usize][l] = chosen;
            ep = found.iter().map(|n| n.1).collect();
        }
        if level > self.top() {
            self.entry = Some(doc);
        }
    }

    /// The candidates of `doc` (seen by the walk as `q`) on level `l`: those the walk `found` and, when the nearest
    /// is a copy of `doc`, that copy's neighbours on the level, counted in [`Hnsw::compared`]. Once a vector has more
    /// copies than the walk's candidates, the walk finds only copies, since it takes a node only when strictly nearer
    /// than its worst candidate; the copy's neighbours give `doc` the other vectors that the copy leads to.
    fn with_twin_links(&mut self, doc: u32, q: &Probe<'_>, found: &[Near], l: usize) -> Vec<Near> {
        let Some(twin) = found.first().map(|n| n.1).filter(|&t| self.copies(doc, t)) else {
            return found.to_vec();
        };
        let seen: HashSet<u32> = found.iter().map(|n| n.1).chain([doc]).collect();
        let links = self.links[twin as usize].get(l).cloned().unwrap_or_default();
        let around: Vec<Near> = links
            .into_iter()
            .filter(|n| !seen.contains(n))
            .map(|n| Near(self.space.nearness(q, self.view(n)), n))
            .collect();
        self.compared += around.len() as u64;
        found.iter().copied().chain(around).collect()
    }

    /// Keeps the `max` neighbours of `n` on level `l` the heuristic chooses.
    fn shrink(&mut self, n: u32, l: usize, max: usize) {
        let q = self.probe_of(n);
        let cands: Vec<Near> = self.links[n as usize][l]
            .iter()
            .map(|&c| Near(self.space.nearness(&q, self.view(c)), c))
            .collect();
        self.links[n as usize][l] = self.select(n, &cands, max);
    }

    /// Algorithm 4: the up to `m` candidates of `node`, nearest first, each nearer to the node
    /// than to any one already chosen, then the skipped ones nearest first until there are `m`.
    /// A candidate exactly as near to a chosen one as to the node is skipped only when it is a copy
    /// of the chosen one: when a copy of the node is chosen, every other candidate is as near to it
    /// as to the node, and skipping them all left the copies of a vector held many times linked
    /// only to each other (finding F008's `$vectorSearch`).
    fn select(&self, node: u32, cands: &[Near], m: usize) -> Vec<u32> {
        let mut sorted = cands.to_vec();
        sorted.sort_by(|a, b| b.0.total_cmp(&a.0).then(tie(node, a.1).cmp(&tie(node, b.1))));
        let mut chosen: Vec<u32> = Vec::with_capacity(m);
        let mut skipped = Vec::new();
        for c in sorted {
            if chosen.len() == m {
                break;
            }
            let v = self.probe_of(c.1);
            let covered = |s: u32| {
                let near = self.space.nearness(&v, self.view(s));
                near > c.0 || (near == c.0 && self.copies(c.1, s))
            };
            if chosen.iter().any(|&s| covered(s)) {
                skipped.push(c.1);
            } else {
                chosen.push(c.1);
            }
        }
        chosen.extend(skipped.into_iter().take(m - chosen.len()));
        chosen
    }

    /// Whether documents `a` and `b` are the same vector as the walk compares them.
    fn copies(&self, a: u32, b: u32) -> bool {
        self.views[a as usize].is_some() && self.views[a as usize] == self.views[b as usize]
    }

    /// Algorithm 2 while linking: the `ef` nodes nearest to `q` on level `l` from the entry points
    /// `ep`, best first, counted in [`Hnsw::compared`].
    fn search_layer(&mut self, q: &Probe<'_>, ep: &[u32], ef: usize, l: usize) -> Vec<Near> {
        let (found, compared) =
            walk::search_layer_counted(self, q, (ep, ef, l), &|_| true, FilterWalk::Prefilter);
        self.compared += compared as u64;
        found
    }

    /// Algorithm 5: the `limit` documents nearest to `query` among `num_candidates` candidates,
    /// best first, scored on the full vectors, among those `keep` accepts.
    pub fn search(
        &self,
        query: &[f32],
        num_candidates: usize,
        limit: usize,
        keep: impl Fn(u32) -> bool,
    ) -> Vec<Scored> {
        let mut scored = self.candidates(query, num_candidates.max(limit), keep);
        scored.truncate(limit);
        scored
    }

    /// Every candidate a search for `num_candidates` finds, best first, scored on the full
    /// vectors, among those `keep` accepts: with the binary quantization, more than
    /// `num_candidates` ([`Rerank::defaults`]).
    pub fn candidates(
        &self,
        query: &[f32],
        num_candidates: usize,
        keep: impl Fn(u32) -> bool,
    ) -> Vec<Scored> {
        let rerank = Rerank::defaults(self.space.quantization);
        self.candidates_with(query, num_candidates, keep, rerank)
    }

    /// [`Hnsw::candidates`] with the second pass `rerank` (026 FR-092): the graph ranks
    /// `num_candidates` times its oversampling with the vectors as it sees them, and they are
    /// scored with the whole vectors, or, without `rescore`, with the vectors as the graph sees
    /// them.
    pub fn candidates_with(
        &self,
        query: &[f32],
        num_candidates: usize,
        keep: impl Fn(u32) -> bool,
        rerank: Rerank,
    ) -> Vec<Scored> {
        self.candidates_walk(query, num_candidates, keep, (rerank, FILTER_WALK))
    }

    /// [`Hnsw::candidates_with`] walking level 0 as `walk` says (026 FR-097): the prefilter of 011 or the filter
    /// inside the graph.
    pub fn candidates_walk(
        &self,
        query: &[f32],
        num_candidates: usize,
        keep: impl Fn(u32) -> bool,
        (rerank, walk): (Rerank, FilterWalk),
    ) -> Vec<Scored> {
        if self.flat {
            return super::flat::scan(&self.vectors, query, self.space.similarity, keep);
        }
        let Some(entry) = self.entry.filter(|_| query.len() == self.dims) else {
            return Vec::new();
        };
        // With sign bits the graph only ranks coarsely: more candidates are scored again.
        let ef = walk::ef_of(num_candidates, rerank);
        walk::rank(self, query, (entry, self.top(), ef), &keep, (rerank.rescore, walk))
    }

    /// The same graph with its nodes numbered as `order` says (`order[new]` is a node's number now), which names
    /// every node once: a segment file keeps the graph of a segment whose passages were linked in another order than
    /// the file's, without linking them again (026 FR-028, FR-035). `None` when `order` is not such a list.
    pub fn renumbered(&self, order: &[u32]) -> Option<Hnsw> {
        match order.len() == self.vectors.len() {
            true => self.compacted(order),
            false => None,
        }
    }

    /// The section payload.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(self.dims as u32).to_le_bytes());
        out.push(
            SIMILARITIES.iter().position(|(s, _)| *s == self.space.similarity).unwrap_or(0) as u8
        );
        out.push(
            QUANTIZATIONS.iter().position(|(q, _)| *q == self.space.quantization).unwrap_or(0)
                as u8,
        );
        out.extend_from_slice(&(self.m as u16).to_le_bytes());
        out.extend_from_slice(&self.space.range.0.to_le_bytes());
        out.extend_from_slice(&self.space.range.1.to_le_bytes());
        if let Some(r) = &self.space.rabitq {
            r.encode(&mut out);
        }
        out.extend_from_slice(&(self.vectors.len() as u32).to_le_bytes());
        for v in &self.vectors {
            match v {
                Some(v) => {
                    out.push(1);
                    out.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    v.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
                }
                None => out.push(0),
            }
        }
        out.extend_from_slice(&self.entry.unwrap_or(u32::MAX).to_le_bytes());
        for levels in &self.links {
            out.extend_from_slice(&(levels.len() as u32).to_le_bytes());
            for n in levels {
                out.extend_from_slice(&(n.len() as u32).to_le_bytes());
                n.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
            }
        }
        let ef = u16::try_from(self.ef_construction).unwrap_or(u16::MAX);
        out.extend_from_slice(&ef.to_le_bytes());
        let codes = view::codes_in_section(&self.space);
        let prefix = self.space.prefix;
        let flags = u8::from(self.flat) | u8::from(codes) << 1 | u8::from(prefix.is_some()) << 2;
        if flags != 0 {
            out.push(flags);
        }
        if let Some(p) = prefix {
            out.extend_from_slice(&(p as u32).to_le_bytes());
        }
        if codes {
            self.views.iter().for_each(|v| view::encode(v.as_ref(), &mut out));
        }
        out
    }

    /// Reads a section payload written by [`Hnsw::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Hnsw, Corrupt> {
        let mut r = Reader { bytes, at: 0 };
        let (dims, mut space, m) = read_head(&mut r)?;
        let docs = r.u32()? as usize;
        let mut vectors: Vec<Option<Vec<f32>>> = Vec::with_capacity(docs.min(bytes.len()));
        for _ in 0..docs {
            vectors.push(match r.u8()? {
                0 => None,
                _ => {
                    let n = r.u32()? as usize;
                    Some((0..n).map(|_| r.u32().map(f32::from_bits)).collect::<Result<_, _>>()?)
                }
            });
        }
        let entry = Some(r.u32()?).filter(|&e| e != u32::MAX && (e as usize) < docs);
        let mut links = Vec::with_capacity(docs);
        for _ in 0..docs {
            let levels = r.u32()? as usize;
            let mut doc = Vec::with_capacity(levels.min(64));
            for _ in 0..levels {
                let n = r.u32()? as usize;
                let ns: Vec<u32> = (0..n).map(|_| r.u32()).collect::<Result<_, _>>()?;
                if ns.iter().any(|&x| x as usize >= docs) {
                    return Err(BAD);
                }
                doc.push(ns);
            }
            links.push(doc);
        }
        // A section written before `numEdgeCandidates` ends with the links.
        let ef_construction = match r.at == bytes.len() {
            true => DEFAULT_EF_CONSTRUCTION,
            false => usize::from(r.u16()?),
        };
        // Then a byte of flags, when any is set: 1 for a flat field, 2 when the codes of the views follow, 4 when the
        // graph compares the first components of each vector, whose number (`candidateDimensions`, 026 FR-093)
        // follows as a `u32`. The byte is only written with a flag set: a section written before flag 4 reads as a
        // graph of every component.
        let flags = match r.at < bytes.len() {
            true => Some(r.u8()?).filter(|f| (1..=7).contains(f)).ok_or(BAD)?,
            false => 0,
        };
        let (flat, codes) = (flags & 1 == 1, flags & 2 == 2);
        if flags & 4 == 4 {
            let p = r.u32()? as usize;
            space.prefix = Some(p).filter(|&p| p > 0 && p < dims);
            if space.prefix.is_none() {
                return Err(BAD);
            }
        }
        let views = match codes {
            true if view::codes_in_section(&space) => vectors
                .iter()
                .map(|v| view::read(&mut r, &space, v.as_deref()))
                .collect::<Result<_, _>>()?,
            true => return Err(BAD),
            false => vectors.iter().map(|v| v.as_deref().and_then(|v| space.view(v))).collect(),
        };
        if r.at != bytes.len() || entry.is_some_and(|e| links[e as usize].is_empty()) {
            return Err(BAD);
        }
        let (insertions, compared) = (0, 0);
        Ok(Hnsw {
            dims,
            m,
            ef_construction,
            flat,
            space,
            vectors,
            views,
            links,
            entry,
            insertions,
            compared,
        })
    }
}

/// The header of a section, up to its documents: the dimensions, how the graph compares vectors and M. The
/// `candidateDimensions` of the graph (026 FR-093) come after the links, with the flags ([`Hnsw::decode`]).
fn read_head(r: &mut Reader<'_>) -> Result<(usize, Space, usize), Corrupt> {
    let dims = r.u32()? as usize;
    let similarity = SIMILARITIES.get(usize::from(r.u8()?)).ok_or(BAD)?.0;
    let quantization = QUANTIZATIONS.get(usize::from(r.u8()?)).ok_or(BAD)?.0;
    let m = usize::from(r.u16()?);
    let range = (f32::from_bits(r.u32()?), f32::from_bits(r.u32()?));
    if range.0.is_nan() || range.1.is_nan() || range.0 > range.1 {
        return Err(BAD);
    }
    let rabitq = match quantization == Quantization::Rabitq {
        true => {
            let n = r.u32()? as usize;
            let c: Vec<f32> =
                (0..n).map(|_| r.u32().map(f32::from_bits)).collect::<Result<_, _>>()?;
            Some(Rabitq::new(c))
        }
        false => None,
    };
    Ok((dims, Space { similarity, quantization, range, prefix: None, rabitq }, m))
}

/// The error of a malformed HNSW section.
const BAD: Corrupt = Corrupt("hnsw section");

/// A little-endian reader.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Corrupt> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.bytes.len()).ok_or(BAD)?;
        let s = &self.bytes[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8, Corrupt> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, Corrupt> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, Corrupt> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, Corrupt> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
}
