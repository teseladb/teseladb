//! The values of an index in memory. Those of a small index are all compared; when there are more, the ones that a graph can link
//! go into it little by little, a part in each scan, and the graph gives the candidates (038 FR-005). The distances are those of
//! the functions of the extension.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_rel_core::index_method::{Links, Match, SearchRows};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, SqlError, SqlResult};
use teseladb_search::segment::hnsw::{GraphParams, Hnsw};
use teseladb_search::vector::{Quantization, Similarity};

use super::dense::{Dense, Element, Half};
use super::sparse::Sparse;
use super::{hamming, jaccard, negative_product};

/// How many values are compared one by one before there is a graph, and how many dead ones it has at least before it is made again.
const FLAT: usize = 1024;
/// A scan links one of so many of the values left, so that it takes a few times what comparing them all does, and at
/// least so many.
const SHARE: usize = 256;
const LEAST: usize = 16;

/// The distance between two values.
type Measure = fn(&Datum, &Datum) -> SqlResult<f64>;
/// The numbers of a value.
type Reals = fn(&Datum) -> SqlResult<Vec<f32>>;

fn squared<E: Element>(a: &Datum, b: &Datum) -> SqlResult<f64> {
    Dense::<E>::from_datum(a)?.squared_distance(Dense::from_datum(b)?)
}

fn product<E: Element>(a: &Datum, b: &Datum) -> SqlResult<f64> {
    negative_product(Dense::<E>::from_datum(a)?, Dense::from_datum(b)?)
}

fn taxicab<E: Element>(a: &Datum, b: &Datum) -> SqlResult<f64> {
    Dense::<E>::from_datum(a)?.taxicab_distance(Dense::from_datum(b)?)
}

fn reals<E: Element>(value: &Datum) -> SqlResult<Vec<f32>> {
    Ok(Dense::<E>::from_datum(value)?.reals().collect())
}

fn rows(measure: Measure, graph: Option<(Reals, Similarity)>, links: Links) -> Box<dyn SearchRows> {
    let graph = graph.map(|(reals, similarity)| Graph::new(reals, similarity, links));
    Box::new(Values { measure, graph, loose: BTreeMap::new(), bytes: 0 })
}

/// The values of `vector`.
pub(super) fn of_vectors(function: &str, links: Links) -> Option<Box<dyn SearchRows>> {
    of_dense::<f32>(function.strip_prefix("vector_").unwrap_or(function), links)
}

/// The values of `halfvec`.
pub(super) fn of_halves(function: &str, links: Links) -> Option<Box<dyn SearchRows>> {
    of_dense::<Half>(function.strip_prefix("halfvec_")?, links)
}

fn of_dense<E: Element>(function: &str, links: Links) -> Option<Box<dyn SearchRows>> {
    Some(match function {
        "l2_squared_distance" => {
            rows(squared::<E>, Some((reals::<E>, Similarity::Euclidean)), links)
        }
        "negative_inner_product" => {
            rows(product::<E>, Some((reals::<E>, Similarity::DotProduct)), links)
        }
        "l1_distance" => rows(taxicab::<E>, None, links),
        _ => return None,
    })
}

/// The values of `bit`.
pub(super) fn of_bits(function: &str, links: Links) -> Option<Box<dyn SearchRows>> {
    let measure: Measure = match function {
        "hamming_distance" => hamming,
        "jaccard_distance" => jaccard,
        _ => return None,
    };
    Some(rows(measure, None, links))
}

/// The values of `sparsevec`.
pub(super) fn of_sparse(function: &str, links: Links) -> Option<Box<dyn SearchRows>> {
    let measure: Measure = match function {
        "sparsevec_l2_squared_distance" => {
            |a, b| Sparse::from_datum(a)?.squared_distance(&Sparse::from_datum(b)?)
        }
        "sparsevec_negative_inner_product" => {
            |a, b| Ok(-Sparse::from_datum(a)?.inner_product(&Sparse::from_datum(b)?)?)
        }
        "sparsevec_l1_distance" => {
            |a, b| Sparse::from_datum(a)?.taxicab_distance(&Sparse::from_datum(b)?)
        }
        _ => return None,
    };
    Some(rows(measure, None, links))
}

