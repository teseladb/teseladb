//! What an encrypted archive object's header and tail may name without being authenticated: the size of its chunks
//! and its plain length. A header that names chunks far larger than the object's one short chunk still opens it (its
//! one chunk authenticates whatever the size), and reading it holds about the object's bytes, not the size named; a
//! tail and a header whose geometry passes what a length holds are refused, not an overflow.

use teseladb_crypto::at_rest::{CipherMode, KeyRing};
use teseladb_parquet::crypt::{HEADER_LEN, Opened, Sealer, TAIL_LEN, edges};
use teseladb_sqltest::fuzz::assert_bounded;

teseladb_sqltest::peak_allocator!();

const ID: &[u8] = b"archive/0002";

fn fixed_seed(out: &mut [u8]) -> std::io::Result<()> {
    out.fill(0x33);
    Ok(())
}

fn sealed(ring: &KeyRing, plain: &[u8]) -> Vec<u8> {
    let mut sealer = Sealer::new(ring, ID).expect("a sealer");
    let mut out = sealer.push(plain).expect("sealed");
    out.extend(sealer.finish().expect("sealed"));
    out
}

fn open(ring: &KeyRing, object: &[u8], object_len: u64) -> Option<Opened> {
    let (head, tail) = edges(object.len() as u64).ok()?;
    Opened::new(
        ring,
        ID,
        object_len,
        &object[head.start as usize..head.end as usize],
        &object[tail.start as usize..tail.end as usize],
    )
    .ok()
}

#[test]
fn a_header_naming_huge_chunks_reads_its_one_short_chunk_holding_about_its_bytes() {
    for mode in [CipherMode::Gcm, CipherMode::Cbc] {
        let ring = KeyRing::new(&[9; 32], mode, fixed_seed, "crypt bounds");
        let plain: Vec<u8> = (0..100u8).collect();
        let mut object = sealed(&ring, &plain);
        // 16 MiB chunks: the object's one chunk is the same bytes under any size it fits in.
        object[8..12].copy_from_slice(&(16u32 << 20).to_le_bytes());
        let opened = open(&ring, &object, object.len() as u64)
            .expect("one chunk opens under any size it fits");
        let range = opened.encrypted_range(0..100);
        let bytes = &object[range.start as usize..range.end as usize];
        let (read, peak) = peak_bytes(|| opened.read(0..100, range.start, bytes));
        assert_eq!(read.expect("the chunk authenticates").as_ref(), plain.as_slice());
        assert_bounded(peak, object.len(), 4, 64 << 10, "one short chunk");
    }
}

#[test]
fn a_geometry_past_what_a_length_holds_is_refused() {
    let ring = KeyRing::new(&[9; 32], CipherMode::Gcm, fixed_seed, "crypt bounds");
    let mut object = sealed(&ring, b"short");
    let len = object.len();
    // Chunks of one byte and a plain length near the largest: every chunk's place passes 64 bits.
    object[8..12].copy_from_slice(&1u32.to_le_bytes());
    object[len - TAIL_LEN..len - 4].copy_from_slice(&(u64::MAX - 7).to_le_bytes());
    let header = &object[..HEADER_LEN];
    let tail = &object[len - TAIL_LEN..];
    assert!(Opened::new(&ring, ID, u64::MAX, header, tail).is_err());
    assert!(Opened::new(&ring, ID, u64::MAX - 7, header, tail).is_err());
}
