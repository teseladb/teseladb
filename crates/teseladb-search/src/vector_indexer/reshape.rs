//! How the segments of a `vectorSearch` index follow a split or a merge of the ranges (011 FR-013, 026 FR-028,
//! FR-035). A segment whose range stays keeps its graphs. A new range takes the graphs of the segment that holds most
//! of its documents, kept over those documents alone and numbered in key order: the nodes next to one left out take
//! its neighbours, as the compaction of the tombstones does ([`crate::segment::hnsw::Hnsw::compaction_run`]). The
//! documents of the range that other segments held are then linked into those graphs one at a time, with the passages
//! they carry, so a merge links the smaller segment into the larger one. Nothing is embedded again and no segment is
//! built again whole, and the work stops after each node it compacts and each document it links, so that the core runs
//! its other work between two of them. The old segments serve until the new ones are ready; a stop that fails leaves
//! them as they were.

use std::collections::BTreeMap;
use std::ops::Bound;

use super::VectorIndexer;
use super::field::{Field, Graph, Owner};
use super::segment::{Segment, Slots, Stored, stored_size};

/// A segment of the new ranges: one whose range stays, by its place among the old ones, or one made for a new range.
enum Next {
    Kept(usize),
    Made(Segment),
}

impl VectorIndexer {
    /// Makes the segments follow the ranges `bounds` as [`crate::indexer::Indexer::reshape`] does: a segment whose
    /// range stays keeps its graphs, and a new range takes the graphs of the segment that held most of its documents
    /// and links the others into them ([`VectorIndexer::reshape_stepped`]).
    pub fn reshape(&mut self, bounds: &[(Vec<u8>, Vec<u8>)]) {
        let never: Result<(), std::convert::Infallible> =
            self.reshape_stepped(bounds, &mut || Ok(()));
        match never {
            Ok(()) => {}
            Err(e) => match e {},
        }
    }

    /// [`VectorIndexer::reshape`] calling `pause` after each node it compacts and each document it links: the core
    /// runs its other work there (026 FR-028). An error of `pause` stops it and leaves the segments as they were.
    pub fn reshape_stepped<E>(
        &mut self,
        bounds: &[(Vec<u8>, Vec<u8>)],
        pause: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        let whole = [(Vec::new(), Vec::new())];
        let bounds = if bounds.is_empty() { &whole[..] } else { bounds };
        let mut next = Vec::with_capacity(bounds.len());
        for (start, end) in bounds {
            let kept = self.segments.iter().position(|s| (&s.start, &s.end) == (start, end));
            next.push(match kept {
                Some(i) => Next::Kept(i),
                None => Next::Made(self.made((start, end), pause)?),
            });
        }
        let mut old: Vec<Option<Segment>> =
            std::mem::take(&mut self.segments).into_iter().map(Some).collect();
        self.segments = next
            .into_iter()
            .filter_map(|n| match n {
                Next::Kept(i) => old.get_mut(i).and_then(Option::take),
                Next::Made(s) => Some(s),
            })
            .collect();
        self.settle();
        Ok(())
    }

