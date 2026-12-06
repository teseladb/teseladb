//! The graph kept as data of the store (026 FR-097, T347): one record per node under a prefix, read as the walk
//! reaches it, in place of the section of the segment file loaded whole.
//!
//! Records (little-endian values, keys in byte order):
//!
//! - `prefix · 0x00`: the header, as the section's ([`Hnsw::encode`]) up to the documents: `u32` dimensions,
//!   `u8` similarity, `u8` quantization, `u16` M, the range of the scalar quantization, the centroid of RaBitQ;
//!   then the `u32` documents, the `u32` entry point (`u32::MAX` for none), the `u16` candidates kept while
//!   building and the `u8` flags of the section (1 for a flat field, 2 when the nodes keep their codes), 0 for none.
//! - `prefix · 0x01 · u32 big-endian document`: the node, as the section keeps it: a `u8` flag (1 with a
//!   vector), the `u32` count and `f32` components of the vector, then the `u32` levels and per level the `u32`
//!   count and numbers of its neighbours; with the codes, last the packed code of its view as the section keeps
//!   it (026 FR-094), so that reading a node costs no quantization.
//!
//! [`Hnsw::from_records`] reads every record back into the graph the section gives, and [`StoredGraph`] searches
//! the records without reading them all, through a [`GraphStore`]; a record it cannot read, missing or damaged makes
//! the search an error ([`GraphError`]). [`records_file`] puts the records in one file read by ranges
//! ([`RecordFile`]), which the node keeps next to the index's segment file (`teseladb_wire::commands::search_graphs`)
//! and the campaign of T352 compares with the graph in memory.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use super::view::{EMPTY, View};
use super::walk::{self, FilterWalk, Nodes};
use super::{BAD, Hnsw, Reader, Rerank, Space, read_head};
use crate::segment::Corrupt;
use crate::vector::Scored;

/// The byte after the prefix of the header's key.
const HEADER: u8 = 0;
/// The byte after the prefix of a node's key.
const NODE: u8 = 1;

mod file;

pub use file::{RangeRead, RecordFile, records_file};

/// The records of a graph in the store, by key.
pub trait GraphStore {
    /// The value of `key`, if it has one, or the error of the read.
    fn get(&self, key: &[u8]) -> Result<Option<Cow<'_, [u8]>>, String>;
}

impl GraphStore for BTreeMap<Vec<u8>, Vec<u8>> {
    fn get(&self, key: &[u8]) -> Result<Option<Cow<'_, [u8]>>, String> {
        Ok(BTreeMap::get(self, key).map(|v| Cow::Borrowed(v.as_slice())))
    }
}

/// Why a graph in the store cannot be read or searched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphError {
    /// The store failed to read a record.
    Read(String),
    /// A record is missing or fails its checks.
    Corrupt(Corrupt),
}

impl From<Corrupt> for GraphError {
    fn from(c: Corrupt) -> GraphError {
        GraphError::Corrupt(c)
    }
}

impl std::fmt::Display for GraphError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GraphError::Read(e) => write!(f, "cannot read the graph: {e}"),
            GraphError::Corrupt(c) => write!(f, "a damaged record of the graph: {}", c.0),
        }
    }
}

impl std::error::Error for GraphError {}

/// The record of `key`: an error when the store fails or the record is missing.
fn record<'s>(store: &'s impl GraphStore, key: &[u8]) -> Result<Cow<'s, [u8]>, GraphError> {
    store.get(key).map_err(GraphError::Read)?.ok_or(GraphError::Corrupt(BAD))
}

fn header_key(prefix: &[u8]) -> Vec<u8> {
    [prefix, &[HEADER]].concat()
}

fn node_key(prefix: &[u8], doc: u32) -> Vec<u8> {
    [prefix, &[NODE], &doc.to_be_bytes()].concat()
}

/// The vector part of a node's record.
fn vector_bytes(v: &Option<Vec<f32>>, out: &mut Vec<u8>) {
    match v {
        Some(v) => {
            out.push(1);
            out.extend_from_slice(&(v.len() as u32).to_le_bytes());
            v.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        }
        None => out.push(0),
    }
}

/// The links part of a node's record.
fn links_bytes(levels: &[Vec<u32>], out: &mut Vec<u8>) {
    out.extend_from_slice(&(levels.len() as u32).to_le_bytes());
    for n in levels {
        out.extend_from_slice(&(n.len() as u32).to_le_bytes());
        n.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
    }
}

/// The header of a graph in the store.
struct Header {
    dims: usize,
    m: usize,
    space: Space,
    docs: u32,
    entry: Option<u32>,
    ef_construction: u16,
    flat: bool,
    /// Whether each node's record ends with the packed code of its view.
    codes: bool,
    /// The bytes of the section's header, up to the documents.
    section: Vec<u8>,
}

