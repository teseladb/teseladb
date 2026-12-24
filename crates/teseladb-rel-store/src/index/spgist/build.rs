//! Translated from access/spgist/spgdoinsert.c of the reference (see NOTICE): how a tree grows, in memory, and how it is
//! written when it is done.

use std::rc::Rc;

use teseladb_keys::rel::{put_varint, tag};
use teseladb_rel_core::index_support::{SpgAction, SpgChoose, SpgInner, SpgPickSplit};
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult};

use super::function::{CHOOSE, COMPRESS, PICK_SPLIT};
use super::{Shape, TWO, kind, put};
use crate::index::tree::{Grow, Nodes};
use crate::table::Index;

/// The bytes of a node.
const NODE_BYTES: usize = 8000;
/// The bytes of the rows below an inner tuple before they are split.
const LEAF_BYTES: usize = 4000;
/// The bytes a row takes besides its key and its value.
const ROW_BYTES: usize = 12;
/// The rows without a value of a node.
const NULLS: usize = 256;
/// The nodes of an inner tuple whose rows the class does not tell apart.
const SAME_NODES: usize = 8;

type RowName = (Vec<u8>, u64);

struct Leaf {
    row: RowName,
    datum: Datum,
}

impl Leaf {
    fn size(&self) -> usize {
        self.row.0.len() + self.datum.as_bytes().map_or(8, <[u8]>::len) + ROW_BYTES
    }
}

enum Tuple {
    Leaves(Vec<Leaf>),
    Inner(SpgInner, Vec<usize>),
}

/// An SP-GiST tree that grows.
pub struct SpgGrow {
    index: Rc<Index>,
    shape: Shape,
    /// The first one is the top.
    tuples: Vec<Tuple>,
    nulls: Vec<RowName>,
    /// What chooses among equal nodes.
    turn: usize,
}

impl SpgGrow {
    /// An empty tree of an index.
    pub fn new(s: &mut Session, index: Rc<Index>) -> SqlResult<SpgGrow> {
        let shape = Shape::new(s, &index.classes[0])?;
        Ok(SpgGrow { index, shape, tuples: Vec::new(), nulls: Vec::new(), turn: 0 })
    }

    fn empty(&mut self) -> usize {
        self.tuples.push(Tuple::Leaves(Vec::new()));
        self.tuples.len() - 1
    }

    /// `spgdoinsert`.
    fn insert(&mut self, s: &mut Session, row: RowName, datum: Datum) -> SqlResult<()> {
        let class = &self.index.clone().classes[0];
        let mut leaf = if class.has(COMPRESS) {
            let made = class.call(s, COMPRESS, &[Some(datum.clone())], ())?.0;
            made.ok_or_else(|| SqlError::internal("a value of an index became null"))?
        } else {
            datum.clone()
        };
        if self.tuples.is_empty() {
            self.empty();
        }
        let (mut at, mut level) = (0, 0);
        loop {
            s.check()?;
            let inner = match &mut self.tuples[at] {
                Tuple::Leaves(leaves) => {
                    leaves.push(Leaf { row, datum: leaf });
                    let size: usize = leaves.iter().map(Leaf::size).sum();
                    let many = leaves.len() > 1 && size > LEAF_BYTES;
                    return if many { self.split(s, at, level) } else { Ok(()) };
                }
                Tuple::Inner(inner, _) => inner.clone(),
            };
            let same = inner.all_the_same;
            let asked =
                SpgChoose { datum: datum.clone(), leaf: leaf.clone(), level, inner, action: None };
            let action = class.call(s, CHOOSE, &TWO, asked)?.1.action;
            match action.ok_or_else(|| SqlError::internal("unrecognized SPGiST choose result"))? {
                SpgAction::Match { node, level_add, rest } => {
                    let Tuple::Inner(_, below) = &self.tuples[at] else { continue };
                    self.turn += 1;
                    let node = if same { self.turn % below.len() } else { node };
                    at = *below.get(node).ok_or_else(|| wrong_node(node))?;
                    level += level_add;
                    leaf = rest;
                }
                SpgAction::Add { .. } if same => {
                    let message = "cannot add a node to an allTheSame inner tuple";
                    return Err(SqlError::internal(message));
                }
                SpgAction::Add { label, node } => {
                    if !self.shape.labelled {
                        let message = "cannot add a node to an inner tuple without node labels";
                        return Err(SqlError::internal(message));
                    }
                    let new = self.empty();
                    let Tuple::Inner(inner, below) = &mut self.tuples[at] else { continue };
                    if node > below.len() {
                        return Err(wrong_node(node));
                    }
                    inner.labels.insert(node, label);
                    below.insert(node, new);
                }
                SpgAction::Split { prefix, labels, child, postfix } => {
                    // The tuple as it was, with another prefix, goes below a new one.
                    let nodes: Vec<usize> = labels.iter().map(|_| self.empty()).collect();
                    let lower = *nodes.get(child).ok_or_else(|| wrong_node(child))?;
                    let upper = SpgInner { all_the_same: false, prefix, labels };
                    let old = std::mem::replace(&mut self.tuples[at], Tuple::Inner(upper, nodes));
                    if let Tuple::Inner(inner, below) = old {
                        self.tuples[lower] =
                            Tuple::Inner(SpgInner { prefix: postfix, ..inner }, below);
                    }
                }
            }
        }
    }

