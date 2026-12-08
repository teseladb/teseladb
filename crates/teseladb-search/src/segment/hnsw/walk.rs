//! The walk of a search over a graph whose nodes are in memory ([`Hnsw`]) or read from the store
//! ([`super::stored::StoredGraph`], 026 FR-097): algorithms 2 and 5 of Malkov and Yashunin, with the filter of the
//! query applied one of two ways ([`FilterWalk`]).

use std::borrow::Cow;
use std::collections::{BinaryHeap, HashSet};

use super::view::View;
use super::{Hnsw, Near, Probe, Rerank, Space};
use crate::vector::{Scored, sort_best_first};

/// How a search with a filter walks level 0 of the graph (026 FR-097).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterWalk {
    /// The prefilter of 011: every node is walked and compared, and the ones the filter rejects are never
    /// returned.
    Prefilter,
    /// The filter inside the graph, as ACORN-1 (Patel and others, "ACORN: Performant and Predicate-Agnostic
    /// Search Over Vector Embeddings and Structured Data", SIGMOD 2024, arXiv:2403.04871, section 5): the walk
    /// only enters nodes the filter accepts, and a neighbour it rejects lends its own neighbours the filter
    /// accepts, up to the width of the level, so that the walk crosses the nodes it leaves out without
    /// comparing them.
    InGraph,
}

/// The walk of every search: the filter inside the graph with the `graph-filter` feature, the switch the campaign
/// of 026 T352 builds its two servers with, and the prefilter of 011 without it.
pub const FILTER_WALK: FilterWalk =
    if cfg!(feature = "graph-filter") { FilterWalk::InGraph } else { FilterWalk::Prefilter };

/// What a walk reads of a graph.
pub(super) trait Nodes {
    /// How it compares vectors.
    fn space(&self) -> &Space;
    /// The view of node `n`.
    fn view_of(&self, n: u32) -> Cow<'_, View>;
    /// The neighbours of node `n` on level `l`.
    fn links_of(&self, n: u32, l: usize) -> Cow<'_, [u32]>;
    /// The whole vector of node `n`.
    fn vector_of(&self, n: u32) -> Option<Cow<'_, [f32]>>;
    /// The most neighbours a node keeps on level `l`.
    fn width(&self, l: usize) -> usize;
}

impl Nodes for Hnsw {
    fn space(&self) -> &Space {
        &self.space
    }

    fn view_of(&self, n: u32) -> Cow<'_, View> {
        Cow::Borrowed(self.view(n))
    }

    fn links_of(&self, n: u32, l: usize) -> Cow<'_, [u32]> {
        Cow::Borrowed(self.links[n as usize].get(l).map_or(&[][..], |v| &v[..]))
    }

    fn vector_of(&self, n: u32) -> Option<Cow<'_, [f32]>> {
        self.vectors[n as usize].as_deref().map(Cow::Borrowed)
    }

    fn width(&self, l: usize) -> usize {
        if l == 0 { 2 * self.m } else { self.m }
    }
}

/// The neighbours of a node the walk inside the graph takes from its neighbours `links` on level `l`: the ones
/// `keep` accepts, then the neighbours `keep` accepts of the ones it rejects, not yet visited, up to the width of
/// the level.
fn in_graph<N: Nodes + ?Sized>(
    g: &N,
    links: &[u32],
    l: usize,
    keep: &dyn Fn(u32) -> bool,
    visited: &HashSet<u32>,
) -> Vec<u32> {
    let width = g.width(l);
    let mut out: Vec<u32> = Vec::with_capacity(width);
    let mut taken: HashSet<u32> = HashSet::new();
    let (accepted, rejected): (Vec<u32>, Vec<u32>) = links.iter().copied().partition(|&n| keep(n));
    out.extend(accepted.into_iter().filter(|n| taken.insert(*n)));
    for n in rejected {
        for &m in g.links_of(n, l).iter() {
            if out.len() >= width {
                return out;
            }
            if !visited.contains(&m) && keep(m) && taken.insert(m) {
                out.push(m);
            }
        }
    }
    out
}

