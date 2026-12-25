//! Translated from access/gist/gistget.c of the reference (see NOTICE): the search of the trees of an index, all the rows
//! as they are found, or one by one from the nearest.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, VecDeque};
use std::rc::Rc;

use teseladb_rel_core::services::{Direction, RowScan, ScanKey, ScanSpec, StoredRow};
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult};

use super::{Forest, Trees, loose, node_key};
use crate::heap::{Reader, ctid};
use crate::index::geometry::order;
use crate::key::corrupted;
use crate::kv::{See, account};
use crate::scan::condition;
use crate::scan::found::{Finder, Found};
use crate::table::Index;

/// The distance to what a scan is ordered by; `None` is a null, which goes last.
pub type Distance = Option<f64>;

/// A node to go to.
pub struct Visit<T> {
    /// Its part.
    pub part: u32,
    /// Its number.
    pub node: u64,
    /// What the method carries down.
    pub state: T,
}

/// A row that an entry of a tree names.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// The row.
    pub found: Found,
    /// Whether the distances may be shorter than those of the row.
    pub recheck_order: bool,
}

/// What a node leads to.
pub enum Reached<T> {
    /// Another node of the same part.
    Node(u64, T),
    /// A row.
    Row(Candidate),
}

/// What a method does with a node.
pub trait Descend {
    /// What it carries from a node to those below.
    type State: Clone + Default;
    /// What a node leads to that can meet the conditions, with its distances.
    fn expand(
        &self,
        s: &mut Session,
        bytes: &[u8],
        state: &Self::State,
        out: &mut Vec<(Vec<Distance>, Reached<Self::State>)>,
    ) -> SqlResult<()>;

    /// Whether the distances of a row with these values would be known only more or less if it were in a tree.
    fn is_lossy(&self, s: &mut Session, values: Vec<Option<Datum>>) -> SqlResult<bool>;
}

fn roots<T: Default>(trees: &[Trees]) -> impl Iterator<Item = Visit<T>> + '_ {
    trees.iter().flat_map(|t| {
        t.roots.iter().map(|root| Visit { part: t.part, node: *root, state: T::default() })
    })
}

/// What the scans of both kinds share.
struct Base<D: Descend> {
    reader: Reader,
    method: D,
    /// The rows with a loose entry, which are not looked for in the trees.
    loose: Rc<[Vec<u8>]>,
    trees: Vec<Trees>,
}

impl<D: Descend> Base<D> {
    /// The loose entries are read before the trees: what moves meanwhile is seen twice, never missed.
    fn new(reader: Reader, index: &Index, method: D) -> SqlResult<Base<D>> {
        let loose = loose(&reader, index)?.into();
        let trees = Forest::read(&reader, index.part)?.0.0;
        Ok(Base { reader, method, loose, trees })
    }

    fn expand(
        &self,
        s: &mut Session,
        visit: &Visit<D::State>,
    ) -> SqlResult<Vec<(Vec<Distance>, Reached<D::State>)>> {
        s.check()?;
        let at = match self.reader.at.see {
            See::Dirty => self.reader.at.seeing(See::Latest),
            _ => self.reader.at,
        };
        let key = node_key(self.reader.table.space, visit.part, visit.node);
        let node = self.reader.kv.borrow_mut().get(&key, at)?;
        let node = node.ok_or_else(|| corrupted("a tree of an index"))?;
        let mut out = Vec::new();
        self.method.expand(s, &node.bytes, &visit.state, &mut out)?;
        out.retain(|(_, reached)| match reached {
            Reached::Row(row) => self.loose.binary_search(&row.found.suffix).is_err(),
            Reached::Node(..) => true,
        });
        Ok(out)
    }
}

/// A search in no order.
pub struct Search<D: Descend> {
    base: Base<D>,
    nodes: Vec<Visit<D::State>>,
    rows: VecDeque<Found>,
}