    /// `doPickSplit`: puts some rows below a new inner tuple.
    fn split(&mut self, s: &mut Session, at: usize, level: i32) -> SqlResult<()> {
        let Tuple::Leaves(leaves) = &mut self.tuples[at] else { return Ok(()) };
        let leaves = std::mem::take(leaves);
        let datums = leaves.iter().map(|l| l.datum.clone()).collect();
        let asked = SpgPickSplit { datums, level, ..SpgPickSplit::default() };
        let mut split = self.index.classes[0].call(s, PICK_SPLIT, &TWO, asked)?.1;
        if split.map.len() != leaves.len() || split.leaves.len() != leaves.len() {
            return Err(SqlError::internal("wrong number of rows in a split of SP-GiST"));
        }
        // `checkAllTheSame`: the class does not tell them apart, so they go in several nodes with the same label.
        let first = split.map[0];
        let same = split.map.iter().all(|node| *node == first);
        if same {
            split.labels =
                split.labels.get(first).map_or(Vec::new(), |l| vec![l.clone(); SAME_NODES]);
            split.nodes = SAME_NODES;
            split.map = (0..leaves.len()).map(|i| i % SAME_NODES).collect();
        }
        split.labels.resize(split.nodes, None);
        let mut below: Vec<Vec<Leaf>> = (0..split.nodes).map(|_| Vec::new()).collect();
        for ((leaf, datum), node) in leaves.into_iter().zip(split.leaves).zip(split.map) {
            let node = below.get_mut(node).ok_or_else(|| wrong_node(node))?;
            node.push(Leaf { datum, ..leaf });
        }
        let first = self.tuples.len();
        let nodes = (first..first + below.len()).collect();
        self.tuples.extend(below.into_iter().map(Tuple::Leaves));
        let inner = SpgInner { all_the_same: same, prefix: split.prefix, labels: split.labels };
        self.tuples[at] = Tuple::Inner(inner, nodes);
        Ok(())
    }