/// Algorithm 2: the `ef` nodes nearest to `q` on level `l` from the entry points `ep`, best
/// first, among those `keep` accepts, walked as `walk` says.
pub(super) fn search_layer<N: Nodes + ?Sized>(
    g: &N,
    q: &Probe<'_>,
    (ep, ef, l): (&[u32], usize, usize),
    keep: &dyn Fn(u32) -> bool,
    walk: FilterWalk,
) -> Vec<Near> {
    search_layer_counted(g, q, (ep, ef, l), keep, walk).0
}

/// [`search_layer`] with the nodes it compared with `q`.
pub(super) fn search_layer_counted<N: Nodes + ?Sized>(
    g: &N,
    q: &Probe<'_>,
    (ep, ef, l): (&[u32], usize, usize),
    keep: &dyn Fn(u32) -> bool,
    walk: FilterWalk,
) -> (Vec<Near>, usize) {
    let space = g.space();
    let mut visited: HashSet<u32> = ep.iter().copied().collect();
    let mut frontier: BinaryHeap<Near> = BinaryHeap::new();
    let mut found: BinaryHeap<std::cmp::Reverse<Near>> = BinaryHeap::new();
    for &e in ep {
        let near = Near(space.nearness(q, &g.view_of(e)), e);
        frontier.push(near);
        if keep(e) {
            found.push(std::cmp::Reverse(near));
        }
    }
    // The walk goes on and takes a node only for a nearness strictly better than its worst
    // candidate's, as in algorithm 2: a node as near as the worst is no better a candidate, and
    // ordering such ties by number walked every copy of a repeated vector the level holds (026
    // FR-028). The candidates kept still break ties by number.
    let farther = |a: Near, b: Near| a.0.total_cmp(&b.0).is_lt();
    while let Some(c) = frontier.pop() {
        let worst = found.peek().map(|r| r.0);
        if found.len() >= ef && worst.is_some_and(|w| farther(c, w)) {
            break;
        }
        let links = g.links_of(c.1, l);
        let expanded;
        let next: &[u32] = match walk {
            FilterWalk::Prefilter => &links,
            FilterWalk::InGraph => {
                expanded = in_graph(g, &links, l, keep, &visited);
                &expanded
            }
        };
        for &n in next {
            if !visited.insert(n) {
                continue;
            }
            let near = Near(space.nearness(q, &g.view_of(n)), n);
            let worst = found.peek().map(|r| r.0);
            if found.len() < ef || worst.is_some_and(|w| farther(w, near)) {
                frontier.push(near);
                if keep(n) {
                    found.push(std::cmp::Reverse(near));
                    if found.len() > ef {
                        found.pop();
                    }
                }
            }
        }
    }
    let mut out: Vec<Near> = found.into_iter().map(|r| r.0).collect();
    out.sort_by(|a, b| b.cmp(a));
    (out, visited.len())
}

/// Algorithm 5 from `entry`, on a graph of `top` levels: the upper levels walked greedily without the filter,
/// level 0 with `ef` candidates as `walk` says, scored with the whole vectors or, without
/// [`Rerank::rescore`], with the views; best first.
pub(super) fn rank<N: Nodes + ?Sized>(
    g: &N,
    query: &[f32],
    (entry, top, ef): (u32, usize, usize),
    keep: &dyn Fn(u32) -> bool,
    (rescore, walk): (bool, FilterWalk),
) -> Vec<Scored> {
    let space = g.space();
    let Some(q) = space.probe(query) else { return Vec::new() };
    let mut ep = vec![entry];
    for l in (1..=top).rev() {
        let best = search_layer(g, &q, (&ep, 1, l), &|_| true, FilterWalk::Prefilter);
        ep = vec![best.first().map_or(entry, |n| n.1)];
    }
    let found = search_layer(g, &q, (&ep, ef, 0), keep, walk);
    let mut scored: Vec<Scored> = found
        .iter()
        .filter_map(|n| {
            let score = match rescore {
                true => space.similarity.score(&g.vector_of(n.1)?, query),
                false => space.view_score(&q, &g.view_of(n.1)),
            };
            Some(Scored { score, doc: n.1 })
        })
        .collect();
    sort_best_first(&mut scored);
    scored
}

/// `num_candidates` times the oversampling of `rerank`: what level 0 keeps.
pub(super) fn ef_of(num_candidates: usize, rerank: Rerank) -> usize {
    num_candidates.saturating_mul(rerank.oversampling.max(1))
}