impl Header {
    fn read(bytes: &[u8]) -> Result<Header, Corrupt> {
        let mut r = Reader { bytes, at: 0 };
        let (dims, space, m) = read_head(&mut r)?;
        let section = bytes[..r.at].to_vec();
        let docs = r.u32()?;
        let entry = Some(r.u32()?).filter(|&e| e != u32::MAX && e < docs);
        let ef_construction = r.u16()?;
        let flags = r.u8()?;
        let (flat, codes) = (flags & 1 == 1, flags & 2 == 2);
        if flags > 3 || r.at != bytes.len() || codes != super::view::codes_in_section(&space) {
            return Err(BAD);
        }
        let m = m.max(2);
        Ok(Header { dims, m, space, docs, entry, ef_construction, flat, codes, section })
    }
}

impl Hnsw {
    /// The records of the graph under `prefix`, header first and then the nodes in key order.
    pub fn to_records(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        let section = self.encode();
        // The section's header ends where its documents begin: with RaBitQ after the centroid.
        let head = 16 + self.space.rabitq.as_ref().map_or(0, |r| 4 + 4 * r.centroid().len());
        let mut header = section[..head].to_vec();
        header.extend_from_slice(&(self.vectors.len() as u32).to_le_bytes());
        header.extend_from_slice(&self.entry.unwrap_or(u32::MAX).to_le_bytes());
        header.extend_from_slice(
            &u16::try_from(self.ef_construction).unwrap_or(u16::MAX).to_le_bytes(),
        );
        let codes = super::view::codes_in_section(&self.space);
        header.push(u8::from(self.flat) | u8::from(codes) << 1);
        let mut out = vec![(header_key(prefix), header)];
        let nodes = self.vectors.iter().zip(&self.links).zip(&self.views);
        for (doc, ((v, levels), view)) in nodes.enumerate() {
            let mut value = Vec::new();
            vector_bytes(v, &mut value);
            links_bytes(levels, &mut value);
            if codes {
                super::view::encode(view.as_ref(), &mut value);
            }
            out.push((node_key(prefix, doc as u32), value));
        }
        out
    }

    /// The graph whose records [`Hnsw::to_records`] put under `prefix` in `store`: the graph the section of the same
    /// nodes gives, with its checks.
    pub fn from_records(store: &impl GraphStore, prefix: &[u8]) -> Result<Hnsw, GraphError> {
        let header = Header::read(&record(store, &header_key(prefix))?)?;
        let mut vectors = header.section.clone();
        vectors.extend_from_slice(&header.docs.to_le_bytes());
        let mut links = header.entry.unwrap_or(u32::MAX).to_le_bytes().to_vec();
        let mut codes = Vec::new();
        for doc in 0..header.docs {
            let node = record(store, &node_key(prefix, doc))?;
            let (vector_end, links_end) = split(&node)?;
            if !header.codes && links_end != node.len() {
                return Err(BAD.into());
            }
            vectors.extend_from_slice(&node[..vector_end]);
            links.extend_from_slice(&node[vector_end..links_end]);
            codes.extend_from_slice(&node[links_end..]);
        }
        vectors.extend_from_slice(&links);
        vectors.extend_from_slice(&header.ef_construction.to_le_bytes());
        let flags = u8::from(header.flat) | u8::from(header.codes) << 1;
        if flags != 0 {
            vectors.push(flags);
        }
        vectors.extend_from_slice(&codes);
        Ok(Hnsw::decode(&vectors)?)
    }
}

/// Where the vector part and the links part of a node's record end.
fn split(record: &[u8]) -> Result<(usize, usize), Corrupt> {
    let mut r = Reader { bytes: record, at: 0 };
    if r.u8()? != 0 {
        let n = r.u32()? as usize;
        r.take(n.checked_mul(4).ok_or(BAD)?)?;
    }
    let vector_end = r.at;
    for _ in 0..r.u32()? {
        let n = r.u32()? as usize;
        r.take(n.checked_mul(4).ok_or(BAD)?)?;
    }
    Ok((vector_end, r.at))
}

/// A node read from the store.
struct StoredNode {
    vector: Option<Vec<f32>>,
    view: Option<View>,
    links: Vec<Vec<u32>>,
}

/// A graph searched through its records in the store: each node is read once, when a walk first reaches it. A
/// node that cannot be read, is missing or fails its checks makes the search an error.
pub struct StoredGraph<'s, S: GraphStore> {
    store: &'s S,
    prefix: Vec<u8>,
    header: Header,
    read: RefCell<HashMap<u32, Rc<StoredNode>>>,
    /// The first node the walk could not read, since the last search.
    failed: RefCell<Option<GraphError>>,
}