impl<D: Descend> Search<D> {
    /// A search of an index: of the trees given and the loose entries, or of all of it.
    pub fn new(
        reader: Reader,
        index: &Index,
        method: D,
        trees: Option<Vec<Trees>>,
    ) -> SqlResult<Search<D>> {
        let mut base = Base::new(reader, index, method)?;
        base.trees = trees.unwrap_or(base.trees);
        let row = |r: &Vec<u8>| Found { suffix: r.clone(), recheck: true, number: None };
        let rows = base.loose.iter().map(row).collect();
        Ok(Search { nodes: roots(&base.trees).collect(), base, rows })
    }
}

impl<D: Descend> Finder for Search<D> {
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Found>> {
        loop {
            if let Some(row) = self.rows.pop_front() {
                return Ok(Some(row));
            }
            let Some(visit) = self.nodes.pop() else { return Ok(None) };
            for (_, reached) in self.base.expand(s, &visit)? {
                match reached {
                    Reached::Node(node, state) => {
                        self.nodes.push(Visit { part: visit.part, node, state });
                    }
                    Reached::Row(row) => self.rows.push_back(row.found),
                }
            }
        }
    }
}

enum What<T> {
    /// A row that has been looked at, and whether the index alone cannot say how far it is.
    Read(Box<StoredRow>, bool),
    Row(Candidate),
    Node(Visit<T>),
}

/// Something at a distance. Those at the same distance go rows first, and then in the order they came.
struct Item<T> {
    distances: Vec<Distance>,
    rank: (u8, u64),
    what: What<T>,
}

/// `float8_cmp_internal`, with the nulls at the end.
fn compare(a: Distance, b: Distance) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => order(a, b),
        (a, b) => a.is_none().cmp(&b.is_none()),
    }
}

fn compare_all(a: &[Distance], b: &[Distance]) -> Ordering {
    let mut each = a.iter().zip(b).map(|(a, b)| compare(*a, *b));
    each.find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
}

impl<T> Ord for Item<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_all(&self.distances, &other.distances).then(self.rank.cmp(&other.rank))
    }
}

impl<T> PartialOrd for Item<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> PartialEq for Item<T> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl<T> Eq for Item<T> {}

/// A scan of the rows from the nearest.
pub struct Nearest<D: Descend> {
    base: Base<D>,
    index: Rc<Index>,
    keys: Vec<ScanKey>,
    order_by: Vec<ScanKey>,
    /// Whether distances that are only known more or less are an error.
    exact: bool,
    queue: BinaryHeap<Reverse<Item<D::State>>>,
    count: u64,
    /// Makes the method for other conditions.
    make: fn(&mut Session, &Rc<Index>, &[ScanKey], &[ScanKey]) -> SqlResult<D>,
}

impl<D: Descend> Nearest<D> {
    /// Starts a scan.
    pub fn new(
        s: &mut Session,
        reader: Reader,
        index: Rc<Index>,
        spec: ScanSpec,
        make: fn(&mut Session, &Rc<Index>, &[ScanKey], &[ScanKey]) -> SqlResult<D>,
    ) -> SqlResult<Nearest<D>> {
        let ScanSpec { keys, order_by, exact_order: exact, .. } = spec;
        let base = Base::new(reader, &index, make(s, &index, &keys, &order_by)?)?;
        let queue = BinaryHeap::new();
        let mut scan = Nearest { base, index, keys, order_by, exact, queue, count: 0, make };
        scan.start();
        Ok(scan)
    }

    fn start(&mut self) {
        self.queue.clear();
        let nearest = vec![Some(f64::NEG_INFINITY); self.order_by.len()];
        for visit in roots(&self.base.trees).collect::<Vec<_>>() {
            self.push(nearest.clone(), What::Node(visit));
        }
        for suffix in self.base.loose.clone().iter() {
            let found = Found { suffix: suffix.clone(), recheck: true, number: None };
            self.push(nearest.clone(), What::Row(Candidate { found, recheck_order: true }));
        }
    }

