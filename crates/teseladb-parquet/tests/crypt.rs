//! Archived objects encrypted by chunks of 1 MiB with the collection's key hierarchy, readable by ranges
//! (025 T151, FR-066).

mod support;

use teseladb_crypto::at_rest::{CipherMode, KeyRing};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::crypt::{CHUNK_BYTES, HEADER_LEN, Opened, Sealer, TAIL_LEN, edges};
use teseladb_parquet::format::data_type::Int64Type;
use teseladb_parquet::reader::{Reader, Step};

const MASTER: [u8; 32] = [7; 32];

fn fixed_seed(out: &mut [u8]) -> std::io::Result<()> {
    out.fill(0x5a);
    Ok(())
}

fn ring(mode: CipherMode) -> KeyRing {
    KeyRing::new(&MASTER, mode, fixed_seed, "archive test")
}

fn plain(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 7) as u8).collect()
}

/// Seals `data` handed in pieces of `piece` bytes.
fn seal(ring: &KeyRing, id: &[u8], data: &[u8], piece: usize) -> Vec<u8> {
    let mut sealer = Sealer::new(ring, id).unwrap();
    let mut out = Vec::new();
    for part in data.chunks(piece.max(1)) {
        out.extend(sealer.push(part).unwrap());
    }
    out.extend(sealer.finish().unwrap());
    out
}

fn open(
    ring: &KeyRing,
    id: &[u8],
    object: &[u8],
) -> teseladb_parquet::format::errors::Result<Opened> {
    let (head, tail) = edges(object.len() as u64)?;
    Opened::new(
        ring,
        id,
        object.len() as u64,
        &object[head.start as usize..head.end as usize],
        &object[tail.start as usize..tail.end as usize],
    )
}

/// The plain bytes of `range`, reading only the encrypted range the object names for it.
fn read(opened: &Opened, object: &[u8], range: std::ops::Range<u64>) -> Vec<u8> {
    let encrypted = opened.encrypted_range(range.clone());
    let bytes = &object[encrypted.start as usize..encrypted.end as usize];
    opened.read(range, encrypted.start, bytes).unwrap().to_vec()
}

/// 025 FR-066 (decision of 30-11-2026): an object names the archive key it was sealed with, so a
/// reader picks that key's ring before opening it; 0 is an object of a node's own ring.
#[test]
fn an_objects_header_names_the_archive_key_that_sealed_it() {
    let ring = ring(CipherMode::Gcm);
    let mut sealer = Sealer::keyed(&ring, 7, b"o").unwrap();
    let mut object = sealer.push(&plain(10)).unwrap();
    object.extend(sealer.finish().unwrap());
    assert_eq!(teseladb_parquet::crypt::key_id(&object[..HEADER_LEN]).unwrap(), 7);
    let legacy = seal(&ring, b"o", &plain(10), 10);
    assert_eq!(teseladb_parquet::crypt::key_id(&legacy[..HEADER_LEN]).unwrap(), 0);
    let opened = open(&ring, b"o", &object).unwrap();
    assert_eq!(read(&opened, &object, 0..10), plain(10));
    assert!(teseladb_parquet::crypt::key_id(&plain(HEADER_LEN)).is_err());
    // A header cut short, or of another version, names no key.
    assert!(teseladb_parquet::crypt::key_id(&object[..HEADER_LEN - 1]).is_err());
    let mut other_version = object[..HEADER_LEN].to_vec();
    other_version[4] = other_version[4].wrapping_add(1);
    assert!(teseladb_parquet::crypt::key_id(&other_version).is_err());
}

#[test]
fn an_object_reads_back_whole_in_both_modes() {
    for mode in [CipherMode::Gcm, CipherMode::Cbc] {
        let ring = ring(mode);
        let data = plain(CHUNK_BYTES * 2 + CHUNK_BYTES / 2 + 3);
        let object = seal(&ring, b"object-1", &data, 300_001);
        assert_ne!(&object[HEADER_LEN..HEADER_LEN + 64], &data[..64], "the bytes are not in clear");
        let opened = open(&ring, b"object-1", &object).unwrap();
        assert_eq!(opened.plain_len(), data.len() as u64);
        assert_eq!(read(&opened, &object, 0..data.len() as u64), data, "{mode:?}");
    }
}

#[test]
fn a_range_reads_only_the_chunks_it_touches() {
    let ring = ring(CipherMode::Gcm);
    let data = plain(CHUNK_BYTES * 4);
    let object = seal(&ring, b"o", &data, CHUNK_BYTES);
    let opened = open(&ring, b"o", &object).unwrap();
    let start = CHUNK_BYTES as u64 + 10;
    let range = start..start + 100;
    let encrypted = opened.encrypted_range(range.clone());
    // One chunk and its trailer.
    assert!(encrypted.end - encrypted.start <= CHUNK_BYTES as u64 + 64);
    assert_eq!(
        read(&opened, &object, range.clone()),
        data[range.start as usize..range.end as usize]
    );
    // A range across a chunk boundary reads two.
    let range = (2 * CHUNK_BYTES as u64 - 5)..(2 * CHUNK_BYTES as u64 + 5);
    assert_eq!(
        read(&opened, &object, range.clone()),
        data[range.start as usize..range.end as usize]
    );
}