/// A value of the graph.
#[derive(Debug)]
struct Node {
    key: Rc<[u8]>,
    value: Datum,
    is_live: bool,
}

/// The values linked to those near them.
#[derive(Debug)]
struct Graph {
    reals: Reals,
    similarity: Similarity,
    links: Links,
    /// It is made with the dimensions of the first value.
    links_of: Option<Hnsw>,
    nodes: Vec<Node>,
    /// The last node of each key, alive or not.
    last: BTreeMap<Rc<[u8]>, u32>,
    live: usize,
}

impl Graph {
    fn new(reals: Reals, similarity: Similarity, links: Links) -> Graph {
        let (nodes, last) = (Vec::new(), BTreeMap::new());
        Graph { reals, similarity, links, links_of: None, nodes, last, live: 0 }
    }

    fn node(&mut self, key: &[u8]) -> Option<&mut Node> {
        self.last.get(key).and_then(|at| self.nodes.get_mut(*at as usize))
    }

    /// Takes a value out. Its node stays, for the paths through it.
    fn remove(&mut self, key: &[u8]) -> bool {
        let was = self.node(key).is_some_and(|n| std::mem::replace(&mut n.is_live, false));
        self.live -= usize::from(was);
        was
    }

    /// Brings back the value a key had, if it is this one.
    fn revive(&mut self, key: &[u8], value: &Datum) -> bool {
        let same = self.node(key).filter(|n| n.value == *value && !n.is_live);
        let is_same = same.map(|n| n.is_live = true).is_some();
        self.live += usize::from(is_same);
        is_same
    }

    fn push(&mut self, key: Rc<[u8]>, value: Datum) -> SqlResult<()> {
        let reals = (self.reals)(&value)?;
        let params = GraphParams {
            max_edges: self.links.most,
            num_edge_candidates: self.links.candidates,
            flat: false,
        };
        let (dimensions, similarity) = (reals.len(), self.similarity);
        let graph = self.links_of.get_or_insert_with(|| {
            Hnsw::build_with(dimensions, (similarity, Quantization::None), params, Vec::new())
        });
        let at = graph.push(Some(reals));
        self.nodes.push(Node { key: key.clone(), value, is_live: true });
        self.last.insert(key, at);
        self.live += 1;
        Ok(())
    }

    /// Some of the nodes nearest to a value, or `None` when it does not get to as many as there are.
    fn near(&self, wanted: &Datum, most: usize) -> SqlResult<Option<Vec<&Node>>> {
        let Some(graph) = &self.links_of else { return Ok(Some(Vec::new())) };
        let node = |doc: u32| self.nodes.get(doc as usize).filter(|n| n.is_live);
        let found = graph.candidates(&(self.reals)(wanted)?, most, |doc| node(doc).is_some());
        let is_enough = found.len() >= most.min(self.live);
        Ok(is_enough.then(|| found.iter().filter_map(|f| node(f.doc)).collect()))
    }
}

/// The values of an index.
#[derive(Debug)]
struct Values {
    measure: Measure,
    /// `None` when the distance is not one that a graph compares.
    graph: Option<Graph>,
    /// Those that are not in the graph.
    loose: BTreeMap<Rc<[u8]>, Datum>,
    /// The bytes of the values of both.
    bytes: usize,
}

fn size(key: &[u8], value: &Datum) -> SqlResult<usize> {
    Ok(key.len() + value.as_bytes()?.len())
}