    fn push(&mut self, distances: Vec<Distance>, what: What<D::State>) {
        self.count += 1;
        let kind = match what {
            What::Read(..) => 0,
            What::Row(_) => 1,
            What::Node(_) => 2,
        };
        self.queue.push(Reverse(Item { distances, rank: (kind, self.count), what }));
    }

    /// The distances of a row by the functions of the operators.
    fn distances(&self, s: &mut Session, row: &StoredRow) -> SqlResult<Vec<Distance>> {
        let values = self.index.values(s, &row.row, self.index.info.key_columns)?;
        let mut out = Vec::with_capacity(self.order_by.len());
        for key in &self.order_by {
            let value = values.get((key.column - 1) as usize).cloned().flatten();
            out.push(match (value, &key.argument) {
                (Some(value), Some(argument)) => {
                    let args = [Some(value), Some(argument.clone())];
                    s.call(key.function, key.collation, &args)?.map(|d| float(&d)).transpose()?
                }
                _ => None,
            });
        }
        Ok(out)
    }

    fn is_lossy(&self, s: &mut Session, row: &StoredRow) -> SqlResult<bool> {
        let values = self.index.values(s, &row.row, self.index.info.key_columns)?;
        self.base.method.is_lossy(s, values)
    }

    /// Reads a row, if it is there and meets the conditions.
    fn read(&self, s: &mut Session, found: &Found) -> SqlResult<Option<StoredRow>> {
        let row = self.base.reader.row(s, &found.suffix)?;
        let Some(row) = row.filter(|r| found.number.is_none_or(|n| ctid(n) == r.ctid)) else {
            return Ok(None);
        };
        if found.recheck && !condition::all_hold(s, &self.index, &self.keys, &row.row)? {
            return Ok(None);
        }
        Ok(Some(row))
    }
}

fn lossy() -> SqlError {
    SqlError::unsupported("lossy distance functions are not supported in index-only scans")
}

/// A distance as the function of an operator gives it.
fn float(value: &Datum) -> SqlResult<f64> {
    match value {
        Datum::Float4(d) => Ok(f64::from(*d)),
        Datum::Float8(d) => Ok(*d),
        _ => Err(SqlError::internal("unrecognized ORDER BY operator of an index")),
    }
}

impl<D: Descend> RowScan for Nearest<D> {
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        if direction == Direction::Backward {
            let name = &self.index.rel.name;
            return Err(SqlError::internal(format!("index {name} is not read backward")));
        }
        while let Some(Reverse(item)) = self.queue.pop() {
            match item.what {
                What::Read(_, true) => return Err(lossy()),
                What::Read(row, false) => return Ok(Some(*row)),
                What::Row(candidate) => {
                    let Some(row) = self.read(s, &candidate.found)? else { continue };
                    if !candidate.recheck_order {
                        return Ok(Some(row));
                    }
                    if self.exact && candidate.found.number.is_some() {
                        return Err(lossy());
                    }
                    // A loose row has no distances yet: whether they are an error is said when its turn comes.
                    let unknown = self.exact && self.is_lossy(s, &row)?;
                    let distances = self.distances(s, &row)?;
                    self.push(distances, What::Read(Box::new(row), unknown));
                }
                What::Node(visit) => {
                    let reached = self.base.expand(s, &visit);
                    account(s, &self.base.reader.kv);
                    for (distances, reached) in reached? {
                        self.push(
                            distances,
                            match reached {
                                Reached::Row(row) => What::Row(row),
                                Reached::Node(node, state) => {
                                    What::Node(Visit { part: visit.part, node, state })
                                }
                            },
                        );
                    }
                }
            }
        }
        Ok(None)
    }

    fn rescan(&mut self, s: &mut Session, keys: Option<Vec<ScanKey>>) -> SqlResult<()> {
        s.check()?;
        if let Some(keys) = keys {
            self.base.method = (self.make)(s, &self.index, &keys, &self.order_by)?;
            self.keys = keys;
        }
        self.start();
        Ok(())
    }
}
