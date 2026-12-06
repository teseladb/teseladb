//! The HNSW graph of a vector field kept as data of the store the search segments use (026 FR-097, T347): its
//! records ([`Hnsw::to_records`]) go in one graph file of the index, next to the index's segment file and written
//! the same way ([`SegmentStore::put_graph`]), and a search reads the file's table once and then only the records
//! of the nodes its walk reaches ([`SegmentStore::read_graph`]). The campaign of T352 compares a search through it
//! with the search over the graph in memory.

use teseladb_search::segment::hnsw::Hnsw;
use teseladb_search::segment::hnsw::stored::{
    GraphError, RangeRead, RecordFile, StoredGraph, records_file,
};

use super::search_ops::SegmentStore;

/// The prefix of a graph's keys in its file: one graph per file.
const PREFIX: &[u8] = b"";

/// Graph file `graph` of index `id` in `store`, read by ranges.
#[derive(Debug)]
pub struct GraphFile<'s> {
    store: &'s dyn SegmentStore,
    id: [u8; 12],
    graph: u32,
}

impl RangeRead for GraphFile<'_> {
    fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, String> {
        let read = self.store.read_graph(&self.id, self.graph, offset, len)?;
        read.ok_or_else(|| format!("no graph file {} of the index", self.graph))
    }
}

/// Writes `hnsw` as graph file `graph` of index `id` in `store`.
pub fn put_graph(
    store: &dyn SegmentStore,
    id: &[u8; 12],
    graph: u32,
    hnsw: &Hnsw,
) -> Result<(), String> {
    store.put_graph(id, graph, &records_file(&hnsw.to_records(PREFIX)))
}

/// Graph file `graph` of index `id` in `store`, its table read: what [`open_graph`] searches.
pub fn graph_file<'s>(
    store: &'s dyn SegmentStore,
    id: &[u8; 12],
    graph: u32,
) -> Result<RecordFile<GraphFile<'s>>, String> {
    RecordFile::open(GraphFile { store, id: *id, graph })
}

/// The graph of `file`, its header read.
pub fn open_graph<'f, 's>(
    file: &'f RecordFile<GraphFile<'s>>,
) -> Result<StoredGraph<'f, RecordFile<GraphFile<'s>>>, GraphError> {
    StoredGraph::open(file, PREFIX)
}
