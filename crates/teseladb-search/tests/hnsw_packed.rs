//! 026 FR-094: the binary quantization and RaBitQ keep their codes as packed bits, one per dimension, in memory and
//! in the section of the segment, and the memory figure of the graph counts them as such.

use teseladb_search::segment::hnsw::{DEFAULT_M, Hnsw, Rerank};
use teseladb_search::vector::{Quantization, Similarity};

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

/// The bytes the codes of `docs` documents with a vector take at the end of a section: a flag and, for the sign
/// bits, the `u32` dimensions, or, for RaBitQ, three `f32`; then the words.
fn code_bytes(q: Quantization, docs: usize, dims: usize) -> usize {
    match q {
        Quantization::Binary => docs * (1 + 4 + 8 * dims.div_ceil(64)),
        _ => docs * (1 + 12 + 8 * dims.next_power_of_two().div_ceil(64)),
    }
}

#[test]
fn the_section_keeps_the_packed_codes_and_reads_them_back() {
    let (n, dims) = (300, 100);
    for q in [Quantization::Binary, Quantization::Rabitq] {
        let g = Hnsw::build(dims, Similarity::Euclidean, q, 8, vectors(n, dims, 51));
        let bytes = g.encode();
        let back = Hnsw::decode(&bytes).expect("decode");
        assert_eq!(back.encode(), bytes, "{q:?}");
        let query = vectors(1, dims, 52).remove(0).unwrap_or_default();
        let estimate = Rerank { oversampling: 1, rescore: false };
        assert_eq!(back.search(&query, 40, 10, |_| true), g.search(&query, 40, 10, |_| true));
        assert_eq!(
            back.candidates_with(&query, 20, |_| true, estimate),
            g.candidates_with(&query, 20, |_| true, estimate)
        );
        // The codes are read, not computed again: a bit changed in the last code stays changed.
        let mut changed = bytes.clone();
        let last = changed.len() - 1;
        // The lowest byte of the last word: dimensions 64 to 71.
        changed[last - 7] ^= 0x10;
        assert_eq!(Hnsw::decode(&changed).expect("decode").encode(), changed, "{q:?}");
        // A section written before the codes ends before the byte of flags, and gives the same codes.
        let codes = code_bytes(q, n, dims);
        let old = &bytes[..bytes.len() - codes - 1];
        assert_eq!(bytes[bytes.len() - codes - 1], 2, "the flag of the codes");
        assert_eq!(Hnsw::decode(old).expect("an old section").encode(), bytes, "{q:?}");
        // Damage: a code cut short, a bit past the last dimension, a code missing, an unknown flag.
        assert!(Hnsw::decode(&bytes[..bytes.len() - 1]).is_err());
        let mut stray = bytes.clone();
        if q == Quantization::Binary {
            // 100 dimensions: bit 36 of the second word is past the last one.
            stray[last - 3] |= 0x10;
            assert!(Hnsw::decode(&stray).is_err());
        }
        let mut missing = bytes.clone();
        missing[bytes.len() - codes] = 0;
        assert!(Hnsw::decode(&missing).is_err());
        let mut flags = bytes.clone();
        flags[bytes.len() - codes - 1] = 6;
        assert!(Hnsw::decode(&flags).is_err());
    }
}

#[test]
fn a_document_of_other_dimensions_keeps_no_code_with_rabitq_and_its_own_signs_with_binary() {
    let mut data = vectors(200, 16, 53);
    data[3] = None;
    data[5] = Some(vec![1.0, -1.0]);
    for q in [Quantization::Binary, Quantization::Rabitq] {
        let g = Hnsw::build(16, Similarity::Cosine, q, DEFAULT_M, data.clone());
        let bytes = g.encode();
        assert_eq!(Hnsw::decode(&bytes).expect("decode").encode(), bytes, "{q:?}");
    }
}

#[test]
fn the_codes_of_a_graph_on_the_first_dimensions_are_not_kept_in_the_section() {
    let data = vectors(200, 64, 54);
    let params = teseladb_search::segment::hnsw::GraphParams::default();
    let space = (Similarity::Euclidean, Quantization::Binary);
    let prefixed = Hnsw::build_prefixed(64, space, params, Some(32), data.clone());
    // Its codes are of 32 dimensions: the section keeps their number and no code, and the graph read back compares
    // the same 32 and writes the same section (026 FR-093).
    let bytes = prefixed.encode();
    let back = Hnsw::decode(&bytes).expect("decode");
    assert_eq!(back.candidate_dims(), Some(32));
    assert_eq!(back.encode(), bytes);
    let query = vectors(1, 64, 55).remove(0).unwrap_or_default();
    assert_eq!(back.search(&query, 40, 5, |_| true), prefixed.search(&query, 40, 5, |_| true));
}

#[test]
fn the_memory_figure_counts_packed_codes() {
    let (n, dims) = (500, 256);
    let data = vectors(n, dims, 55);
    let graph = |q| Hnsw::build(dims, Similarity::Euclidean, q, DEFAULT_M, data.clone());
    let (none, binary, rabitq) = (
        graph(Quantization::None).memory_bytes(),
        graph(Quantization::Binary).memory_bytes(),
        graph(Quantization::Rabitq).memory_bytes(),
    );
    // A view of 256 components takes 1,024 bytes as f32 and 32 as packed bits.
    let saved = (n * (dims * 4 - dims / 8)) as u64;
    assert_eq!(none - binary, saved);
    assert_eq!(none - rabitq, saved);
}
