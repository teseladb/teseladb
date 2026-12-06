//! 026 T347 (FR-097): the HNSW graph kept as a graph file of the store the search segments use, read by ranges:
//! built, written, opened again and searched, it finds what the graph in memory finds while reading only the nodes
//! the walk reaches; a read that fails is an error of the search.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use teseladb_search::segment::hnsw::{DEFAULT_M, FilterWalk, Hnsw, Rerank};
use teseladb_search::vector::{Quantization, Similarity};
use teseladb_wire::commands::search_graphs::{graph_file, open_graph, put_graph};
use teseladb_wire::commands::search_ops::{NO_GRAPH_FILES, SegmentStore};

/// The files of a store in memory; its reads fail while `broken` is set.
#[derive(Debug, Default)]
struct Files {
    graphs: Mutex<BTreeMap<([u8; 12], u32), Vec<u8>>>,
    broken: AtomicBool,
}

impl SegmentStore for Files {
    fn put(&self, _: &[u8; 12], _: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn get(&self, _: &[u8; 12]) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }
    fn remove(&self, _: &[u8; 12]) -> Result<(), String> {
        Ok(())
    }
    fn put_graph(&self, id: &[u8; 12], graph: u32, bytes: &[u8]) -> Result<(), String> {
        self.graphs.lock().expect("graphs").insert((*id, graph), bytes.to_vec());
        Ok(())
    }
    fn read_graph(
        &self,
        id: &[u8; 12],
        graph: u32,
        offset: u64,
        len: usize,
    ) -> Result<Option<Vec<u8>>, String> {
        if self.broken.load(Ordering::SeqCst) {
            return Err("the disk failed".to_owned());
        }
        let graphs = self.graphs.lock().expect("graphs");
        let Some(file) = graphs.get(&(*id, graph)) else { return Ok(None) };
        let start = usize::try_from(offset).map_err(|e| e.to_string())?;
        file.get(start..start + len)
            .map(|b| Some(b.to_vec()))
            .ok_or_else(|| "past the end".to_owned())
    }
    fn remove_graph(&self, id: &[u8; 12], graph: u32) -> Result<(), String> {
        self.graphs.lock().expect("graphs").remove(&(*id, graph));
        Ok(())
    }
}

/// Deterministic pseudo-random vectors (SplitMix64) with components in [-1, 1).
fn vectors(n: usize, dims: usize, seed: u64) -> Vec<Option<Vec<f32>>> {
    let mut s = seed;
    let mut next = move || {
        s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = s;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 23) as f32 * 2.0 - 1.0
    };
    (0..n).map(|_| Some((0..dims).map(|_| next()).collect())).collect()
}

const ID: [u8; 12] = [4; 12];

/// The nodes of the graph of [`a_graph_written_to_the_store_searches_like_the_graph_in_memory`].
const NODES: usize = 6_000;
/// The candidates its searches ask for.
const CANDIDATES: usize = 20;

/// The most nodes a walk without a filter reads: level 0 keeps `numCandidates` times the oversampling of the
/// quantization, and each of those reads at most the neighbours a node keeps there, twice `DEFAULT_M`.
fn most_read(rerank: Rerank) -> usize {
    CANDIDATES * rerank.oversampling.max(1) * 2 * DEFAULT_M
}

#[test]
fn a_graph_written_to_the_store_searches_like_the_graph_in_memory() {
    let store = Files::default();
    for (graph, quantization) in
        [Quantization::None, Quantization::Binary, Quantization::Rabitq].into_iter().enumerate()
    {
        let graph = graph as u32;
        let g =
            Hnsw::build(16, Similarity::Euclidean, quantization, DEFAULT_M, vectors(NODES, 16, 61));
        put_graph(&store, &ID, graph, &g).expect("written");
        let rerank = Rerank::defaults(quantization);
        // The bound is below the whole graph: a walk that reads every node fails it.
        let most = most_read(rerank);
        assert!(most < NODES, "{quantization:?}: {most}");
        for q in vectors(10, 16, 62).iter().flatten() {
            for (walk, keep, all) in [
                (FilterWalk::Prefilter, (|_| true) as fn(u32) -> bool, true),
                (FilterWalk::Prefilter, |d| d % 10 == 3, false),
                (FilterWalk::InGraph, |d| d % 10 == 3, false),
            ] {
                // Opened again for each search: the table and the header, then the nodes the walk reaches.
                let file = graph_file(&store, &ID, graph).expect("its table");
                let stored = open_graph(&file).expect("its header");
                let got =
                    stored.candidates_walk(q, CANDIDATES, keep, (rerank, walk)).expect("searched");
                let want = g.candidates_walk(q, CANDIDATES, keep, (rerank, walk));
                assert_eq!(got, want, "{quantization:?}");
                let read = stored.nodes_read();
                assert!(
                    !all || read <= most,
                    "{quantization:?}: {read} nodes read, at most {most}"
                );
                assert_eq!(file.reads(), stored.nodes_read() + 1, "the header and each node once");
            }
        }
    }
    store.remove_graph(&ID, 0).expect("removed");
    assert!(graph_file(&store, &ID, 0).is_err(), "no file");
}

#[test]
fn a_read_that_fails_is_an_error_of_the_search() {
    let store = Files::default();
    let g = Hnsw::build(8, Similarity::Cosine, Quantization::None, DEFAULT_M, vectors(500, 8, 63));
    put_graph(&store, &ID, 1, &g).expect("written");
    let file = graph_file(&store, &ID, 1).expect("its table");
    let stored = open_graph(&file).expect("its header");
    store.broken.store(true, Ordering::SeqCst);
    let err = stored.search(&[0.5; 8], 10, 5, |_| true).expect_err("the nodes cannot be read");
    assert!(err.to_string().contains("the disk failed"), "{err}");
    assert!(graph_file(&store, &ID, 1).is_err(), "nor the table");
    // A file whose node records were lost: the walk reaches a node that is not there.
    store.broken.store(false, Ordering::SeqCst);
    let mut bytes = store.graphs.lock().expect("graphs")[&(ID, 1)].clone();
    bytes.truncate(bytes.len() - 100);
    store.put_graph(&ID, 2, &bytes).expect("written");
    let file = graph_file(&store, &ID, 2).expect("its table is whole");
    let stored = open_graph(&file).expect("its header is whole");
    assert!(stored.search(&[0.5; 8], 500, 500, |_| true).is_err());
}

#[test]
fn a_store_without_graph_files_says_so() {
    #[derive(Debug)]
    struct Plain;
    impl SegmentStore for Plain {
        fn put(&self, _: &[u8; 12], _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn get(&self, _: &[u8; 12]) -> Result<Option<Vec<u8>>, String> {
            Ok(None)
        }
        fn remove(&self, _: &[u8; 12]) -> Result<(), String> {
            Ok(())
        }
    }
    let g = Hnsw::build(4, Similarity::Cosine, Quantization::None, DEFAULT_M, vectors(10, 4, 64));
    assert_eq!(put_graph(&Plain, &ID, 0, &g), Err(NO_GRAPH_FILES.to_owned()));
    assert_eq!(graph_file(&Plain, &ID, 0).err(), Some(NO_GRAPH_FILES.to_owned()));
    assert_eq!(Plain.remove_graph(&ID, 0), Err(NO_GRAPH_FILES.to_owned()));
}