    /// The segment of the new range `[start, end)`: the graphs of the old segment that holds most of its documents,
    /// over those documents, with the documents of the other old segments linked into them.
    fn made<E>(
        &self,
        (start, end): (&Vec<u8>, &Vec<u8>),
        pause: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<Segment, E> {
        let fields = &self.fields;
        let within = |s: &Segment| {
            let upper =
                if end.is_empty() { Bound::Unbounded } else { Bound::Excluded(end.as_slice()) };
            let range = (Bound::Included(start.as_slice()), upper);
            s.docs.range::<[u8], _>(range).map(|(k, _)| k.clone()).collect::<Vec<Vec<u8>>>()
        };
        let pieces: Vec<(&Segment, Vec<Vec<u8>>)> =
            self.segments.iter().map(|s| (s, within(s))).filter(|(_, k)| !k.is_empty()).collect();
        let largest = (0..pieces.len()).max_by_key(|&i| (pieces[i].1.len(), std::cmp::Reverse(i)));
        let part = match largest {
            Some(i) => pieces[i].0.part((start, end), &pieces[i].1, fields, pause)?,
            None => None,
        };
        // Without a part (a segment that took documents it did not link), every document is linked.
        let base = largest.filter(|_| part.is_some());
        let mut s = part.unwrap_or_else(|| Segment::new(start.clone(), end.clone(), fields));
        for (_, (from, keys)) in pieces.iter().enumerate().filter(|(i, _)| Some(*i) != base) {
            for key in keys {
                let Some(stored) = from.docs.get(key) else { continue };
                let mut slots: Slots = from.embedded_of(fields, key);
                s.link(fields, (key.clone(), stored.doc.clone()), &mut slots, stored.held);
                pause()?;
            }
        }
        Ok(s)
    }
}

impl Segment {
    /// This segment's graphs over the documents of `keys` alone (those it holds in the range `[start, end)`, in key
    /// order), as the segment of that range: each document numbered by its place among them, the nodes next to one
    /// left out taking its neighbours (`Hnsw::compaction_run`), no passage linked or embedded again. `pause` runs
    /// after each node worked out and each document taken. `None` when a graph lacks a passage of a document (one
    /// this segment took from another and has not linked).
    fn part<E>(
        &self,
        (start, end): (&Vec<u8>, &Vec<u8>),
        keys: &[Vec<u8>],
        fields: &[Field],
        pause: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<Option<Segment>, E> {
        if self.stale || !self.carried.is_empty() {
            return Ok(None);
        }
        let Some(Kept { orders, owners, spans }) = self.kept(keys) else { return Ok(None) };
        let mut graphs = Vec::with_capacity(self.graphs.len());
        for ((g, order), owners) in self.graphs.iter().zip(&orders).zip(owners) {
            let Some(mut run) = g.hnsw.compaction_run(order) else { return Ok(None) };
            while !run.done() {
                run.step(&g.hnsw);
                pause()?;
            }
            let hnsw = g.hnsw.compacted_by(run.finish(&g.hnsw));
            graphs.push(Graph { path: g.path.clone(), hnsw, owners });
        }
        let mut docs = BTreeMap::new();
        let (mut vectors, mut held, mut bytes) = (0, 0, 0);
        for ((node, key), spans) in keys.iter().enumerate().zip(spans) {
            let Some(stored) = self.docs.get(key) else { return Ok(None) };
            let taken = Stored { node: node as u32, spans, ..stored.clone() };
            (vectors, held) = (vectors + taken.embedded, held + u64::from(taken.held));
            bytes += stored_size(key, &taken);
            docs.insert(key.clone(), taken);
            pause()?;
        }
        let mut s = Segment::new(start.clone(), end.clone(), fields);
        s.nodes = keys.iter().cloned().map(Some).collect();
        (s.docs, s.graphs, s.vectors, s.held, s.stored_bytes) =
            (docs, graphs, vectors, held, bytes);
        Ok(Some(s))
    }

    /// The graph nodes of the documents of `keys`, by graph, in the order of the keys, with the owners and spans they
    /// take numbered by that order; `None` when a document is missing or a graph lacks one of its passages.
    pub(super) fn kept(&self, keys: &[Vec<u8>]) -> Option<Kept> {
        let n = self.graphs.len();
        let mut layout = Kept {
            orders: vec![Vec::new(); n],
            owners: vec![Vec::new(); n],
            spans: Vec::with_capacity(keys.len()),
        };
        for (node, key) in keys.iter().enumerate() {
            let stored = self.docs.get(key)?;
            let mut doc_spans = Vec::with_capacity(n);
            for (i, g) in self.graphs.iter().enumerate() {
                let &(first, count) = stored.spans.get(i)?;
                let own = g.owners.get(first as usize..(first + count) as usize)?;
                doc_spans.push((layout.orders[i].len() as u32, count));
                layout.orders[i].extend(first..first + count);
                layout.owners[i].extend(own.iter().map(|o| Owner { node: node as u32, ..*o }));
            }
            layout.spans.push(doc_spans);
        }
        Some(layout)
    }
}

/// The nodes of some documents of a segment, by graph, as [`Segment::kept`] gives them.
pub(super) struct Kept {
    /// The old number of each node, in their new order.
    pub(super) orders: Vec<Vec<u32>>,
    /// What each node stands for, numbered by the new order of the documents.
    pub(super) owners: Vec<Vec<Owner>>,
    /// Per document its `(first, count)` of nodes in each graph.
    pub(super) spans: Vec<Vec<(u32, u32)>>,
}