/// The order of two distances, in which what is not a number is the last.
fn order(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

impl Values {
    /// All the values, with their keys.
    fn all(&self) -> impl Iterator<Item = (&[u8], &Datum)> {
        let live = self.graph.iter().flat_map(|g| g.nodes.iter().filter(|n| n.is_live));
        self.loose().chain(live.map(|n| (&*n.key, &n.value)))
    }

    fn loose(&self) -> impl Iterator<Item = (&[u8], &Datum)> {
        self.loose.iter().map(|(key, value)| (&**key, value))
    }
}

impl SearchRows for Values {
    fn put(&mut self, key: &[u8], entry: Option<&[u8]>) -> SqlResult<()> {
        if let Some(old) = self.loose.remove(key) {
            self.bytes -= size(key, &old)?;
        }
        if let Some(graph) = &mut self.graph {
            graph.remove(key);
        }
        let Some(entry) = entry else { return Ok(()) };
        let value = Datum::bytes(entry);
        if self.graph.as_mut().is_some_and(|g| g.revive(key, &value)) {
            return Ok(());
        }
        self.bytes += size(key, &value)?;
        self.loose.insert(key.into(), value);
        Ok(())
    }

    fn entry(&self, key: &[u8]) -> SqlResult<Option<Vec<u8>>> {
        let node = || {
            let graph = self.graph.as_ref()?;
            graph.nodes.get(*graph.last.get(key)? as usize).filter(|n| n.is_live)
        };
        let value = self.loose.get(key).or_else(|| node().map(|n| &n.value));
        value.map(|v| v.as_bytes().map(<[u8]>::to_vec)).transpose()
    }

    fn find(&self, keys: &[ScanKey], most: Option<usize>) -> SqlResult<Vec<Match>> {
        let [key] = keys else {
            return Err(SqlError::internal("an index by distance has one order"));
        };
        let wanted = key.argument.as_ref();
        let near = match (&self.graph, wanted, most) {
            (Some(graph), Some(wanted), Some(most)) => graph.near(wanted, most)?,
            _ => None,
        };
        // Everything is as near to nothing.
        let far = |value: &Datum| wanted.map_or(Ok(0.0), |wanted| (self.measure)(value, wanted));
        let mut found: Vec<(f64, &[u8])> = match &near {
            Some(near) => {
                let near = near.iter().map(|n| (&*n.key, &n.value));
                self.loose()
                    .chain(near)
                    .map(|(key, value)| Ok((far(value)?, key)))
                    .collect::<SqlResult<_>>()?
            }
            None => {
                self.all().map(|(key, value)| Ok((far(value)?, key))).collect::<SqlResult<_>>()?
            }
        };
        found.sort_unstable_by(|a, b| order(a.0, b.0).then_with(|| a.1.cmp(b.1)));
        found.truncate(most.unwrap_or(usize::MAX));
        let nothing: Rc<[u8]> = Rc::default();
        let of = |(distance, key): (f64, &[u8])| Match {
            key: key.to_vec(),
            entry: nothing.clone(),
            score: -distance as f32,
        };
        Ok(found.into_iter().map(of).collect())
    }

    fn settle(&mut self) -> SqlResult<()> {
        let Some(graph) = &mut self.graph else { return Ok(()) };
        if graph.nodes.len() - graph.live > FLAT.max(graph.live) {
            let old =
                std::mem::replace(graph, Graph::new(graph.reals, graph.similarity, graph.links));
            let live = old.nodes.into_iter().filter(|n| n.is_live);
            self.loose.extend(live.map(|n| (n.key, n.value)));
            self.bytes = self.loose.iter().map(|(k, v)| size(k, v)).sum::<SqlResult<usize>>()?;
        }
        let more = self.loose.len().saturating_sub(FLAT);
        for _ in 0..more.min((self.loose.len() / SHARE).max(LEAST)) {
            let Some((key, value)) = self.loose.pop_first() else { break };
            graph.push(key, value)?;
        }
        Ok(())
    }

    fn bytes(&self) -> u64 {
        let graph = self.graph.as_ref().and_then(|g| g.links_of.as_ref());
        self.bytes as u64 + graph.map_or(0, Hnsw::memory_bytes)
    }
}

#[cfg(test)]
mod tests;
