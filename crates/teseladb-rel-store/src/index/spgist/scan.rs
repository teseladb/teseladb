//! Translated from access/spgist/spgscan.c of the reference (see NOTICE): which tuples can meet the conditions, and how
//! far they are.

use std::rc::Rc;

use teseladb_keys::rel::tag;
use teseladb_rel_core::index_support::{SpgInner, SpgInnerConsistent, SpgLeafConsistent, SpgPath};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult};

use super::function::{INNER_CONSISTENT, LEAF_CONSISTENT};
use super::{Shape, TWO, kind, number, take, take_value};
use crate::index::tree::search::{Candidate, Descend, Distance, Reached};
use crate::key::corrupted;
use crate::scan::found::Found;
use crate::table::Index;

/// The search of an SP-GiST index.
pub struct SpgSearch {
    index: Rc<Index>,
    shape: Shape,
    /// The conditions with a value and the orders with one, which are those the class sees.
    keys: Rc<[ScanKey]>,
    order_by: Rc<[ScanKey]>,
    /// Which of the orders have a value.
    given: Vec<bool>,
    nulls: bool,
    others: bool,
}

type Out = Vec<(Vec<Distance>, Reached<SpgPath>)>;

/// A tuple of a node, still to be looked at.
struct Pending<'a> {
    bytes: &'a [u8],
    path: SpgPath,
    distances: Vec<Distance>,
}

impl SpgSearch {
    /// A search with some conditions (`spgPrepareScanKeys`).
    pub fn new(
        s: &mut Session,
        index: &Rc<Index>,
        keys: &[ScanKey],
        order_by: &[ScanKey],
    ) -> SqlResult<SpgSearch> {
        if keys.iter().chain(order_by).any(|k| k.column != 1) {
            return Err(SqlError::internal("a condition on no column of an index"));
        }
        if keys.iter().any(|k| k.any_of) {
            return Err(SqlError::internal("SP-GiST does not support a list of values"));
        }
        let given = |keys: &[ScanKey]| {
            keys.iter().filter(|k| k.argument.is_some()).cloned().collect::<Rc<[_]>>()
        };
        Ok(SpgSearch {
            index: index.clone(),
            shape: Shape::new(s, &index.classes[0])?,
            keys: given(keys),
            order_by: given(order_by),
            given: order_by.iter().map(|k| k.argument.is_some()).collect(),
            nulls: keys.iter().all(|k| k.argument.is_none() && k.strategy == 0),
            others: keys.iter().all(|k| k.argument.is_some() || k.strategy != 0),
        })
    }

    /// The distances of the class, with those of the orders without value.
    fn distances(&self, found: &[f64]) -> Vec<Distance> {
        let mut found = found.iter();
        let mut next = || found.next().copied().unwrap_or(f64::INFINITY);
        self.given.iter().map(|given| given.then(&mut next)).collect()
    }

    /// `spgLeafTest` of each row of a tuple.
    fn leaves(
        &self,
        s: &mut Session,
        mut rest: &[u8],
        path: &SpgPath,
        out: &mut Out,
    ) -> SqlResult<()> {
        for _ in 0..number(&mut rest)? {
            let suffix = take(&mut rest)?.to_vec();
            let of = Some(number(&mut rest)?);
            let asked = SpgLeafConsistent {
                keys: self.keys.clone(),
                order_by: self.order_by.clone(),
                path: path.clone(),
                leaf: take_value(s, &self.shape.leaf, &mut rest)?,
                ..SpgLeafConsistent::default()
            };
            let (met, data) = self.index.classes[0].ask(s, LEAF_CONSISTENT, &TWO, asked)?;
            if met {
                let found = Found { suffix, recheck: data.recheck, number: of };
                let row = Candidate { found, recheck_order: data.recheck_distances };
                out.push((self.distances(&data.distances), Reached::Row(row)));
            }
        }
        Ok(())
    }

    /// `spgInnerTest`: the tuples below one that can meet the conditions.
    fn inner<'a>(
        &self,
        s: &mut Session,
        mut rest: &'a [u8],
        path: SpgPath,
        left: &mut Vec<Pending<'a>>,
    ) -> SqlResult<()> {
        let bad = || corrupted("a tree of an index");
        let (same, after) = rest.split_first().ok_or_else(bad)?;
        rest = after;
        let prefix = take_value(s, &self.shape.prefix, &mut rest)?;
        let count = number(&mut rest)?;
        let mut labels = Vec::new();
        for _ in 0..count {
            let labelled = self.shape.labelled;
            labels.push(match labelled {
                true => take_value(s, &self.shape.label, &mut rest)?,
                false => None,
            });
        }
        let below = (0..count).map(|_| take(&mut rest)).collect::<SqlResult<Vec<_>>>()?;
        let level = path.level;
        let asked = SpgInnerConsistent {
            keys: self.keys.clone(),
            order_by: self.order_by.clone(),
            path,
            inner: SpgInner { all_the_same: *same != 0, prefix, labels },
            ..SpgInnerConsistent::default()
        };
        let visit = self.index.classes[0].call(s, INNER_CONSISTENT, &TWO, asked)?.1.visit;
        if *same != 0 && !visit.is_empty() && visit.len() != below.len() {
            let message = "inconsistent inner_consistent results for allTheSame inner tuple";
            return Err(SqlError::internal(message));
        }
        for visit in visit {
            let distances = self.distances(&visit.distances);
            let path = SpgPath {
                reconstructed: visit.reconstructed,
                traversal: visit.traversal,
                level: level + visit.level_add,
            };
            left.push(Pending { bytes: below.get(visit.node).ok_or_else(bad)?, path, distances });
        }
        Ok(())
    }
}

impl Descend for SpgSearch {
    type State = SpgPath;

    fn expand(
        &self,
        s: &mut Session,
        bytes: &[u8],
        state: &SpgPath,
        out: &mut Out,
    ) -> SqlResult<()> {
        let bad = || corrupted("a tree of an index");
        let [tag::NODE, bytes @ ..] = bytes else { return Err(bad()) };
        let mut left = vec![Pending { bytes, path: state.clone(), distances: Vec::new() }];
        while let Some(Pending { bytes, path, distances }) = left.pop() {
            let (what, mut rest) = bytes.split_first().ok_or_else(bad)?;
            match *what {
                kind::EMPTY => {}
                kind::LEAF => self.leaves(s, rest, &path, out)?,
                kind::INNER => self.inner(s, rest, path, &mut left)?,
                kind::ELSEWHERE => {
                    out.push((distances, Reached::Node(number(&mut rest)?, path)));
                }
                kind::NULLS => {
                    for _ in 0..number(&mut rest)? {
                        let suffix = take(&mut rest)?.to_vec();
                        let of = Some(number(&mut rest)?);
                        let found = Found { suffix, recheck: false, number: of };
                        let row = Candidate { found, recheck_order: false };
                        out.push((vec![None; self.given.len()], Reached::Row(row)));
                    }
                }
                kind::TOP => {
                    for _ in 0..number(&mut rest)? {
                        let page = number(&mut rest)?;
                        if self.nulls {
                            let distances = vec![None; self.given.len()];
                            out.push((distances, Reached::Node(page, SpgPath::default())));
                        }
                    }
                    if self.others {
                        left.push(Pending { bytes: rest, path, distances });
                    }
                }
                _ => return Err(bad()),
            }
        }
        Ok(())
    }

    /// The classes whose distances are of what is around a value do not keep the value, so no index of theirs is read alone.
    fn is_lossy(&self, _: &mut Session, _: Vec<Option<Datum>>) -> SqlResult<bool> {
        Ok(false)
    }
}