    /// The bytes of a tuple with those of the ones below it, of which the largest go to other nodes until it fits.
    fn pack(
        &self,
        s: &mut Session,
        tuple: &Tuple,
        done: &mut [Vec<u8>],
        nodes: &mut Nodes<'_>,
    ) -> SqlResult<Vec<u8>> {
        let (inner, below) = match tuple {
            Tuple::Leaves(leaves) if leaves.is_empty() => return Ok(vec![kind::EMPTY]),
            Tuple::Leaves(leaves) => {
                let mut out = vec![kind::LEAF];
                put_varint(leaves.len() as u64, &mut out);
                for leaf in leaves {
                    put_row(&leaf.row, &mut out);
                    put(s, &self.shape.leaf, Some(leaf.datum.clone()), &mut out)?;
                }
                return Ok(out);
            }
            Tuple::Inner(inner, below) => (inner, below),
        };
        let mut out = vec![kind::INNER, u8::from(inner.all_the_same)];
        put(s, &self.shape.prefix, inner.prefix.clone(), &mut out)?;
        put_varint(below.len() as u64, &mut out);
        if self.shape.labelled {
            for label in &inner.labels {
                put(s, &self.shape.label, label.clone(), &mut out)?;
            }
        }
        let mut below: Vec<Vec<u8>> = below.iter().map(|b| std::mem::take(&mut done[*b])).collect();
        let mut size = out.len() + below.iter().map(Vec::len).sum::<usize>();
        let mut largest: Vec<usize> = (0..below.len()).collect();
        largest.sort_by_key(|b| std::cmp::Reverse(below[*b].len()));
        for at in largest {
            if size <= NODE_BYTES {
                break;
            }
            let node = nodes.number();
            let mut there = vec![kind::ELSEWHERE];
            put_varint(node, &mut there);
            if there.len() >= below[at].len() {
                break;
            }
            size -= below[at].len() - there.len();
            let mut bytes = vec![tag::NODE];
            bytes.append(&mut std::mem::replace(&mut below[at], there));
            nodes.write(node, bytes)?;
        }
        for tuple in below {
            put_varint(tuple.len() as u64, &mut out);
            out.extend(tuple);
        }
        Ok(out)
    }
}

fn wrong_node(node: usize) -> SqlError {
    SqlError::internal(format!("an inner tuple of SP-GiST has no node {node}"))
}

fn put_row((suffix, number): &RowName, out: &mut Vec<u8>) {
    put_varint(suffix.len() as u64, out);
    out.extend(suffix);
    put_varint(*number, out);
}

impl Grow for SpgGrow {
    fn add(&mut self, s: &mut Session, row: RowName, values: Vec<Option<Datum>>) -> SqlResult<()> {
        match values.into_iter().next().flatten() {
            Some(datum) => self.insert(s, row, datum),
            None => {
                self.nulls.push(row);
                Ok(())
            }
        }
    }

    fn finish(&mut self, s: &mut Session, nodes: &mut Nodes<'_>) -> SqlResult<u64> {
        // Those above come before those below.
        let mut order = Vec::with_capacity(self.tuples.len());
        let mut left = if self.tuples.is_empty() { vec![] } else { vec![0] };
        while let Some(at) = left.pop() {
            order.push(at);
            if let Tuple::Inner(_, below) = &self.tuples[at] {
                left.extend(below);
            }
        }
        let mut done: Vec<Vec<u8>> = vec![Vec::new(); self.tuples.len()];
        for at in order.into_iter().rev() {
            done[at] = self.pack(s, &self.tuples[at], &mut done, nodes)?;
        }
        let mut pages = Vec::new();
        for some in self.nulls.chunks(NULLS) {
            let mut bytes = vec![tag::NODE, kind::NULLS];
            put_varint(some.len() as u64, &mut bytes);
            some.iter().for_each(|row| put_row(row, &mut bytes));
            let page = nodes.number();
            nodes.write(page, bytes)?;
            pages.push(page);
        }
        let top = nodes.number();
        let mut bytes = vec![tag::NODE, kind::TOP];
        put_varint(pages.len() as u64, &mut bytes);
        pages.iter().for_each(|page| put_varint(*page, &mut bytes));
        bytes.extend(done.into_iter().next().unwrap_or_else(|| vec![kind::EMPTY]));
        nodes.write(top, bytes)?;
        self.tuples.clear();
        self.nulls.clear();
        Ok(top)
    }
}