impl<'s, S: GraphStore> StoredGraph<'s, S> {
    /// The graph under `prefix` in `store`: only its header is read.
    pub fn open(store: &'s S, prefix: &[u8]) -> Result<StoredGraph<'s, S>, GraphError> {
        let header = Header::read(&record(store, &header_key(prefix))?)?;
        let (read, failed) = (RefCell::new(HashMap::new()), RefCell::new(None));
        Ok(StoredGraph { store, prefix: prefix.to_vec(), header, read, failed })
    }

    /// The nodes read from the store since it was opened.
    pub fn nodes_read(&self) -> usize {
        self.read.borrow().len()
    }

    /// Node `doc`, from the store the first time; one that cannot be read reads as a node without a vector or
    /// links, which the walk passes by, and the search ends in its error.
    fn node(&self, doc: u32) -> Rc<StoredNode> {
        if let Some(n) = self.read.borrow().get(&doc) {
            return Rc::clone(n);
        }
        let read = record(self.store, &node_key(&self.prefix, doc))
            .and_then(|r| Ok(parse_node(&r, &self.header)?));
        let node = match read {
            Ok(node) => node,
            // Not kept: the next search reads it again.
            Err(e) => {
                self.failed.borrow_mut().get_or_insert(e);
                return Rc::new(StoredNode { vector: None, view: None, links: Vec::new() });
            }
        };
        let node = Rc::new(node);
        self.read.borrow_mut().insert(doc, Rc::clone(&node));
        node
    }

    /// [`Hnsw::candidates_walk`] over the records, or the error of the first node it could not read.
    pub fn candidates_walk(
        &self,
        query: &[f32],
        num_candidates: usize,
        keep: impl Fn(u32) -> bool,
        (rerank, walk): (Rerank, FilterWalk),
    ) -> Result<Vec<Scored>, GraphError> {
        let found = self.walk(query, num_candidates, keep, (rerank, walk));
        match self.failed.borrow_mut().take() {
            Some(e) => Err(e),
            None => Ok(found),
        }
    }

    /// The walk of [`StoredGraph::candidates_walk`], which records the nodes it could not read.
    fn walk(
        &self,
        query: &[f32],
        num_candidates: usize,
        keep: impl Fn(u32) -> bool,
        (rerank, walk): (Rerank, FilterWalk),
    ) -> Vec<Scored> {
        let h = &self.header;
        if h.flat {
            let vectors: Vec<Option<Vec<f32>>> =
                (0..h.docs).map(|d| self.node(d).vector.clone()).collect();
            return super::super::flat::scan(&vectors, query, h.space.similarity, keep);
        }
        let Some(entry) = h.entry.filter(|_| query.len() == h.dims) else { return Vec::new() };
        let top = self.node(entry).links.len().saturating_sub(1);
        let ef = walk::ef_of(num_candidates, rerank);
        walk::rank(self, query, (entry, top, ef), &keep, (rerank.rescore, walk))
    }

    /// [`Hnsw::search`] over the records, with the second pass of 011 and the walk of the build.
    pub fn search(
        &self,
        query: &[f32],
        num_candidates: usize,
        limit: usize,
        keep: impl Fn(u32) -> bool,
    ) -> Result<Vec<Scored>, GraphError> {
        let rerank = Rerank::defaults(self.header.space.quantization);
        let mut scored = self.candidates_walk(
            query,
            num_candidates.max(limit),
            keep,
            (rerank, walk::FILTER_WALK),
        )?;
        scored.truncate(limit);
        Ok(scored)
    }
}

/// A node's record: its vector, its links and its view, read from the record when it keeps its code.
fn parse_node(record: &[u8], header: &Header) -> Result<StoredNode, Corrupt> {
    let mut r = Reader { bytes: record, at: 0 };
    let vector = match r.u8()? {
        0 => None,
        _ => {
            let n = r.u32()? as usize;
            Some((0..n).map(|_| r.u32().map(f32::from_bits)).collect::<Result<_, _>>()?)
        }
    };
    let levels = r.u32()? as usize;
    let mut links = Vec::with_capacity(levels.min(64));
    for _ in 0..levels {
        let n = r.u32()? as usize;
        links.push((0..n).map(|_| r.u32()).collect::<Result<_, _>>()?);
    }
    let view = match header.codes {
        true => super::view::read(&mut r, &header.space, vector.as_deref())?,
        false => vector.as_deref().and_then(|v| header.space.view(v)),
    };
    if r.at != record.len() {
        return Err(BAD);
    }
    Ok(StoredNode { vector, view, links })
}

impl<S: GraphStore> Nodes for StoredGraph<'_, S> {
    fn space(&self) -> &Space {
        &self.header.space
    }

    fn view_of(&self, n: u32) -> Cow<'_, View> {
        Cow::Owned(self.node(n).view.clone().unwrap_or_else(|| EMPTY.clone()))
    }

    fn links_of(&self, n: u32, l: usize) -> Cow<'_, [u32]> {
        Cow::Owned(self.node(n).links.get(l).cloned().unwrap_or_default())
    }

    fn vector_of(&self, n: u32) -> Option<Cow<'_, [f32]>> {
        self.node(n).vector.clone().map(Cow::Owned)
    }

    fn width(&self, l: usize) -> usize {
        if l == 0 { 2 * self.header.m } else { self.header.m }
    }
}
