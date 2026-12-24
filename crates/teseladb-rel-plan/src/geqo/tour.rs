//! Translated from optimizer/geqo/geqo_erx.c, geqo_recombination.c and geqo_random.c of the reference (see NOTICE): an order
//! at random, and one made of the steps of two others.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_types::random::Prng;

/// The most relations that are next to one in two orders.
const MOST_EDGES: usize = 4;

/// `init_tour`.
pub(super) fn random_tour(relations: usize, random: &mut Prng) -> Vec<usize> {
    let mut tour = Vec::with_capacity(relations);
    for at in 0..relations {
        // The first one needs no number at random.
        let with = if at == 0 { 0 } else { below(at + 1, random) };
        tour.push(at + 1);
        tour.swap(at, with);
    }
    tour
}

/// A number from 0 that is less than another one.
fn below(end: usize, random: &mut Prng) -> usize {
    random.range(0, end as u64 - 1) as usize
}

/// What is next to a relation in two orders.
#[derive(Clone, Copy, Default)]
struct Edges {
    /// The relations, and whether they are next to it in both.
    to: [(usize, bool); MOST_EDGES],
    /// How many there were.
    total: usize,
    /// How many are left, the first ones; `None` when the relation is in the new order.
    unused: Option<usize>,
}

impl Edges {
    fn left(&self) -> &[(usize, bool)] {
        &self.to[..self.unused.unwrap_or(0)]
    }
}

/// What is next to each relation. The place 0 is not used.
pub(super) struct EdgeTable(Vec<Edges>);

impl EdgeTable {
    pub(super) fn new(relations: usize) -> EdgeTable {
        EdgeTable(vec![Edges::default(); relations + 1])
    }

    /// `gimme_edge_table`. The first of an order comes after the last.
    pub(super) fn fill(&mut self, one: &[usize], other: &[usize]) {
        self.0.fill(Edges { unused: Some(0), ..Edges::default() });
        for at in 0..one.len() {
            let next = (at + 1) % one.len();
            for tour in [one, other] {
                self.add(tour[at], tour[next]);
                self.add(tour[next], tour[at]);
            }
        }
    }

    /// `gimme_edge`.
    fn add(&mut self, from: usize, to: usize) {
        let edges = &mut self.0[from];
        if let Some(known) = edges.to[..edges.total].iter_mut().find(|(known, _)| *known == to) {
            known.1 = true;
            return;
        }
        edges.to[edges.total] = (to, false);
        edges.total += 1;
        edges.unused = Some(edges.total);
    }

    /// `gimme_tour`.
    pub(super) fn tour(&mut self, random: &mut Prng) -> SqlResult<Vec<usize>> {
        let relations = self.0.len() - 1;
        let mut tour = Vec::with_capacity(relations);
        let mut last = below(relations, random) + 1;
        tour.push(last);
        while tour.len() < relations {
            self.remove(last);
            let next = if self.0[last].left().is_empty() {
                self.any(last, random)
            } else {
                self.next(last, random)
            };
            self.0[last].unused = None;
            last = next.ok_or_else(|| SqlError::internal("no edge found"))?;
            tour.push(last);
        }
        Ok(tour)
    }

    /// `remove_gene`: nobody goes any more to a relation that is in the order.
    fn remove(&mut self, relation: usize) {
        let edges = self.0[relation];
        for (from, _) in edges.left() {
            let edges = &mut self.0[*from];
            if let Some(at) = edges.left().iter().position(|(to, _)| *to == relation) {
                let end = edges.left().len() - 1;
                edges.to[at] = edges.to[end];
                edges.unused = Some(end);
            }
        }
    }

    /// `gimme_gene`: one that is next to it in both orders, or else one of those with the fewest left.
    fn next(&self, from: usize, random: &mut Prng) -> Option<usize> {
        let left = self.0[from].left();
        if let Some((shared, _)) = left.iter().find(|(_, shared)| *shared) {
            return Some(*shared);
        }
        let count = |to: usize| self.0[to].left().len();
        let fewest = left.iter().map(|(to, _)| count(*to)).min()?;
        let equal = left.iter().map(|(to, _)| *to).filter(|to| count(*to) == fewest);
        pick(&equal.collect::<Vec<_>>(), random)
    }

    /// `edge_failure`: any that is not in the order, before all one that had all its steps.
    fn any(&self, last: usize, random: &mut Prng) -> Option<usize> {
        let free = (1..self.0.len()).filter(|to| *to != last && self.0[*to].unused.is_some());
        let free = free.collect::<Vec<_>>();
        let full = free.iter().copied().filter(|to| self.0[*to].total == MOST_EDGES);
        let full = full.collect::<Vec<_>>();
        pick(if full.is_empty() { &free } else { &full }, random)
    }
}

/// One of them at random, counted from the last.
fn pick(from: &[usize], random: &mut Prng) -> Option<usize> {
    if from.is_empty() {
        return None;
    }
    Some(from[from.len() - 1 - below(from.len(), random)])
}
