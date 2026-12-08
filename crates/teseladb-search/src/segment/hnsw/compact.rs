//! A graph over some of its nodes, numbered again (026 FR-028, FR-035): what a segment file keeps of the graph of a
//! segment whose documents changed after they were linked, and what a segment keeps once its tombstones pass a share of
//! its nodes. The nodes left out are dropped as deletions are repaired in a graph that keeps its links (FreshDiskANN,
//! Singh and others, arXiv:2105.09613, algorithm 4): each node that had one of them as a neighbour keeps its other
//! neighbours and takes, in the places left, the nearest of the dropped node's own neighbours. Only those are compared
//! with it, so the work grows with the nodes dropped, not with the graph, and nothing is linked again.

use std::collections::HashSet;

use super::{Hnsw, Near, tie};

/// Marks a node left out of the compacted graph.
const DROPPED: u32 = u32::MAX;

/// Kept nodes a compaction works out between two points where it gives the core back ([`crate::pace::point`], F012):
/// each compares at most its dropped neighbours' neighbours, so a run of them stays within a few milliseconds.
const PACE_NODES: usize = 64;

/// The links of a graph compacted over some of its nodes, worked out and not yet taken
/// ([`Hnsw::compaction`]): a segment works out those of all its graphs before it changes any.
#[derive(Debug)]
pub struct Compaction {
    order: Vec<u32>,
    links: Vec<Vec<Vec<u32>>>,
    entry: Option<u32>,
    compared: u64,
}

/// A [`Compaction`] worked out one node at a time ([`Hnsw::compaction_run`]): a split of a segment's range compacts
/// each half's graph in steps, and the core runs its other work between two of them (026 FR-028). The graph it was
/// started on must not change until it is finished.
#[derive(Debug)]
pub struct CompactionRun {
    order: Vec<u32>,
    new_of: Vec<u32>,
    links: Vec<Vec<Vec<u32>>>,
    compared: u64,
}

impl CompactionRun {
    /// Whether every node of the order has its links.
    pub fn done(&self) -> bool {
        self.links.len() == self.order.len()
    }

    /// Works out the links of the next node of the order in `g`, the graph the run was started on.
    pub fn step(&mut self, g: &Hnsw) {
        let Some(&old) = self.order.get(self.links.len()) else { return };
        let levels = g.links.get(old as usize).map_or(0, Vec::len);
        let node = (0..levels).map(|l| g.kept_links(old, l, &self.new_of, &mut self.compared));
        self.links.push(node.collect());
    }

    /// The compaction, once the nodes left are worked out too; the entry point, when left out, is the kept node of the
    /// highest level. It gives the core back every [`PACE_NODES`] nodes (F012).
    pub fn finish(mut self, g: &Hnsw) -> Compaction {
        while !self.done() {
            if self.links.len() % PACE_NODES == PACE_NODES - 1 {
                crate::pace::point();
            }
            self.step(g);
        }
        let links = self.links;
        let entry = match g.entry.map(|e| self.new_of[e as usize]) {
            Some(e) if e != DROPPED => Some(e),
            _ => (0..links.len())
                .filter(|&n| !links[n].is_empty())
                .max_by_key(|&n| (links[n].len(), std::cmp::Reverse(n)))
                .map(|n| n as u32),
        };
        Compaction { order: self.order, links, entry, compared: self.compared }
    }
}

impl Hnsw {
    /// The graph over the nodes `order` names, each at most once, numbered as it lists them (`order[new]` is a node's
    /// number now). Each kept node that had a left-out node as a neighbour on a level fills the places left with the
    /// nearest of that node's own kept neighbours on the level; the entry point, when left out, is the kept node of the
    /// highest level. `None` when `order` names a node twice or one the graph does not have.
    pub fn compacted(&self, order: &[u32]) -> Option<Hnsw> {
        Some(self.compacted_by(self.compaction(order)?))
    }

    /// The graph of `c`, worked out over this graph, which stays as it is: the kept vectors are copied.
    pub fn compacted_by(&self, c: Compaction) -> Hnsw {
        let vectors = c.order.iter().map(|&old| self.vectors[old as usize].clone()).collect();
        let views = c.order.iter().map(|&old| self.views[old as usize].clone()).collect();
        Hnsw {
            dims: self.dims,
            m: self.m,
            ef_construction: self.ef_construction,
            flat: self.flat,
            space: self.space.clone(),
            vectors,
            views,
            links: c.links,
            entry: c.entry,
            insertions: self.insertions,
            compared: self.compared + c.compared,
        }
    }