#[test]
fn a_changed_byte_a_moved_chunk_or_a_cut_object_is_refused() {
    let ring = ring(CipherMode::Gcm);
    let data = plain(CHUNK_BYTES * 3);
    let object = seal(&ring, b"o", &data, CHUNK_BYTES);
    let opened = open(&ring, b"o", &object).unwrap();
    let whole = 0..data.len() as u64;

    let mut changed = object.clone();
    changed[HEADER_LEN + 5] ^= 1;
    let encrypted = opened.encrypted_range(whole.clone());
    let bytes = &changed[encrypted.start as usize..encrypted.end as usize];
    assert!(opened.read(whole.clone(), encrypted.start, bytes).is_err());

    // The first two chunks swapped.
    let stride = (object.len() - HEADER_LEN - TAIL_LEN) / 3;
    let mut swapped = object.clone();
    let (first, second) =
        (HEADER_LEN..HEADER_LEN + stride, HEADER_LEN + stride..HEADER_LEN + 2 * stride);
    let a = object[first.clone()].to_vec();
    swapped[first].copy_from_slice(&object[second.clone()]);
    swapped[second].copy_from_slice(&a);
    let bytes = &swapped[encrypted.start as usize..encrypted.end as usize];
    assert!(opened.read(whole, encrypted.start, bytes).is_err());

    // The last chunk dropped, the tail kept.
    let mut cut = object[..HEADER_LEN + 2 * stride].to_vec();
    cut.extend_from_slice(&object[object.len() - TAIL_LEN..]);
    assert!(
        open(&ring, b"o", &cut).is_err() || {
            let opened = open(&ring, b"o", &cut).unwrap();
            let all = 0..opened.plain_len();
            let encrypted = opened.encrypted_range(all.clone());
            opened
                .read(all, encrypted.start, &cut[encrypted.start as usize..encrypted.end as usize])
                .is_err()
        }
    );
}

#[test]
fn another_object_id_or_master_key_does_not_open() {
    let ring = ring(CipherMode::Gcm);
    let object = seal(&ring, b"one", &plain(1000), 1000);
    let opened = open(&ring, b"two", &object).unwrap();
    let encrypted = opened.encrypted_range(0..1000);
    assert!(
        opened
            .read(
                0..1000,
                encrypted.start,
                &object[encrypted.start as usize..encrypted.end as usize]
            )
            .is_err()
    );
    let other = KeyRing::new(&[8; 32], CipherMode::Gcm, fixed_seed, "archive test");
    assert!(open(&other, b"one", &object).is_err());
}

#[test]
fn an_empty_object_reads_as_empty() {
    let ring = ring(CipherMode::Cbc);
    let object = seal(&ring, b"e", &[], 1);
    let opened = open(&ring, b"e", &object).unwrap();
    assert_eq!(opened.plain_len(), 0);
    assert!(read(&opened, &object, 0..0).is_empty());
}

#[test]
fn a_parquet_file_is_read_by_ranges_through_its_encryption() {
    let ring = ring(CipherMode::Gcm);
    let file = support::test_file();
    let object = seal(&ring, b"file", &file, 64 << 10);
    let opened = open(&ring, b"file", &object).unwrap();
    let mut reader = Reader::new(opened.plain_len());
    let fetch = |reader: &mut Reader, ranges: Vec<std::ops::Range<u64>>| {
        let data: Vec<Bytes> = ranges
            .iter()
            .map(|r| {
                let encrypted = opened.encrypted_range(r.clone());
                opened
                    .read(
                        r.clone(),
                        encrypted.start,
                        &object[encrypted.start as usize..encrypted.end as usize],
                    )
                    .unwrap()
            })
            .collect();
        reader.push(ranges, data).unwrap();
    };
    let metadata = loop {
        match reader.metadata().unwrap() {
            Step::Ready(m) => break m,
            Step::Need(ranges) => fetch(&mut reader, ranges),
        }
    };
    let mut keys = Vec::new();
    for group in 0..metadata.num_row_groups() {
        let columns = loop {
            match reader.columns(group, &[0]).unwrap() {
                Step::Ready(c) => break c,
                Step::Need(ranges) => fetch(&mut reader, ranges),
            }
        };
        columns.read::<Int64Type>(0, &mut keys, None).unwrap();
    }
    assert_eq!(keys, (0..support::GROUPS * support::ROWS_PER_GROUP).collect::<Vec<i64>>());
}
