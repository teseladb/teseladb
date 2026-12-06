//! The graph kept as data of the store (026 FR-097, T347): one record per node under a prefix, read as the walk
//! reaches it, in place of the section of the segment file loaded whole.
//!
//! Records (little-endian values, keys in byte order):
//!
//! - `prefix · 0x00`: the header, as the section's ([`Hnsw::encode`]) up to the documents: `u32` dimensions,
//!   `u8` similarity, `u8` quantization, `u16` M, the range of the scalar quantization, the centroid of RaBitQ;
//!   then the `u32` documents, the `u32` entry point (`u32::MAX` for none), the `u16` candidates kept while
//!   building and a `u8` 1 for a flat field, else 0.
//! - `prefix · 0x01 · u32 big-endian document`: the node, as the section keeps it: a `u8` flag (1 with a
//!   vector), the `u32` count and `f32` components of the vector, then the `u32` levels and per level the `u32`
//!   count and numbers of its neighbours.
//!
//! [`Hnsw::from_records`] reads every record back into the graph the section gives, and [`StoredGraph`] searches
//! the records without reading them all: the campaign of T352 gives it the store's read path ([`GraphStore`]) and
//! compares it with the graph in memory.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use super::walk::{self, FilterWalk, Nodes};
use super::{BAD, Hnsw, Reader, Rerank, Space, read_head};
use crate::segment::Corrupt;
use crate::vector::Scored;

/// The byte after the prefix of the header's key.
const HEADER: u8 = 0;
/// The byte after the prefix of a node's key.
const NODE: u8 = 1;

/// The records of a graph in the store, by key.
pub trait GraphStore {
    /// The value of `key`, if it has one.
    fn get(&self, key: &[u8]) -> Option<Cow<'_, [u8]>>;
}

impl GraphStore for BTreeMap<Vec<u8>, Vec<u8>> {
    fn get(&self, key: &[u8]) -> Option<Cow<'_, [u8]>> {
        BTreeMap::get(self, key).map(|v| Cow::Borrowed(v.as_slice()))
    }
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
        let flat = match r.u8()? {
            0 => false,
            1 => true,
            _ => return Err(BAD),
        };
        if r.at != bytes.len() {
            return Err(BAD);
        }
        Ok(Header { dims, m: m.max(2), space, docs, entry, ef_construction, flat, section })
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
        header.push(u8::from(self.flat));
        let mut out = vec![(header_key(prefix), header)];
        for (doc, (v, levels)) in self.vectors.iter().zip(&self.links).enumerate() {
            let mut value = Vec::new();
            vector_bytes(v, &mut value);
            links_bytes(levels, &mut value);
            out.push((node_key(prefix, doc as u32), value));
        }
        out
    }

    /// The graph whose records [`Hnsw::to_records`] put under `prefix` in `store`: the graph the section of the same
    /// nodes gives, with its checks.
    pub fn from_records(store: &impl GraphStore, prefix: &[u8]) -> Result<Hnsw, Corrupt> {
        let header = Header::read(&store.get(&header_key(prefix)).ok_or(BAD)?)?;
        let mut vectors = header.section.clone();
        vectors.extend_from_slice(&header.docs.to_le_bytes());
        let mut links = header.entry.unwrap_or(u32::MAX).to_le_bytes().to_vec();
        for doc in 0..header.docs {
            let record = store.get(&node_key(prefix, doc)).ok_or(BAD)?;
            let split = vector_len(&record)?;
            vectors.extend_from_slice(&record[..split]);
            links.extend_from_slice(&record[split..]);
        }
        vectors.extend_from_slice(&links);
        vectors.extend_from_slice(&header.ef_construction.to_le_bytes());
        if header.flat {
            vectors.push(1);
        }
        Hnsw::decode(&vectors)
    }
}

/// The length of the vector part of a node's record.
fn vector_len(record: &[u8]) -> Result<usize, Corrupt> {
    let mut r = Reader { bytes: record, at: 0 };
    if r.u8()? != 0 {
        let n = r.u32()? as usize;
        r.take(n.checked_mul(4).ok_or(BAD)?)?;
    }
    Ok(r.at)
}

/// A node read from the store.
struct StoredNode {
    vector: Option<Vec<f32>>,
    view: Vec<f32>,
    links: Vec<Vec<u32>>,
}

/// A graph searched through its records in the store: each node is read once per search, when the walk first
/// reaches it.
pub struct StoredGraph<'s, S: GraphStore> {
    store: &'s S,
    prefix: Vec<u8>,
    header: Header,
    read: RefCell<HashMap<u32, Rc<StoredNode>>>,
}

impl<'s, S: GraphStore> StoredGraph<'s, S> {
    /// The graph under `prefix` in `store`: only its header is read.
    pub fn open(store: &'s S, prefix: &[u8]) -> Result<StoredGraph<'s, S>, Corrupt> {
        let header = Header::read(&store.get(&header_key(prefix)).ok_or(BAD)?)?;
        let read = RefCell::new(HashMap::new());
        Ok(StoredGraph { store, prefix: prefix.to_vec(), header, read })
    }

    /// The nodes read from the store since it was opened.
    pub fn nodes_read(&self) -> usize {
        self.read.borrow().len()
    }

    /// Node `doc`, from the store the first time; a missing or damaged record reads as a node without a vector
    /// or links, which the walk passes by.
    fn node(&self, doc: u32) -> Rc<StoredNode> {
        if let Some(n) = self.read.borrow().get(&doc) {
            return Rc::clone(n);
        }
        let node = self
            .store
            .get(&node_key(&self.prefix, doc))
            .and_then(|record| parse_node(&record).ok())
            .map(|(vector, links)| {
                let view = vector.as_deref().map_or_else(Vec::new, |v| self.header.space.view(v));
                StoredNode { vector, view, links }
            })
            .unwrap_or(StoredNode { vector: None, view: Vec::new(), links: Vec::new() });
        let node = Rc::new(node);
        self.read.borrow_mut().insert(doc, Rc::clone(&node));
        node
    }

    /// [`Hnsw::candidates_walk`] over the records.
    pub fn candidates_walk(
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
    ) -> Vec<Scored> {
        let rerank = Rerank::defaults(self.header.space.quantization);
        let mut scored = self.candidates_walk(
            query,
            num_candidates.max(limit),
            keep,
            (rerank, walk::FILTER_WALK),
        );
        scored.truncate(limit);
        scored
    }
}

/// A node's record: its vector and its links.
fn parse_node(record: &[u8]) -> Result<(Option<Vec<f32>>, Vec<Vec<u32>>), Corrupt> {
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
    if r.at != record.len() {
        return Err(BAD);
    }
    Ok((vector, links))
}

impl<S: GraphStore> Nodes for StoredGraph<'_, S> {
    fn space(&self) -> &Space {
        &self.header.space
    }

    fn view_of(&self, n: u32) -> Cow<'_, [f32]> {
        Cow::Owned(self.node(n).view.clone())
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