    /// The links of [`Hnsw::compacted`] over `order`, which [`Hnsw::compact`] takes without copying the vectors.
    pub fn compaction(&self, order: &[u32]) -> Option<Compaction> {
        Some(self.compaction_run(order)?.finish(self))
    }

    /// [`Hnsw::compaction`] over `order` to work out one node at a time; `None` as [`Hnsw::compacted`] gives.
    pub fn compaction_run(&self, order: &[u32]) -> Option<CompactionRun> {
        let mut new_of = vec![DROPPED; self.vectors.len()];
        for (new, &old) in order.iter().enumerate() {
            let slot = new_of.get_mut(old as usize)?;
            if *slot != DROPPED {
                return None;
            }
            *slot = u32::try_from(new).ok().filter(|&n| n != DROPPED)?;
        }
        let links = Vec::with_capacity(order.len());
        Some(CompactionRun { order: order.to_vec(), new_of, links, compared: 0 })
    }

    /// Becomes the graph of `c`, worked out over this graph: [`Hnsw::compacted`] in place, moving the kept vectors
    /// instead of copying them.
    pub fn compact(&mut self, c: Compaction) {
        let vectors = c.order.iter().map(|&old| self.vectors[old as usize].take()).collect();
        let views = c.order.iter().map(|&old| self.views[old as usize].take()).collect();
        self.vectors = vectors;
        self.views = views;
        self.links = c.links;
        self.entry = c.entry;
        self.compared += c.compared;
    }

    /// The neighbours of kept node `node` on level `l`, by their new numbers (`new_of`): its kept ones and, in the
    /// places of the dropped ones, the nearest of their kept neighbours on the level. Only those are compared with the
    /// node, counted in `compared`: about the level's width for each dropped neighbour.
    fn kept_links(&self, node: u32, l: usize, new_of: &[u32], compared: &mut u64) -> Vec<u32> {
        let list = &self.links[node as usize][l];
        let kept = |n: u32| new_of[n as usize] != DROPPED;
        let mut links: Vec<u32> = list.iter().copied().filter(|&n| kept(n)).collect();
        if links.len() < list.len() {
            let mut seen: HashSet<u32> = links.iter().copied().chain([node]).collect();
            let dropped = list.iter().filter(|&&n| !kept(n));
            let around = dropped.flat_map(|&d| self.links[d as usize].get(l).into_iter().flatten());
            let cands: Vec<u32> = around.copied().filter(|&c| kept(c) && seen.insert(c)).collect();
            let width = if l == 0 { 2 * self.m } else { self.m };
            let room = width.saturating_sub(links.len());
            if cands.len() <= room {
                links.extend(cands);
            } else {
                let q = self.probe_of(node);
                *compared += cands.len() as u64;
                let mut near: Vec<Near> =
                    cands.iter().map(|&c| Near(self.space.nearness(&q, self.view(c)), c)).collect();
                near.sort_by(|a, b| b.0.total_cmp(&a.0).then(tie(node, a.1).cmp(&tie(node, b.1))));
                links.extend(near.iter().take(room).map(|n| n.1));
            }
        }
        links.iter().map(|&c| new_of[c as usize]).collect()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::pace::counted::points;
    use crate::vector::{Quantization, Similarity};

    /// `n` vectors of `dims` components from a fixed sequence.
    fn vectors(n: usize, dims: usize) -> Vec<Option<Vec<f32>>> {
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % 2000) as f32 / 1000.0 - 1.0
        };
        (0..n).map(|_| Some((0..dims).map(|_| next()).collect())).collect()
    }

    /// F012: linking a graph and compacting it give the core back between their parts: a point per node linked, and
    /// at least one per [`PACE_NODES`] nodes kept by a compaction. They took 0.2-2.7 s in one step on a shard.
    #[test]
    fn linking_and_compacting_a_graph_pass_points_that_give_the_core_back() {
        let n = 2_000;
        let before = points();
        let g = Hnsw::build(8, Similarity::Cosine, Quantization::None, 8, vectors(n, 8));
        assert!(points() - before >= n as u64, "a point per node linked");
        // Half the nodes are tombstones: the kept ones next to them take their neighbours.
        let order: Vec<u32> = (0..n as u32).filter(|i| i % 2 == 0).collect();
        let before = points();
        let c = g.compaction(&order).expect("a compaction");
        assert!(c.compared > 0, "the kept nodes were compared with candidates");
        assert!(points() - before >= (order.len() / PACE_NODES) as u64, "points while compacting");
    }
}
