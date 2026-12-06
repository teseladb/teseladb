//! 026 T347 (FR-097): the filter inside the graph and the graph kept as data of the store, each against the exact
//! filtered search on small data, and the records of the store against the section of the segment file.

use std::collections::BTreeMap;

use teseladb_search::segment::hnsw::stored::StoredGraph;
use teseladb_search::segment::hnsw::{DEFAULT_M, FILTER_WALK, FilterWalk, Hnsw, Rerank};
use teseladb_search::vector::{Quantization, Similarity, exact};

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

/// The filters of the campaign's selectivities: one in two and one in ten documents, spread and in a block.
fn filters() -> Vec<(&'static str, fn(u32) -> bool)> {
    vec![
        ("one in two", |d| d % 2 == 0),
        ("one in ten", |d| d % 10 == 3),
        ("a block of a tenth", |d| (200..280).contains(&d)),
    ]
}

const LIMIT: usize = 10;
/// More candidates than the documents any filter accepts: the search has to find every nearest one.
const LARGE: usize = 1_000;

fn exact_docs(g: &Hnsw, q: &[f32], keep: fn(u32) -> bool) -> Vec<u32> {
    exact(g.vectors(), q, g.similarity(), LIMIT, keep).iter().map(|s| s.doc).collect()
}

fn docs(found: &[teseladb_search::vector::Scored]) -> Vec<u32> {
    found.iter().take(LIMIT).map(|s| s.doc).collect()
}

#[test]
fn the_filter_inside_the_graph_finds_what_the_exact_filtered_search_finds() {
    let data = vectors(800, 8, 31);
    let queries = vectors(20, 8, 32);
    for quantization in [Quantization::None, Quantization::Binary, Quantization::Rabitq] {
        let g = Hnsw::build(8, Similarity::Euclidean, quantization, DEFAULT_M, data.clone());
        let rerank = Rerank::defaults(quantization);
        for (name, keep) in filters() {
            for q in queries.iter().flatten() {
                let got = g.candidates_walk(q, LARGE, keep, (rerank, FilterWalk::InGraph));
                assert!(got.iter().all(|s| keep(s.doc)), "{quantization:?}, {name}");
                assert_eq!(docs(&got), exact_docs(&g, q, keep), "{quantization:?}, {name}");
            }
        }
    }
}

#[test]
fn both_walks_agree_without_a_filter_and_the_switch_names_the_walk_of_every_search() {
    let want = match cfg!(feature = "graph-filter") {
        true => FilterWalk::InGraph,
        false => FilterWalk::Prefilter,
    };
    assert_eq!(FILTER_WALK, want);
    let data = vectors(500, 8, 33);
    let g = Hnsw::build(8, Similarity::Cosine, Quantization::None, DEFAULT_M, data);
    let rerank = Rerank::defaults(Quantization::None);
    for q in vectors(10, 8, 34).iter().flatten() {
        let pre = g.candidates_walk(q, 50, |_| true, (rerank, FilterWalk::Prefilter));
        let inside = g.candidates_walk(q, 50, |_| true, (rerank, FilterWalk::InGraph));
        assert_eq!(pre, inside);
        assert_eq!(
            g.candidates_with(q, 50, |d| d % 3 == 0, rerank),
            g.candidates_walk(q, 50, |d| d % 3 == 0, (rerank, FILTER_WALK))
        );
    }
}

/// The records of `g` in a map, the store of the test.
fn store_of(g: &Hnsw, prefix: &[u8]) -> BTreeMap<Vec<u8>, Vec<u8>> {
    g.to_records(prefix).into_iter().collect()
}

#[test]
fn the_records_of_the_store_give_back_the_graph_of_the_section() {
    let mut data = vectors(300, 6, 35);
    data[4] = None;
    data[9] = Some(vec![1.0]);
    for quantization in
        [Quantization::None, Quantization::Scalar, Quantization::Binary, Quantization::Rabitq]
    {
        let g = Hnsw::build(6, Similarity::DotProduct, quantization, 8, data.clone());
        let store = store_of(&g, b"ix/v/");
        assert_eq!(store.len(), 301, "a header and a record per node");
        let back = Hnsw::from_records(&store, b"ix/v/").expect("reads");
        assert_eq!(back.encode(), g.encode(), "{quantization:?}");
        assert!(Hnsw::from_records(&store, b"other/").is_err());
        // A missing node, a damaged node or a damaged header.
        let mut missing = store.clone();
        missing.remove(&[&b"ix/v/"[..], &[1], &7u32.to_be_bytes()].concat());
        assert!(Hnsw::from_records(&missing, b"ix/v/").is_err());
        let mut damaged = store.clone();
        damaged.insert([&b"ix/v/"[..], &[1], &7u32.to_be_bytes()].concat(), vec![1, 200, 0, 0, 0]);
        assert!(Hnsw::from_records(&damaged, b"ix/v/").is_err());
        let mut header = store.clone();
        header.get_mut(&[&b"ix/v/"[..], &[0]].concat()).expect("a header").push(0);
        assert!(Hnsw::from_records(&header, b"ix/v/").is_err());
        assert!(StoredGraph::open(&header, b"ix/v/").is_err());
    }
    let flat_params =
        teseladb_search::segment::hnsw::GraphParams { flat: true, ..Default::default() };
    let flat = Hnsw::build_with(6, (Similarity::Euclidean, Quantization::None), flat_params, data);
    let store = store_of(&flat, b"f/");
    assert_eq!(Hnsw::from_records(&store, b"f/").expect("reads").encode(), flat.encode());
    let stored = StoredGraph::open(&store, b"f/").expect("opens");
    assert_eq!(stored.search(&[0.5; 6], 10, 5, |_| true), flat.search(&[0.5; 6], 10, 5, |_| true));
}

#[test]
fn the_graph_in_the_store_searches_like_the_graph_in_memory_reading_only_what_it_walks() {
    let data = vectors(2_000, 8, 36);
    let g = Hnsw::build(8, Similarity::Euclidean, Quantization::None, DEFAULT_M, data);
    let store = store_of(&g, b"p");
    let rerank = Rerank::defaults(Quantization::None);
    for q in vectors(10, 8, 37).iter().flatten() {
        let stored = StoredGraph::open(&store, b"p").expect("opens");
        assert_eq!(stored.search(q, 20, 10, |_| true), g.search(q, 20, 10, |_| true));
        assert!(stored.nodes_read() < 2_000 / 2, "{} nodes read", stored.nodes_read());
        for walk in [FilterWalk::Prefilter, FilterWalk::InGraph] {
            for (name, keep) in filters() {
                let stored = StoredGraph::open(&store, b"p").expect("opens");
                let got = stored.candidates_walk(q, LARGE, keep, (rerank, walk));
                assert_eq!(
                    got,
                    g.candidates_walk(q, LARGE, keep, (rerank, walk)),
                    "{walk:?}, {name}"
                );
                assert_eq!(docs(&got), exact_docs(&g, q, keep), "{walk:?}, {name}");
            }
        }
    }
}
